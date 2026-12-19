package keeper

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"math/big"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/soroban-anchor-gate/relay/internal/store"
	"github.com/soroban-anchor-gate/relay/internal/telemetry"
)

// mockSigner records every message it signs and can be configured to fail for
// specific escrow IDs.
type mockSigner struct {
	mu       sync.Mutex
	signed   [][]byte
	failFunc func(message []byte) bool
}

func (s *mockSigner) Sign(_ context.Context, message []byte) ([]byte, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.signed = append(s.signed, append([]byte(nil), message...))
	if s.failFunc != nil && s.failFunc(message) {
		return nil, errors.New("mock signer failure")
	}
	return []byte("mock-signature"), nil
}

func (s *mockSigner) PublicKey(context.Context) ([]byte, error) {
	return []byte("mock-public-key"), nil
}

func (s *mockSigner) signedCount() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.signed)
}

func (s *mockSigner) signedMessages() [][]byte {
	s.mu.Lock()
	defer s.mu.Unlock()
	cp := make([][]byte, len(s.signed))
	for i, msg := range s.signed {
		cp[i] = append([]byte(nil), msg...)
	}
	return cp
}

// mockRPCServer emulates the Soroban RPC methods the keeper calls:
// getLatestLedger and /transactions. It records every submitted transaction.
type mockRPCServer struct {
	*httptest.Server
	mu          sync.Mutex
	submissions []string
	ledgerCalls int32
}

func newMockRPCServer(t *testing.T) *mockRPCServer {
	t.Helper()
	m := &mockRPCServer{}
	m.Server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.URL.Path == "/" && r.Method == http.MethodPost:
			atomic.AddInt32(&m.ledgerCalls, 1)
			w.Header().Set("Content-Type", "application/json")
			_, _ = fmt.Fprint(w, `{"jsonrpc":"2.0","id":1,"result":{"sequence":4242}}`)
		case r.URL.Path == "/transactions" && r.Method == http.MethodPost:
			body, err := io.ReadAll(r.Body)
			if err != nil {
				http.Error(w, "read body failed", http.StatusBadRequest)
				return
			}
			var payload struct {
				Transaction string `json:"transaction"`
			}
			if err := json.Unmarshal(body, &payload); err != nil {
				http.Error(w, "invalid json", http.StatusBadRequest)
				return
			}
			m.mu.Lock()
			m.submissions = append(m.submissions, payload.Transaction)
			m.mu.Unlock()

			w.Header().Set("Content-Type", "application/json")
			_, _ = fmt.Fprintf(w, `{"hash":"tx-hash-%d"}`, len(m.submissions))
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(m.Server.Close)
	return m
}

func (m *mockRPCServer) submissionCount() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	return len(m.submissions)
}

func (m *mockRPCServer) submittedTransactions() []string {
	m.mu.Lock()
	defer m.mu.Unlock()
	cp := make([]string, len(m.submissions))
	copy(cp, m.submissions)
	return cp
}

func escrowIDBytes(id uint64) []byte {
	buf := make([]byte, 8)
	binary.BigEndian.PutUint64(buf, id)
	return buf
}

type testEscrow struct {
	eventID    string
	escrowID   uint64
	unlockTime int64
}

// newTestKeeper builds a keeper wired to an in-memory event store, the mock
// signer, the mock RPC server, and an injected payload decoder so each test
// can control escrow unlock times deterministically.
func newTestKeeper(t *testing.T, rpcURL string, events []testEscrow, signer Signer, maxSubmissions int) (*Keeper, *store.MemoryStore, *telemetry.Metrics, func() time.Time) {
	t.Helper()
	eventStore := store.NewMemoryStore(1)
	unlockByID := make(map[string]int64, len(events))
	escrowByEvent := make(map[string]uint64, len(events))
	for _, ev := range events {
		if err := eventStore.RecordObserved(ev.eventID); err != nil {
			t.Fatalf("RecordObserved(%s): %v", ev.eventID, err)
		}
		unlockByID[ev.eventID] = ev.unlockTime
		escrowByEvent[ev.eventID] = ev.escrowID
	}

	var nowMu sync.Mutex
	now := time.Unix(2_000_000_000, 0)
	metrics := telemetry.NewMetrics()
	k := NewKeeper(
		rpcURL,
		"CCONTRACTTESTID",
		eventStore,
		signer,
		WithMaxSubmissionsPerCycle(maxSubmissions),
		WithMetrics(metrics),
	)
	k.now = func() time.Time {
		nowMu.Lock()
		defer nowMu.Unlock()
		return now
	}
	k.decodePayload = func(eventID string) (*eventPayloadDetails, error) {
		unlock, ok := unlockByID[eventID]
		if !ok {
			return nil, errors.New("unknown event")
		}
		return &eventPayloadDetails{
			UnlockTime:     unlock,
			EscrowID:       escrowByEvent[eventID],
			ProfileHashHex: "profile-hash",
		}, nil
	}
	return k, eventStore, metrics, func() time.Time {
		nowMu.Lock()
		defer nowMu.Unlock()
		return now
	}
}

func rpcErrorCount(metrics *telemetry.Metrics, method string) float64 {
	families, err := metrics.Registry().Gather()
	if err != nil {
		return -1
	}
	for _, family := range families {
		if family.GetName() != "rpc_errors_total" {
			continue
		}
		for _, metric := range family.GetMetric() {
			for _, label := range metric.GetLabel() {
				if label.GetName() == "method" && label.GetValue() == method {
					return metric.GetCounter().GetValue()
				}
			}
		}
	}
	return 0
}

func TestKeeper_CycleRespectsMaxSubmissionsPerCycle(t *testing.T) {
	rpc := newMockRPCServer(t)
	signer := &mockSigner{}

	now := time.Unix(2_000_000_000, 0).Unix()
	events := make([]testEscrow, 0, 5)
	for i := 1; i <= 5; i++ {
		events = append(events, testEscrow{
			eventID:    fmt.Sprintf("ev-%d", i),
			escrowID:   uint64(i),
			unlockTime: now - 3600,
		})
	}

	k, eventStore, _, _ := newTestKeeper(t, rpc.URL, events, signer, 2)
	if err := k.Cycle(context.Background()); err != nil {
		t.Fatalf("Cycle error: %v", err)
	}

	if got := rpc.submissionCount(); got != 2 {
		t.Fatalf("expected maxSubmissionsPerCycle=2 to cap submissions, got %d", got)
	}
	if got := signer.signedCount(); got != 2 {
		t.Fatalf("expected 2 signed transactions, got %d", got)
	}
	if got := atomic.LoadInt32(&rpc.ledgerCalls); got != 2 {
		t.Fatalf("expected 2 getLatestLedger calls, got %d", got)
	}

	processing := 0
	for _, rec := range eventStore.ListAll() {
		if rec.State == store.StateProcessing {
			processing++
		}
	}
	if processing != 2 {
		t.Fatalf("expected exactly 2 claimed events, got %d", processing)
	}
}

func TestKeeper_CycleSkipsNonExpiredEscrows(t *testing.T) {
	rpc := newMockRPCServer(t)
	signer := &mockSigner{}

	now := time.Unix(2_000_000_000, 0).Unix()
	events := []testEscrow{
		{eventID: "ev-expired-1", escrowID: 201, unlockTime: now - 60},
		{eventID: "ev-future-1", escrowID: 202, unlockTime: now + 3600},
		{eventID: "ev-expired-2", escrowID: 203, unlockTime: now - 1},
		{eventID: "ev-future-2", escrowID: 204, unlockTime: now + 1},
	}

	k, eventStore, _, _ := newTestKeeper(t, rpc.URL, events, signer, 10)

	// A non-observed event must be skipped even if its unlock time has passed.
	if err := eventStore.ClaimForProcessing("ev-expired-1"); err != nil {
		t.Fatalf("seed claimed event: %v", err)
	}
	if err := eventStore.RecordObserved("ev-expired-1"); err != nil {
		t.Fatalf("re-observe event: %v", err)
	}
	// Re-mark as processing so queryExpiredEscrows must ignore it.
	if err := eventStore.ClaimForProcessing("ev-expired-1"); err != nil {
		t.Fatalf("mark processing: %v", err)
	}

	if err := k.Cycle(context.Background()); err != nil {
		t.Fatalf("Cycle error: %v", err)
	}

	if got := rpc.submissionCount(); got != 1 {
		t.Fatalf("expected only the single expired observed escrow to be submitted, got %d", got)
	}
	signed := signer.signedMessages()
	if len(signed) != 1 || !bytes.Contains(signed[0], escrowIDBytes(203)) {
		t.Fatalf("expected escrow 203 to be signed and submitted, got %d signed messages", len(signed))
	}
	for _, nonExpiredID := range []uint64{202, 204} {
		for _, tx := range signed {
			if bytes.Contains(tx, escrowIDBytes(nonExpiredID)) {
				t.Fatalf("non-expired escrow %d must not be submitted", nonExpiredID)
			}
		}
	}

	for _, eventID := range []string{"ev-future-1", "ev-future-2", "ev-expired-1"} {
		state, ok := eventStore.GetEventState(eventID)
		if !ok {
			t.Fatalf("event %s missing from store", eventID)
		}
		if eventID == "ev-expired-1" && state != store.StateProcessing {
			t.Fatalf("expected pre-claimed event to stay processing, got %s", state)
		}
		if eventID != "ev-expired-1" && state != store.StateObserved {
			t.Fatalf("expected non-expired event %s to stay observed, got %s", eventID, state)
		}
	}
}

func TestKeeper_CycleBoundaryUnlockTimeIsNotExpired(t *testing.T) {
	rpc := newMockRPCServer(t)
	signer := &mockSigner{}

	now := time.Unix(2_000_000_000, 0).Unix()
	events := []testEscrow{
		{eventID: "ev-boundary", escrowID: 301, unlockTime: now},
		{eventID: "ev-past", escrowID: 302, unlockTime: now - 1},
	}

	k, _, _, _ := newTestKeeper(t, rpc.URL, events, signer, 10)
	if err := k.Cycle(context.Background()); err != nil {
		t.Fatalf("Cycle error: %v", err)
	}

	signed := signer.signedMessages()
	if len(signed) != 1 || !bytes.Contains(signed[0], escrowIDBytes(302)) {
		t.Fatalf("expected only escrow 302 (unlock strictly in the past) to be submitted, got %d signed messages", len(signed))
	}
}

func TestKeeper_CycleCountsErrorsAndContinues(t *testing.T) {
	rpc := newMockRPCServer(t)
	now := time.Unix(2_000_000_000, 0).Unix()
	events := []testEscrow{
		{eventID: "ev-ok", escrowID: 402, unlockTime: now - 60},
		{eventID: "ev-fail", escrowID: 401, unlockTime: now - 60},
	}

	// Signing escrow 401 fails; the keeper records a failure but keeps going
	// and still submits the other escrow.
	signer := &mockSigner{failFunc: func(message []byte) bool {
		return bytes.Contains(message, escrowIDBytes(401))
	}}
	k, eventStore, metrics, _ := newTestKeeper(t, rpc.URL, events, signer, 10)
	if err := k.Cycle(context.Background()); err != nil {
		t.Fatalf("Cycle must return nil when individual claims fail, got %v", err)
	}

	if got := signer.signedCount(); got != 2 {
		t.Fatalf("expected both escrows to be attempted, got %d signed transactions", got)
	}
	if got := rpc.submissionCount(); got != 1 {
		t.Fatalf("expected 1 successful submission, got %d", got)
	}
	okState, _ := eventStore.GetEventState("ev-ok")
	if okState != store.StateProcessing {
		t.Fatalf("expected successful escrow to be claimed, got %s", okState)
	}
	failState, _ := eventStore.GetEventState("ev-fail")
	if failState != store.StateObserved {
		t.Fatalf("expected failed escrow to remain observed, got %s", failState)
	}
	if got := rpcErrorCount(metrics, "keeper_claim_refund_failure"); got != 1 {
		t.Fatalf("expected exactly 1 failure recorded, got %v", got)
	}
}

func TestKeeper_CycleSignerErrorCountsFailure(t *testing.T) {
	rpc := newMockRPCServer(t)
	now := time.Unix(2_000_000_000, 0).Unix()
	events := []testEscrow{
		{eventID: "ev-sign-fail", escrowID: 501, unlockTime: now - 60},
	}
	signer := &mockSigner{failFunc: func([]byte) bool { return true }}
	k, eventStore, metrics, _ := newTestKeeper(t, rpc.URL, events, signer, 10)

	if err := k.Cycle(context.Background()); err != nil {
		t.Fatalf("Cycle error: %v", err)
	}
	if rpc.submissionCount() != 0 {
		t.Fatalf("expected no submission when signing fails, got %d", rpc.submissionCount())
	}
	if state, _ := eventStore.GetEventState("ev-sign-fail"); state != store.StateObserved {
		t.Fatalf("expected failed escrow to remain observed, got %s", state)
	}
	if got := rpcErrorCount(metrics, "keeper_claim_refund_failure"); got != 1 {
		t.Fatalf("expected 1 failure metric, got %v", got)
	}
}

const validProfileHash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

type noopSigner struct{}

func (noopSigner) Sign(_ context.Context, _ []byte) ([]byte, error) {
	return make([]byte, 64), nil
}

func (noopSigner) PublicKey(_ context.Context) ([]byte, error) {
	return make([]byte, 32), nil
}

func TestDecodeEventPayload_ValidJSONAndDelimited(t *testing.T) {
	amount := new(big.Int).SetInt64(9800000)
	unlockTime := int64(1700000000)

	encoded, err := EncodeEventPayload(EscrowEventMetadata{
		EventID:        "evt-42",
		EscrowID:       42,
		UnlockTime:     unlockTime,
		ProfileHashHex: "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF",
		PayoutAmount:   amount,
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("EncodeEventPayload unexpected error: %v", err)
	}

	details, err := decodeEventPayload(encoded)
	if err != nil {
		t.Fatalf("decodeEventPayload(JSON) failed: %v", err)
	}
	if details.EscrowID != 42 {
		t.Fatalf("expected EscrowID 42, got %d", details.EscrowID)
	}
	if details.UnlockTime != unlockTime {
		t.Fatalf("expected UnlockTime %d, got %d", unlockTime, details.UnlockTime)
	}
	if details.ProfileHashHex != validProfileHash {
		t.Fatalf("expected ProfileHashHex %s, got %s", validProfileHash, details.ProfileHashHex)
	}
	if details.PayoutAmount.Cmp(amount) != 0 {
		t.Fatalf("expected PayoutAmount %s, got %s", amount.String(), details.PayoutAmount.String())
	}

	rawNumeric := `{"escrow_id":99,"unlock_time":1700000100,"profile_hash_hex":"` + validProfileHash + `","payout_amount":1500000000,"event_type":"created"}`
	numericDetails, err := decodeEventPayload(rawNumeric)
	if err != nil {
		t.Fatalf("decodeEventPayload(numeric JSON) failed: %v", err)
	}
	if numericDetails.EscrowID != 99 || numericDetails.PayoutAmount.Cmp(big.NewInt(1500000000)) != 0 {
		t.Fatalf("unexpected numeric details: %+v", numericDetails)
	}

	delimited := "funded:77:1700000200:" + validProfileHash + ":42000000:evt-77"
	delimDetails, err := decodeEventPayload(delimited)
	if err != nil {
		t.Fatalf("decodeEventPayload(delimited) failed: %v", err)
	}
	if delimDetails.EscrowID != 77 || delimDetails.UnlockTime != 1700000200 || delimDetails.PayoutAmount.Cmp(big.NewInt(42000000)) != 0 {
		t.Fatalf("unexpected delimited details: %+v", delimDetails)
	}
}

func TestDecodeEventPayload_SkipsMalformedAndNonFundedWithoutPanic(t *testing.T) {
	cases := []struct {
		name    string
		payload string
	}{
		{name: "empty string", payload: ""},
		{name: "whitespace", payload: "   "},
		{name: "legacy opaque id", payload: "0000000001-0000000001"},
		{name: "invalid json", payload: "{bad-json"},
		{name: "empty json object", payload: "{}"},
		{name: "zero escrow_id", payload: `{"escrow_id":0,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"FUNDED"}`},
		{name: "negative unlock_time", payload: `{"escrow_id":1,"unlock_time":-5,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"FUNDED"}`},
		{name: "short profile hash", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"abcd","payout_amount":"100","status":"FUNDED"}`},
		{name: "non-hex profile hash", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz","payout_amount":"100","status":"FUNDED"}`},
		{name: "zero payout_amount", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"0","status":"FUNDED"}`},
		{name: "negative payout_amount", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"-500","status":"FUNDED"}`},
		{name: "non-numeric payout_amount", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"abc","status":"FUNDED"}`},
		{name: "non-funded status disbursed", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"DISBURSED"}`},
		{name: "non-funded status refunded", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"REFUNDED"}`},
		{name: "non-funded status disputed", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","status":"DISPUTED"}`},
		{name: "non-funded event_type disbursed", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100","event_type":"disbursed"}`},
		{name: "missing status and event_type", payload: `{"escrow_id":1,"unlock_time":1700000000,"profile_hash_hex":"` + validProfileHash + `","payout_amount":"100"}`},
		{name: "delimited non-funded prefix", payload: "disbursed:1:1700000000:" + validProfileHash + ":100"},
		{name: "delimited too few fields", payload: "funded:1:1700000000"},
		{name: "delimited bad escrow id", payload: "funded:notanumber:1700000000:" + validProfileHash + ":100"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			details, err := decodeEventPayload(tc.payload)
			if err == nil {
				t.Fatalf("expected error for %s, got %+v", tc.name, details)
			}
			if details != nil {
				t.Fatalf("expected nil details on error, got %+v", details)
			}
		})
	}
}

func TestKeeperQueryExpiredEscrows_ExpiredVsUnexpiredAndNonFunded(t *testing.T) {
	now := time.Now().Unix()
	st := store.NewMemoryStore(5000)

	// 1. Expired funded escrow -> must be returned with real parsed fields
	expiredAmount, _ := new(big.Int).SetString("250000000000000000000", 10)
	_, err := StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-expired",
		EscrowID:       101,
		UnlockTime:     now - 3600,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   expiredAmount,
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store expired escrow: %v", err)
	}

	// 2. Boundary expired funded escrow (unlockTime == now - 1) -> must be returned
	_, err = StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-past-1s",
		EscrowID:       102,
		UnlockTime:     now - 1,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(5000),
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store boundary past escrow: %v", err)
	}

	// 3. Exact boundary (unlockTime == now) -> not yet strictly expired
	_, err = StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-exact-boundary",
		EscrowID:       106,
		UnlockTime:     now,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(6000),
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store exact boundary escrow: %v", err)
	}

	// 4. Unexpired funded escrow (unlockTime > now) -> must NOT be returned
	_, err = StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-unexpired",
		EscrowID:       103,
		UnlockTime:     now + 3600,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(7500),
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store unexpired escrow: %v", err)
	}

	// 5. Non-funded expired escrow (DISBURSED) -> must be skipped
	_, err = StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-disbursed",
		EscrowID:       104,
		UnlockTime:     now - 7200,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(9000),
		Status:         "DISBURSED",
	})
	if err != nil {
		t.Fatalf("store disbursed escrow: %v", err)
	}

	// 6. Already completed in store -> must be skipped even though expired and FUNDED
	completedPayload, err := StoreObservedEscrow(st, EscrowEventMetadata{
		EventID:        "evt-completed",
		EscrowID:       105,
		UnlockTime:     now - 7200,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(9999),
		Status:         "FUNDED",
	})
	if err != nil {
		t.Fatalf("store completed escrow: %v", err)
	}
	if err := st.MarkCompleted(completedPayload); err != nil {
		t.Fatalf("mark completed: %v", err)
	}

	// 7. Malformed payloads in store -> must be skipped without panicking
	_ = st.RecordObserved("malformed-legacy-event-id")
	_ = st.RecordObserved("{corrupt-json")

	k := NewKeeper(
		"https://soroban-testnet.stellar.org",
		"CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT",
		st,
		noopSigner{},
		WithLogger(slog.New(slog.NewTextHandler(io.Discard, nil))),
	)

	expired, err := k.queryExpiredEscrowsAt(context.Background(), now)
	if err != nil {
		t.Fatalf("queryExpiredEscrowsAt failed: %v", err)
	}

	if len(expired) != 2 {
		t.Fatalf("expected exactly 2 expired funded escrows, got %d: %+v", len(expired), expired)
	}

	byID := make(map[uint64]EscrowState, len(expired))
	for _, esc := range expired {
		byID[esc.EscrowID] = esc
	}

	esc101, ok := byID[101]
	if !ok {
		t.Fatal("expected escrow 101 to be returned")
	}
	if esc101.UnlockTime != now-3600 {
		t.Fatalf("escrow 101 UnlockTime = %d, want %d", esc101.UnlockTime, now-3600)
	}
	if esc101.ProfileHash != validProfileHash {
		t.Fatalf("escrow 101 ProfileHash = %s, want %s", esc101.ProfileHash, validProfileHash)
	}
	if esc101.PayoutAmount.Cmp(expiredAmount) != 0 {
		t.Fatalf("escrow 101 PayoutAmount = %s, want %s", esc101.PayoutAmount.String(), expiredAmount.String())
	}
	if esc101.Status != "FUNDED" {
		t.Fatalf("escrow 101 Status = %q, want FUNDED", esc101.Status)
	}

	esc102, ok := byID[102]
	if !ok {
		t.Fatal("expected boundary escrow 102 to be returned")
	}
	if esc102.PayoutAmount.Cmp(big.NewInt(5000)) != 0 {
		t.Fatalf("escrow 102 PayoutAmount = %s, want 5000", esc102.PayoutAmount.String())
	}
}

func TestKeeperQueryExpiredEscrows_DurableStoreAndNilStore(t *testing.T) {
	storePath := filepath.Join(t.TempDir(), "keeper_state.json")
	durable, err := store.NewDurableFileStore(storePath, 100)
	if err != nil {
		t.Fatalf("NewDurableFileStore: %v", err)
	}
	defer func() { _ = durable.Close() }()

	past := time.Now().Unix() - 120
	future := time.Now().Unix() + 1200

	if _, err := StoreObservedEscrow(durable, EscrowEventMetadata{
		EscrowID:       55,
		UnlockTime:     past,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(123456),
		Status:         "FUNDED",
	}); err != nil {
		t.Fatalf("store durable past escrow: %v", err)
	}
	if _, err := StoreObservedEscrow(durable, EscrowEventMetadata{
		EscrowID:       56,
		UnlockTime:     future,
		ProfileHashHex: validProfileHash,
		PayoutAmount:   big.NewInt(654321),
		Status:         "FUNDED",
	}); err != nil {
		t.Fatalf("store durable future escrow: %v", err)
	}

	reloaded, err := store.NewDurableFileStore(storePath, 100)
	if err != nil {
		t.Fatalf("reload DurableFileStore: %v", err)
	}
	defer func() { _ = reloaded.Close() }()

	k := NewKeeper(
		"https://soroban-testnet.stellar.org",
		"CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT",
		reloaded,
		noopSigner{},
		WithLogger(slog.New(slog.NewTextHandler(io.Discard, nil))),
	)

	expired, err := k.queryExpiredEscrows(context.Background())
	if err != nil {
		t.Fatalf("queryExpiredEscrows failed: %v", err)
	}
	if len(expired) != 1 || expired[0].EscrowID != 55 {
		t.Fatalf("expected only escrow 55 after reload, got %+v", expired)
	}

	nilKeeper := NewKeeper("https://soroban-testnet.stellar.org", "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT", nil, noopSigner{})
	if _, err := nilKeeper.queryExpiredEscrows(context.Background()); err == nil {
		t.Fatal("expected error when eventStore is nil")
	}
}

func TestKeeper_CycleNoExpiredEscrows(t *testing.T) {
	rpc := newMockRPCServer(t)
	signer := &mockSigner{}
	now := time.Unix(2_000_000_000, 0).Unix()
	events := []testEscrow{
		{eventID: "ev-future", escrowID: 601, unlockTime: now + 3600},
	}
	k, _, _, _ := newTestKeeper(t, rpc.URL, events, signer, 10)
	if err := k.Cycle(context.Background()); err != nil {
		t.Fatalf("Cycle error: %v", err)
	}
	if rpc.submissionCount() != 0 {
		t.Fatalf("expected no submissions, got %d", rpc.submissionCount())
	}
	if signer.signedCount() != 0 {
		t.Fatalf("expected signer not called, got %d calls", signer.signedCount())
	}
}

func TestKeeper_CycleLatestLedgerFailure(t *testing.T) {
	now := time.Unix(2_000_000_000, 0).Unix()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprint(w, `{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"rpc unavailable"}}`)
	}))
	defer server.Close()

	events := []testEscrow{
		{eventID: "ev-1", escrowID: 701, unlockTime: now - 60},
	}
	signer := &mockSigner{}
	k, eventStore, metrics, _ := newTestKeeper(t, server.URL, events, signer, 10)

	if err := k.Cycle(context.Background()); err != nil {
		t.Fatalf("Cycle error: %v", err)
	}
	if signer.signedCount() != 0 {
		t.Fatalf("expected no signing when ledger lookup fails")
	}
	if state, _ := eventStore.GetEventState("ev-1"); state != store.StateObserved {
		t.Fatalf("expected event to remain observed on failure, got %s", state)
	}
	if got := rpcErrorCount(metrics, "keeper_claim_refund_failure"); got != 1 {
		t.Fatalf("expected 1 failure metric, got %v", got)
	}
}
