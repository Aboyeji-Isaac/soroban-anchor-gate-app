package rpc

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/soroban-anchor-gate/relay/internal/telemetry"
)

// EventFilter represents an RPC event filter.
type EventFilter struct {
	Type        string     `json:"type"`
	ContractIDs []string   `json:"contractIds,omitempty"`
	Topics      [][]string `json:"topics,omitempty"`
}

// EventItem represents a single event item from RPC getEvents response.
type EventItem struct {
	ID                       string     `json:"id"`
	Type                     string     `json:"type"`
	Ledger                   uint32     `json:"ledger"`
	LedgerClosedAt           string     `json:"ledgerClosedAt"`
	ContractID               string     `json:"contractId"`
	Topic                    []string   `json:"topic"`
	Value                    EventValue `json:"value"`
	InSuccessfulContractCall bool       `json:"inSuccessfulContractCall"`
}

// EventValue represents the value field of an event item.
type EventValue struct {
	XDR string      `json:"xdr"`
	Raw interface{} `json:"raw,omitempty"`
}

// GetEventsParams represents the parameters for getEvents RPC method.
type GetEventsParams struct {
	StartLedger uint32        `json:"startLedger"`
	Filters     []EventFilter `json:"filters"`
}

// RPCRequest is the JSON-RPC 2.0 request structure.
type RPCRequest struct {
	JSONRPC string      `json:"jsonrpc"`
	ID      int         `json:"id"`
	Method  string      `json:"method"`
	Params  interface{} `json:"params"`
}

// RPCResponse is the JSON-RPC 2.0 response structure.
type RPCResponse struct {
	JSONRPC string    `json:"jsonrpc"`
	ID      int       `json:"id"`
	Result  result    `json:"result"`
	Error   *RPCError `json:"error,omitempty"`
}

type result struct {
	Events       []EventItem `json:"events"`
	LatestLedger uint32      `json:"latestLedger"`
}

// RPCError represents a JSON-RPC error.
type RPCError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

// RPCQuorumClient multiplexes requests across primary and secondary RPC URLs.
// It detects ledger height lag (>5 ledgers behind) and triggers automatic failover.
type RPCQuorumClient struct {
	mu           sync.RWMutex
	primaryURL   string
	secondaryURL string
	currentURL   string

	rpcClient *http.Client
	logger    *slog.Logger
	metrics   *telemetry.Metrics
}

// NewRPCQuorumClient creates a new RPCQuorumClient.
func NewRPCQuorumClient(primaryURL, secondaryURL string, logger *slog.Logger) *RPCQuorumClient {
	if logger == nil {
		logger = slog.Default()
	}
	return &RPCQuorumClient{
		primaryURL:   primaryURL,
		secondaryURL: secondaryURL,
		currentURL:   primaryURL,
		rpcClient:    &http.Client{Timeout: 10 * time.Second},
		logger:       logger,
	}
}

// URL returns the currently active RPC URL.
func (q *RPCQuorumClient) URL() string {
	q.mu.RLock()
	defer q.mu.RUnlock()
	return q.currentURL
}

// SetMetrics attaches Prometheus metrics reporting. It is safe to call while
// requests are in flight.
func (q *RPCQuorumClient) SetMetrics(m *telemetry.Metrics) {
	q.mu.Lock()
	q.metrics = m
	q.mu.Unlock()
}

// GetLatestLedger returns the latest ledger sequence from the active RPC URL.
func (q *RPCQuorumClient) GetLatestLedger(ctx context.Context) (uint32, error) {
	return q.doGetLatestLedger(q.URL(), ctx)
}

// GetEvents queries events from the active RPC URL.
func (q *RPCQuorumClient) GetEvents(ctx context.Context, startLedger uint32, filters []EventFilter) ([]EventItem, uint32, error) {
	return q.doGetEvents(q.URL(), ctx, startLedger, filters)
}

// doRPC executes a JSON-RPC 2.0 POST call against url and validates HTTP and RPC errors.
func (q *RPCQuorumClient) doRPC(ctx context.Context, url, method string, params interface{}) (*RPCResponse, error) {
	reqBody := RPCRequest{
		JSONRPC: "2.0",
		ID:      1,
		Method:  method,
		Params:  params,
	}
	jsonBytes, err := json.Marshal(reqBody)
	if err != nil {
		return nil, fmt.Errorf("marshal error: %w", err)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, url, bytes.NewReader(jsonBytes))
	if err != nil {
		return nil, fmt.Errorf("create request error: %w", err)
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := q.rpcClient.Do(req)
	if err != nil {
		return nil, fmt.Errorf("RPC HTTP error: %w", err)
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, fmt.Errorf("read body error: %w", err)
	}
	if resp.StatusCode >= http.StatusBadRequest {
		return nil, fmt.Errorf("RPC HTTP status %d: %s", resp.StatusCode, strings.TrimSpace(string(body)))
	}

	var rpcResp RPCResponse
	if err := json.Unmarshal(body, &rpcResp); err != nil {
		return nil, fmt.Errorf("unmarshal error: %w", err)
	}
	if rpcResp.Error != nil {
		return nil, fmt.Errorf("RPC error: %d: %s", rpcResp.Error.Code, rpcResp.Error.Message)
	}
	return &rpcResp, nil
}

// doGetLatestLedger performs getLatestLedger RPC call.
func (q *RPCQuorumClient) doGetLatestLedger(url string, ctx context.Context) (uint32, error) {
	rpcResp, err := q.doRPC(ctx, url, "getLatestLedger", nil)
	if err != nil {
		return 0, err
	}
	return rpcResp.Result.LatestLedger, nil
}

// doGetEvents performs getEvents RPC call.
func (q *RPCQuorumClient) doGetEvents(url string, ctx context.Context, startLedger uint32, filters []EventFilter) ([]EventItem, uint32, error) {
	rpcResp, err := q.doRPC(ctx, url, "getEvents", GetEventsParams{
		StartLedger: startLedger,
		Filters:     filters,
	})
	if err != nil {
		return nil, 0, err
	}
	return rpcResp.Result.Events, rpcResp.Result.LatestLedger, nil
}

// Failover checks if failover is needed and performs it if necessary.
// Returns the new active URL.
func (q *RPCQuorumClient) Failover(ctx context.Context) string {
	primaryLedger, err := q.doGetLatestLedger(q.primaryURL, ctx)
	if err != nil {
		q.logger.Warn("Primary RPC failed, failing over to secondary", "error", err)
		return q.activate(q.secondaryURL, telemetry.RPCFailoverTargetSecondary, telemetry.RPCFailoverReasonPrimaryUnreachable)
	}

	secondaryLedger, err := q.doGetLatestLedger(q.secondaryURL, ctx)
	if err != nil {
		q.logger.Warn("Secondary RPC failed, keeping primary", "error", err)
		return q.activate(q.primaryURL, telemetry.RPCFailoverTargetPrimary, telemetry.RPCFailoverReasonSecondaryUnreachable)
	}

	diff := int(primaryLedger) - int(secondaryLedger)
	q.logger.Info("RPC quorum probe", "primary", primaryLedger, "secondary", secondaryLedger, "diff", diff)

	switch {
	case diff > 5:
		q.logger.Warn("Secondary RPC lagging behind primary", "lag", diff, "threshold", 5)
		return q.activate(q.secondaryURL, telemetry.RPCFailoverTargetSecondary, telemetry.RPCFailoverReasonSecondaryLagging)
	case diff > 0:
		q.logger.Info("Secondary caught up, failing over to primary", "lag", diff)
		return q.activate(q.primaryURL, telemetry.RPCFailoverTargetPrimary, telemetry.RPCFailoverReasonSecondaryBehind)
	default:
		q.logger.Info("Secondary is ahead, using secondary", "lag", diff)
		return q.activate(q.secondaryURL, telemetry.RPCFailoverTargetSecondary, telemetry.RPCFailoverReasonSecondaryAhead)
	}
}

// activate makes url the active RPC endpoint and returns it.
//
// rpc_failover_total is incremented only when the active endpoint actually
// changes. Failover runs on a polling schedule, so counting every call would
// turn the metric into a probe counter and make "failovers in the last hour"
// meaningless for alerting. The gauge-free counter therefore measures
// incidents, not checks.
func (q *RPCQuorumClient) activate(url, target, reason string) string {
	q.mu.Lock()
	changed := q.currentURL != url
	q.currentURL = url
	metrics := q.metrics
	q.mu.Unlock()

	if changed {
		// Nil-safe: an uninstrumented client records nothing.
		metrics.RecordRPCFailover(target, reason)
	}
	return url
}
