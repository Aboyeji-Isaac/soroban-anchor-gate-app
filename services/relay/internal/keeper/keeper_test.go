package keeper

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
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
