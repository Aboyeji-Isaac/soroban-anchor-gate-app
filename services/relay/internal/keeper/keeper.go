package keeper

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"math/big"
	"net/http"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/soroban-anchor-gate/relay/internal/store"
	"github.com/soroban-anchor-gate/relay/internal/telemetry"
	"github.com/soroban-anchor-gate/relay/internal/tx"
	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/trace"
)

const defaultRPCTimeout = 10 * time.Second

// Keeper is an autonomous routine that periodically queries for expired escrows
// and submits claim_refund transactions to Soroban on behalf of beneficiaries.
type Keeper struct {
	rpcURL                 string
	contractID             string
	eventStore             store.IdempotencyStore
	signer                 Signer
	httpClient             *http.Client
	cycleInterval          time.Duration
	maxSubmissionsPerCycle int
	logger                 *slog.Logger
	metrics                *telemetry.Metrics
	tracer                 trace.Tracer
	shutdown               chan struct{}
	now                    func() time.Time
	decodePayload          func(eventID string) (*eventPayloadDetails, error)
}

// Signer defines the interface for signing Soroban transactions.
type Signer interface {
	Sign(ctx context.Context, message []byte) ([]byte, error)
	PublicKey(ctx context.Context) ([]byte, error)
}

// EscrowState represents the onchain escrow state tracked by the keeper.
type EscrowState struct {
	EventID      string
	EscrowID     uint64
	ProfileHash  string
	PayoutAmount *big.Int
	Beneficiary  string
	UnlockTime   int64
	Status       string
	Ledger       uint32
}

// NewKeeper creates a new Keeper instance.
func NewKeeper(rpcURL, contractID string, eventStore store.IdempotencyStore, signer Signer, options ...KeeperOption) *Keeper {
	k := &Keeper{
		rpcURL:                 rpcURL,
		contractID:             contractID,
		eventStore:             eventStore,
		signer:                 signer,
		httpClient:             &http.Client{Timeout: defaultRPCTimeout},
		cycleInterval:          30 * time.Second,
		maxSubmissionsPerCycle: 5,
		shutdown:               make(chan struct{}),
		logger:                 slog.New(slog.NewJSONHandler(os.Stderr, nil)),
		metrics:                telemetry.NewMetrics(),
		tracer:                 otel.Tracer("soroban-anchor-gate/keeper"),
		now:                    time.Now,
		decodePayload:          decodeEventPayload,
	}

	for _, opt := range options {
		opt(k)
	}

	return k
}

// KeeperOption configures a Keeper instance.
type KeeperOption func(*Keeper)

func WithCycleInterval(d time.Duration) KeeperOption {
	return func(k *Keeper) { k.cycleInterval = d }
}
func WithMaxSubmissionsPerCycle(n int) KeeperOption {
	return func(k *Keeper) { k.maxSubmissionsPerCycle = n }
}
func WithLogger(l *slog.Logger) KeeperOption {
	return func(k *Keeper) { k.logger = l }
}
func WithMetrics(m *telemetry.Metrics) KeeperOption {
	return func(k *Keeper) { k.metrics = m }
}

// WithHTTPClient configures a custom HTTP client for RPC calls.
// If client has no explicit Timeout set, defaultRPCTimeout is applied.
func WithHTTPClient(client *http.Client) KeeperOption {
	return func(k *Keeper) {
		if client == nil {
			return
		}
		if client.Timeout <= 0 {
			cloned := *client
			cloned.Timeout = defaultRPCTimeout
			k.httpClient = &cloned
			return
		}
		k.httpClient = client
	}
}

func (k *Keeper) clientOrDefault() *http.Client {
	if k.httpClient == nil {
		return &http.Client{Timeout: defaultRPCTimeout}
	}
	return k.httpClient
}

// Start begins the keeper main loop.
func (k *Keeper) Start(ctx context.Context) {
	defer close(k.shutdown)
	ticker := time.NewTicker(k.cycleInterval)
	defer ticker.Stop()
	k.logger.Info("Keeper starting", "interval", k.cycleInterval)

	for {
		select {
		case <-ctx.Done():
			k.logger.Info("Keeper shutting down")
			return
		case <-k.shutdown:
			return
		case <-ticker.C:
			if err := k.Cycle(ctx); err != nil {
				k.logger.Error("Keeper cycle failed", "error", err)
				k.metrics.RecordRPCError("keeper_cycle_failure")
			}
		}
	}
}

// Cycle performs one keeper cycle.
func (k *Keeper) Cycle(ctx context.Context) error {
	ctx, span := k.tracer.Start(ctx, "keeper.cycle")
	defer span.End()

	k.logger.Info("Starting keeper cycle")
	expired, err := k.queryExpiredEscrows(ctx)
	if err != nil {
		k.logger.Error("Failed to query expired escrows", "error", err)
		return err
	}
	k.logger.Info("Found expired escrows", "count", len(expired))

	successCount := 0
	failureCount := 0
	for i, escrow := range expired {
		if i >= k.maxSubmissionsPerCycle {
			break
		}
		if err := k.claimRefund(ctx, &escrow); err != nil {
			failureCount++
			k.logger.Error("Failed claim refund", "escrow_id", escrow.EscrowID, "error", err)
			k.metrics.RecordRPCError("keeper_claim_refund_failure")
		} else {
			successCount++
			k.logger.Info("Successful claim refund", "escrow_id", escrow.EscrowID)
			k.metrics.RecordEscrowEvent("claim_refund_success")
		}
	}
	k.logger.Info("Keeper cycle complete", "found", len(expired), "successes", successCount, "failures", failureCount)
	return nil
}

func (k *Keeper) queryExpiredEscrows(ctx context.Context) ([]EscrowState, error) {
	nowFn := k.now
	if nowFn == nil {
		nowFn = time.Now
	}
	return k.queryExpiredEscrowsAt(ctx, nowFn().Unix())
}

func (k *Keeper) queryExpiredEscrowsAt(_ context.Context, now int64) ([]EscrowState, error) {
	if k.eventStore == nil {
		return nil, errors.New("keeper event store is not configured")
	}

	var expired []EscrowState
	allEvents := k.eventStore.ListAll()
	decodeFn := k.decodePayload
	if decodeFn == nil {
		decodeFn = decodeEventPayload
	}

	for _, event := range allEvents {
		if event.State != store.StateObserved {
			continue
		}
		// Decode event payload to get unlock time
		payload, err := decodeFn(event.EventID)
		if err != nil {
			if k.logger != nil {
				k.logger.Debug("Skipping unparseable or non-funded keeper event", "event_id", event.EventID, "reason", err)
			}
			continue
		}
		if now > payload.UnlockTime {
			var payoutCopy *big.Int
			if payload.PayoutAmount != nil {
				payoutCopy = new(big.Int).Set(payload.PayoutAmount)
			}
			expired = append(expired, EscrowState{
				EventID:      event.EventID,
				EscrowID:     payload.EscrowID,
				ProfileHash:  payload.ProfileHashHex,
				PayoutAmount: payoutCopy,
				UnlockTime:   payload.UnlockTime,
				Status:       "FUNDED",
			})
		}
	}
	return expired, nil
}

// EscrowEventMetadata holds serialized escrow fields stored in IdempotencyStore events.
type EscrowEventMetadata struct {
	EventID        string   `json:"event_id,omitempty"`
	EscrowID       uint64   `json:"escrow_id"`
	UnlockTime     int64    `json:"unlock_time"`
	ProfileHashHex string   `json:"profile_hash_hex"`
	PayoutAmount   *big.Int `json:"payout_amount"`
	Status         string   `json:"status"`
}

// EncodeEventPayload validates and encodes escrow metadata into a canonical JSON event payload
// suitable for storage in IdempotencyStore.
func EncodeEventPayload(meta EscrowEventMetadata) (string, error) {
	if meta.EscrowID == 0 {
		return "", errors.New("escrow_id must be greater than zero")
	}
	if meta.UnlockTime <= 0 {
		return "", errors.New("unlock_time must be a positive unix timestamp")
	}
	hashHex, err := normalizeProfileHashHex(meta.ProfileHashHex)
	if err != nil {
		return "", err
	}
	if meta.PayoutAmount == nil || meta.PayoutAmount.Sign() <= 0 {
		return "", errors.New("payout_amount must be strictly positive")
	}
	status := strings.ToUpper(strings.TrimSpace(meta.Status))
	if status == "" {
		status = "FUNDED"
	}

	raw := struct {
		EventID        string `json:"event_id,omitempty"`
		EscrowID       uint64 `json:"escrow_id"`
		UnlockTime     int64  `json:"unlock_time"`
		ProfileHashHex string `json:"profile_hash_hex"`
		PayoutAmount   string `json:"payout_amount"`
		Status         string `json:"status"`
	}{
		EventID:        strings.TrimSpace(meta.EventID),
		EscrowID:       meta.EscrowID,
		UnlockTime:     meta.UnlockTime,
		ProfileHashHex: hashHex,
		PayoutAmount:   meta.PayoutAmount.String(),
		Status:         status,
	}

	encoded, err := json.Marshal(raw)
	if err != nil {
		return "", fmt.Errorf("marshal escrow event payload: %w", err)
	}
	return string(encoded), nil
}

// StoreObservedEscrow encodes escrow metadata and stores it as an observed event in eventStore.
func StoreObservedEscrow(eventStore store.IdempotencyStore, meta EscrowEventMetadata) (string, error) {
	if eventStore == nil {
		return "", errors.New("event store must not be nil")
	}
	payload, err := EncodeEventPayload(meta)
	if err != nil {
		return "", err
	}
	if err := eventStore.RecordObserved(payload); err != nil {
		return "", err
	}
	return payload, nil
}

func decodeEventPayload(eventID string) (*eventPayloadDetails, error) {
	trimmed := strings.TrimSpace(eventID)
	if trimmed == "" {
		return nil, errors.New("empty event payload")
	}

	if strings.HasPrefix(trimmed, "{") {
		return decodeJSONEventPayload(trimmed)
	}
	if strings.Contains(trimmed, ":") {
		return decodeDelimitedEventPayload(trimmed)
	}
	return nil, errors.New("malformed event payload: unrecognized format")
}

func decodeJSONEventPayload(raw string) (*eventPayloadDetails, error) {
	var parsed struct {
		EscrowID       *uint64         `json:"escrow_id"`
		UnlockTime     *int64          `json:"unlock_time"`
		ProfileHashHex string          `json:"profile_hash_hex"`
		ProfileHash    string          `json:"profile_hash"`
		PayoutAmount   json.RawMessage `json:"payout_amount"`
		Status         string          `json:"status"`
		EventType      string          `json:"event_type"`
	}
	if err := json.Unmarshal([]byte(raw), &parsed); err != nil {
		return nil, fmt.Errorf("malformed json event payload: %w", err)
	}

	if !isFundedEscrowEvent(parsed.Status, parsed.EventType) {
		return nil, fmt.Errorf("non-funded escrow event (status=%q, event_type=%q)", parsed.Status, parsed.EventType)
	}
	if parsed.EscrowID == nil || *parsed.EscrowID == 0 {
		return nil, errors.New("missing or zero escrow_id")
	}
	if parsed.UnlockTime == nil || *parsed.UnlockTime <= 0 {
		return nil, errors.New("missing or non-positive unlock_time")
	}

	profileHex := parsed.ProfileHashHex
	if strings.TrimSpace(profileHex) == "" {
		profileHex = parsed.ProfileHash
	}
	normalizedHash, err := normalizeProfileHashHex(profileHex)
	if err != nil {
		return nil, err
	}

	payoutAmount, err := parsePositiveBigIntJSON(parsed.PayoutAmount)
	if err != nil {
		return nil, err
	}

	return &eventPayloadDetails{
		UnlockTime:     *parsed.UnlockTime,
		EscrowID:       *parsed.EscrowID,
		ProfileHashHex: normalizedHash,
		PayoutAmount:   payoutAmount,
	}, nil
}

func decodeDelimitedEventPayload(raw string) (*eventPayloadDetails, error) {
	// Supported delimited form: funded:<escrow_id>:<unlock_time>:<profile_hash_hex>:<payout_amount>[:<id>]
	parts := strings.Split(raw, ":")
	if len(parts) < 5 {
		return nil, errors.New("malformed delimited event payload")
	}
	if !isFundedEscrowEvent(parts[0], "") {
		return nil, fmt.Errorf("non-funded escrow event prefix %q", parts[0])
	}

	escrowID, err := strconv.ParseUint(strings.TrimSpace(parts[1]), 10, 64)
	if err != nil || escrowID == 0 {
		return nil, errors.New("invalid escrow_id in event payload")
	}

	unlockTime, err := strconv.ParseInt(strings.TrimSpace(parts[2]), 10, 64)
	if err != nil || unlockTime <= 0 {
		return nil, errors.New("invalid unlock_time in event payload")
	}

	normalizedHash, err := normalizeProfileHashHex(parts[3])
	if err != nil {
		return nil, err
	}

	payoutAmount, ok := new(big.Int).SetString(strings.TrimSpace(parts[4]), 10)
	if !ok || payoutAmount.Sign() <= 0 {
		return nil, errors.New("invalid or non-positive payout_amount in event payload")
	}

	return &eventPayloadDetails{
		UnlockTime:     unlockTime,
		EscrowID:       escrowID,
		ProfileHashHex: normalizedHash,
		PayoutAmount:   payoutAmount,
	}, nil
}

func isFundedEscrowEvent(status, eventType string) bool {
	s := strings.ToUpper(strings.TrimSpace(status))
	if s != "" {
		return s == "FUNDED"
	}
	t := strings.ToLower(strings.TrimSpace(eventType))
	switch t {
	case "funded", "created", "escrow_funded", "escrow_created":
		return true
	default:
		return false
	}
}

func normalizeProfileHashHex(raw string) (string, error) {
	clean := strings.ToLower(strings.TrimSpace(raw))
	if len(clean) != 64 {
		return "", fmt.Errorf("invalid profile_hash_hex length: expected 64 hex chars, got %d", len(clean))
	}
	if _, err := hex.DecodeString(clean); err != nil {
		return "", fmt.Errorf("invalid profile_hash_hex: %w", err)
	}
	return clean, nil
}

func parsePositiveBigIntJSON(raw json.RawMessage) (*big.Int, error) {
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == "" || trimmed == "null" {
		return nil, errors.New("missing payout_amount")
	}
	if strings.HasPrefix(trimmed, "\"") {
		var strVal string
		if err := json.Unmarshal(raw, &strVal); err != nil {
			return nil, fmt.Errorf("invalid string payout_amount: %w", err)
		}
		trimmed = strings.TrimSpace(strVal)
	}
	if trimmed == "" {
		return nil, errors.New("empty payout_amount")
	}
	amount, ok := new(big.Int).SetString(trimmed, 10)
	if !ok || amount.Sign() <= 0 {
		return nil, errors.New("payout_amount must be a positive integer")
	}
	return amount, nil
}

type eventPayloadDetails struct {
	UnlockTime     int64
	EscrowID       uint64
	ProfileHashHex string
	PayoutAmount   *big.Int
}

// claimRefund constructs, signs, and submits a claim_refund transaction for the given escrow.
func (k *Keeper) claimRefund(ctx context.Context, escrow *EscrowState) error {
	ctx, span := k.tracer.Start(ctx, "claimer.claim_refund")
	defer span.End()

	latestLedger, err := k.getLatestLedger(ctx)
	if err != nil {
		return fmt.Errorf("failed to get latest ledger: %w", err)
	}

	txXDR, err := k.buildClaimRefundTransaction(escrow, latestLedger)
	if err != nil {
		return fmt.Errorf("failed to build transaction: %w", err)
	}

	signature, err := k.signer.Sign(ctx, []byte(txXDR))
	if err != nil {
		return fmt.Errorf("failed to sign transaction: %w", err)
	}

	hash, err := k.submitTransaction(ctx, txXDR, signature)
	if err != nil {
		return fmt.Errorf("failed to submit transaction: %w", err)
	}

	if err := k.eventStore.ClaimForProcessing(escrow.EventID); err != nil {
		k.logger.Warn("Event already claimed", "event_id", escrow.EventID)
	}
	k.logger.Info("Claim refund submitted", "tx_hash", hash, "escrow_id", escrow.EscrowID)
	return nil
}

// getLatestLedger returns the latest ledger sequence from the Soroban RPC.
func (k *Keeper) getLatestLedger(ctx context.Context) (uint32, error) {
	reqBody := struct {
		JSONRPC string `json:"jsonrpc"`
		ID      int    `json:"id"`
		Method  string `json:"method"`
	}{
		JSONRPC: "2.0",
		ID:      1,
		Method:  "getLatestLedger",
	}
	jsonBytes, err := json.Marshal(reqBody)
	if err != nil {
		return 0, fmt.Errorf("marshal error: %w", err)
	}
	req, err := http.NewRequestWithContext(ctx, "POST", k.rpcURL, bytes.NewReader(jsonBytes))
	if err != nil {
		return 0, fmt.Errorf("create request error: %w", err)
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := k.clientOrDefault().Do(req)
	if err != nil {
		return 0, fmt.Errorf("RPC HTTP error: %w", err)
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return 0, fmt.Errorf("read body error: %w", err)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return 0, fmt.Errorf("RPC HTTP status %d: %s", resp.StatusCode, string(body))
	}
	var result struct {
		Result struct {
			Sequence uint32 `json:"sequence"`
		} `json:"result"`
		Error *struct {
			Code    int    `json:"code"`
			Message string `json:"message"`
		} `json:"error,omitempty"`
	}
	if err := json.Unmarshal(body, &result); err != nil {
		return 0, fmt.Errorf("unmarshal error: %w", err)
	}
	if result.Error != nil {
		return 0, fmt.Errorf("RPC error: %d: %s", result.Error.Code, result.Error.Message)
	}
	return result.Result.Sequence, nil
}

// buildClaimRefundTransaction builds a base64-encoded Soroban claim_refund
// invoke-host-function TransactionV1Envelope XDR for the given escrow.
func (k *Keeper) buildClaimRefundTransaction(escrow *EscrowState, latestLedger uint32) (string, error) {
	if escrow == nil {
		return "", errors.New("escrow state must not be nil")
	}
	if k.signer == nil {
		return "", errors.New("keeper signer must not be nil")
	}

	ctx, cancel := context.WithTimeout(context.Background(), defaultRPCTimeout)
	defer cancel()

	pubKey, err := k.signer.PublicKey(ctx)
	if err != nil {
		return "", fmt.Errorf("load keeper signer public key: %w", err)
	}

	return tx.BuildClaimRefundTx(tx.ClaimRefundTxParams{
		ContractID:     k.contractID,
		SourcePublic:   ed25519.PublicKey(pubKey),
		EscrowID:       escrow.EscrowID,
		SequenceNumber: int64(latestLedger) + 1,
	})
}

// submitTransaction submits a signed transaction to the Soroban network.
func (k *Keeper) submitTransaction(ctx context.Context, txXDR string, signature []byte) (string, error) {
	signedXDR := txXDR
	if len(signature) > 0 {
		if k.signer == nil {
			return "", errors.New("keeper signer must not be nil")
		}
		pubKey, err := k.signer.PublicKey(ctx)
		if err != nil {
			return "", fmt.Errorf("load signer public key for signature attachment: %w", err)
		}
		signedXDR, err = tx.AttachTransactionSignature(txXDR, ed25519.PublicKey(pubKey), signature)
		if err != nil {
			return "", fmt.Errorf("attach transaction signature: %w", err)
		}
	}

	reqBody := map[string]string{"transaction": signedXDR}
	jsonBytes, err := json.Marshal(reqBody)
	if err != nil {
		return "", fmt.Errorf("marshal error: %w", err)
	}
	req, err := http.NewRequestWithContext(ctx, "POST", k.rpcURL+"/transactions", bytes.NewReader(jsonBytes))
	if err != nil {
		return "", fmt.Errorf("create request error: %w", err)
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := k.clientOrDefault().Do(req)
	if err != nil {
		return "", fmt.Errorf("RPC HTTP submit error: %w", err)
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return "", fmt.Errorf("read submit body error: %w", err)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return "", fmt.Errorf("RPC HTTP submit status %d: %s", resp.StatusCode, string(body))
	}
	var result struct {
		Hash string `json:"hash"`
	}
	if err := json.Unmarshal(body, &result); err != nil {
		return "", fmt.Errorf("unmarshal submit response error: %w", err)
	}
	return result.Hash, nil
}
