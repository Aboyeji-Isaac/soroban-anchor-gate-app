package listener

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"math/big"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"testing"
	"time"

	"github.com/soroban-anchor-gate/relay/internal/store"
)

const (
	testContractID = "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT"
	testProfileHex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

	// XDR generated from authoritative Stellar SDK and contract event specification:
	// Topic 0: Symbol("disbursed")
	topicDisbursedXDR = "AAAADwAAAAlkaXNidXJzZWQAAAA="
	// Topic 0: Symbol("created")
	topicCreatedXDR = "AAAADwAAAAdjcmVhdGVkAA=="
	// Topic 1: u64(42)
	topicEscrow42XDR = "AAAABQAAAAAAAAAq"
	// Value tuple: (profile_hash: 32 bytes, payout_amount: 9,800,000 stroops)
	valueNormalXDR = "AAAAEAAAAAEAAAACAAAADQAAACABI0VniavN7wEjRWeJq83vASNFZ4mrze8BI0VniavN7wAAAAoAAAAAAAAAAAAAAAAAlYlA"
	// Value tuple: (profile_hash: 32 bytes, payout_amount: 2^127 - 1 max i128)
	valueMaxI128XDR = "AAAAEAAAAAEAAAACAAAADQAAACABI0VniavN7wEjRWeJq83vASNFZ4mrze8BI0VniavN7wAAAAp/////////////////////"
	// Value tuple: (profile_hash: 32 bytes, payout_amount: 0)
	valueZeroXDR = "AAAAEAAAAAEAAAACAAAADQAAACABI0VniavN7wEjRWeJq83vASNFZ4mrze8BI0VniavN7wAAAAoAAAAAAAAAAAAAAAAAAAAA"
	// Value tuple: (profile_hash: 32 bytes, payout_amount: -500)
	valueNegativeXDR = "AAAAEAAAAAEAAAACAAAADQAAACABI0VniavN7wEjRWeJq83vASNFZ4mrze8BI0VniavN7wAAAAr///////////////////4M"
	// Value tuple: (profile_hash: 16 bytes invalid, payout_amount: 9,800,000)
	valueShortHashXDR = "AAAAEAAAAAEAAAACAAAADQAAABABI0VniavN7wEjRWeJq83vAAAACgAAAAAAAAAAAAAAAACViUA="
)

func TestDecodeDisbursedEvent_ValidRealXDR(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		Ledger:                   5000000,
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueNormalXDR,
		},
	}

	payload, err := DecodeDisbursedEvent(item, testContractID)
	if err != nil {
		t.Fatalf("unexpected error decoding valid real XDR event: %v", err)
	}

	if payload.EscrowID != 42 {
		t.Fatalf("expected escrow ID 42, got %d", payload.EscrowID)
	}

	expectedAmount := big.NewInt(9800000)
	if payload.PayoutAmount.Cmp(expectedAmount) != 0 {
		t.Fatalf("expected amount %s, got %s", expectedAmount.String(), payload.PayoutAmount.String())
	}

	if payload.ProfileHashHex != testProfileHex {
		t.Fatalf("expected profile hash %s, got %s", testProfileHex, payload.ProfileHashHex)
	}
}

func TestDecodeDisbursedEvent_LargeI128Payout(t *testing.T) {
	item := EventItem{
		ID:                       "0000000002-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		Ledger:                   5000001,
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueMaxI128XDR,
		},
	}

	payload, err := DecodeDisbursedEvent(item, testContractID)
	if err != nil {
		t.Fatalf("unexpected error decoding large i128 event: %v", err)
	}

	// 2^127 - 1 = 170141183460469231731687303715884105727
	expectedMax, _ := new(big.Int).SetString("170141183460469231731687303715884105727", 10)
	if payload.PayoutAmount.Cmp(expectedMax) != 0 {
		t.Fatalf("expected max i128 %s, got %s", expectedMax.String(), payload.PayoutAmount.String())
	}
}

func TestDecodeDisbursedEvent_WrongContractID(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               "CWRONGCONTRACTIDAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueNormalXDR,
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for contract ID mismatch")
	}
}

func TestDecodeDisbursedEvent_WrongSymbol(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicCreatedXDR, topicEscrow42XDR},
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueNormalXDR,
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for topic symbol mismatch")
	}
}

func TestDecodeDisbursedEvent_MissingEscrowID(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR}, // missing second topic
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueNormalXDR,
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for missing escrow ID in topic")
	}
}

func TestDecodeDisbursedEvent_MalformedTopic(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{"!!!invalid_base64!!!", topicEscrow42XDR},
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueNormalXDR,
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for malformed topic")
	}
}

func TestDecodeDisbursedEvent_MalformedValue(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: "AAAAAQ==", // truncated value
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for malformed value XDR")
	}
}

func TestDecodeDisbursedEvent_InvalidProfileHashLength(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueShortHashXDR, // 16 bytes instead of 32 bytes
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for invalid profile hash length")
	}
}

func TestDecodeDisbursedEvent_ZeroPayout(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueZeroXDR,
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for zero payout amount")
	}
}

func TestDecodeDisbursedEvent_NegativePayout(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		InSuccessfulContractCall: true,
		Value: EventValue{
			XDR: valueNegativeXDR,
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for negative payout amount")
	}
}

func TestDecodeDisbursedEvent_FailedContractCall(t *testing.T) {
	item := EventItem{
		ID:                       "0000000001-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		InSuccessfulContractCall: false, // failed contract call
		Value: EventValue{
			XDR: valueNormalXDR,
		},
	}

	_, err := DecodeDisbursedEvent(item, testContractID)
	if err == nil {
		t.Fatalf("expected error for event from failed contract call")
	}
}

func TestParseMinLedgerFromRangeError(t *testing.T) {
	errStr := "RPC error code -32600: startLedger must be within the ledger range: 5431645 - 5552604"
	minLedger := parseMinLedgerFromRangeError(errStr)
	if minLedger != 5431645 {
		t.Fatalf("expected min ledger 5431645, got %d", minLedger)
	}

	// Should return 0 for non-matching error
	nonMatching := "RPC error code -32000: Internal server error"
	if parseMinLedgerFromRangeError(nonMatching) != 0 {
		t.Fatalf("expected 0 for non-matching error")
	}
}

func TestIsLedgerRangeError(t *testing.T) {
	err := fmt.Errorf("RPC error code -32600: startLedger must be within the ledger range: 5431645 - 5552604")
	if !isLedgerRangeError(err) {
		t.Fatalf("expected isLedgerRangeError to be true")
	}

	genericErr := fmt.Errorf("connection refused")
	if isLedgerRangeError(genericErr) {
		t.Fatalf("expected isLedgerRangeError to be false for generic error")
	}

	if isLedgerRangeError(nil) {
		t.Fatalf("expected isLedgerRangeError to be false for nil error")
	}
}

func testDiscardLogger() *slog.Logger {
	return slog.New(slog.NewTextHandler(io.Discard, nil))
}

func TestEventSubscriber_CheckpointSaveLoadHelpers(t *testing.T) {
	mem := store.NewMemoryStore(0)
	sub := NewEventSubscriber("http://unused", testContractID, mem, testDiscardLogger())

	if got := sub.LoadCheckpoint(); got != 0 {
		t.Fatalf("expected initial checkpoint 0, got %d", got)
	}
	if err := sub.SaveCheckpoint(1234); err != nil {
		t.Fatalf("SaveCheckpoint failed: %v", err)
	}
	if got := sub.LoadCheckpoint(); got != 1234 {
		t.Fatalf("expected loaded checkpoint 1234, got %d", got)
	}
	if got := mem.GetCursor(); got != 1234 {
		t.Fatalf("expected store cursor 1234, got %d", got)
	}

	// Regressing saves must not move the checkpoint backwards.
	if err := sub.SaveCheckpoint(1200); err != nil {
		t.Fatalf("SaveCheckpoint lower ledger should not fail: %v", err)
	}
	if got := sub.LoadCheckpoint(); got != 1234 {
		t.Fatalf("expected checkpoint to stay 1234 after regression, got %d", got)
	}

	// Nil stores are handled safely.
	nilSub := NewEventSubscriber("http://unused", testContractID, nil, testDiscardLogger())
	if got := nilSub.LoadCheckpoint(); got != 0 {
		t.Fatalf("expected 0 checkpoint with nil store, got %d", got)
	}
	if err := nilSub.SaveCheckpoint(50); err != nil {
		t.Fatalf("expected nil store save to be a no-op, got %v", err)
	}
	if err := nilSub.FlushCheckpoint(); err != nil {
		t.Fatalf("expected nil store flush to be a no-op, got %v", err)
	}

	// Interval setter rejects non-positive values.
	sub.SetCheckpointInterval(250 * time.Millisecond)
	if got := sub.CheckpointInterval(); got != 250*time.Millisecond {
		t.Fatalf("expected checkpoint interval 250ms, got %v", got)
	}
	sub.SetCheckpointInterval(0)
	if got := sub.CheckpointInterval(); got != 250*time.Millisecond {
		t.Fatalf("expected checkpoint interval to ignore non-positive value, got %v", got)
	}
}

func TestEventSubscriber_CheckpointIntervalThrottlesPersistence(t *testing.T) {
	mem := store.NewMemoryStore(1)
	sub := NewEventSubscriber("http://unused", testContractID, mem, testDiscardLogger())
	sub.SetCheckpointInterval(time.Hour)

	// Within the interval, progress is pending but not yet persisted.
	if err := sub.maybeSaveCheckpoint(50); err != nil {
		t.Fatalf("maybeSaveCheckpoint failed: %v", err)
	}
	if got := mem.GetCursor(); got != 1 {
		t.Fatalf("expected cursor to remain 1 before interval elapsed, got %d", got)
	}

	// Flush persists the pending checkpoint immediately.
	if err := sub.FlushCheckpoint(); err != nil {
		t.Fatalf("FlushCheckpoint failed: %v", err)
	}
	if got := mem.GetCursor(); got != 50 {
		t.Fatalf("expected flushed cursor 50, got %d", got)
	}

	// After a short interval elapses, another checkpoint persists automatically.
	sub.SetCheckpointInterval(10 * time.Millisecond)
	time.Sleep(15 * time.Millisecond)
	if err := sub.maybeSaveCheckpoint(60); err != nil {
		t.Fatalf("maybeSaveCheckpoint after interval failed: %v", err)
	}
	if got := mem.GetCursor(); got != 60 {
		t.Fatalf("expected persisted cursor 60 after interval, got %d", got)
	}
}

// newCheckpointRPCServer returns an RPC mock that records every requested
// getEvents startLedger and serves the given events with the given tip.
func newCheckpointRPCServer(t *testing.T, events []EventItem, tip uint32) (*httptest.Server, <-chan uint32) {
	t.Helper()
	startLedgers := make(chan uint32, 32)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, err := io.ReadAll(r.Body)
		if err != nil {
			http.Error(w, "bad body", http.StatusBadRequest)
			return
		}
		var req struct {
			ID     int    `json:"id"`
			Method string `json:"method"`
			Params struct {
				StartLedger uint32 `json:"startLedger"`
			} `json:"params"`
		}
		if err := json.Unmarshal(body, &req); err != nil {
			http.Error(w, "bad json", http.StatusBadRequest)
			return
		}

		w.Header().Set("Content-Type", "application/json")
		switch req.Method {
		case "getLatestLedger":
			_ = json.NewEncoder(w).Encode(LatestLedgerResponse{
				JSONRPC: "2.0",
				ID:      req.ID,
				Result:  LatestLedgerResult{Sequence: tip},
			})
		case "getEvents":
			select {
			case startLedgers <- req.Params.StartLedger:
			default:
			}
			_ = json.NewEncoder(w).Encode(RPCResponse{
				JSONRPC: "2.0",
				ID:      req.ID,
				Result: GetEventsResult{
					Events:       events,
					LatestLedger: tip,
				},
			})
		default:
			http.Error(w, "unknown method", http.StatusBadRequest)
		}
	}))
	return server, startLedgers
}

func TestEventSubscriber_RestartRecoveryResumesAfterLastProcessedLedger(t *testing.T) {
	storePath := filepath.Join(t.TempDir(), "relay_store.json")
	durable, err := store.NewDurableFileStore(storePath, 1000)
	if err != nil {
		t.Fatalf("create durable store: %v", err)
	}

	event := EventItem{
		ID:                       "0000001002-0000000001",
		ContractID:               testContractID,
		Topic:                    []string{topicDisbursedXDR, topicEscrow42XDR},
		Ledger:                   1002,
		InSuccessfulContractCall: true,
		Value:                    EventValue{XDR: valueNormalXDR},
	}

	server1, starts1 := newCheckpointRPCServer(t, []EventItem{event}, 1002)
	defer server1.Close()

	sub1 := NewEventSubscriber(server1.URL, testContractID, durable, testDiscardLogger())
	sub1.SetPollInterval(10 * time.Millisecond)
	sub1.SetCheckpointInterval(10 * time.Millisecond)

	events1 := make(chan EventPayload, 10)
	ctx1, cancel1 := context.WithCancel(context.Background())
	errCh1 := make(chan error, 1)
	go func() { errCh1 <- sub1.PollEvents(ctx1, events1) }()

	select {
	case ev := <-events1:
		if ev.EventID != event.ID {
			t.Fatalf("expected event %s, got %s", event.ID, ev.EventID)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for initial event")
	}

	// Wait for the periodic checkpoint interval to persist ledger 1002.
	deadline := time.Now().Add(2 * time.Second)
	for durable.GetCursor() != 1002 && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if got := durable.GetCursor(); got != 1002 {
		t.Fatalf("expected periodic checkpoint to persist ledger 1002, got %d", got)
	}

	select {
	case start := <-starts1:
		if start != 1000 {
			t.Fatalf("expected initial fresh-store fetch from seed ledger 1000, got %d", start)
		}
	case <-time.After(time.Second):
		t.Fatal("expected getEvents request on first subscriber")
	}

	cancel1()
	<-errCh1
	if err := durable.Close(); err != nil {
		t.Fatalf("close durable store: %v", err)
	}

	// Simulate a process restart by reopening the persisted store file.
	reopened, err := store.NewDurableFileStore(storePath, 1000)
	if err != nil {
		t.Fatalf("reopen durable store: %v", err)
	}
	defer reopened.Close()
	if got := reopened.GetCursor(); got != 1002 {
		t.Fatalf("expected reopened store cursor 1002, got %d", got)
	}

	server2, starts2 := newCheckpointRPCServer(t, nil, 1002)
	defer server2.Close()

	sub2 := NewEventSubscriber(server2.URL, testContractID, reopened, testDiscardLogger())
	sub2.SetPollInterval(10 * time.Millisecond)
	if got := sub2.LoadCheckpoint(); got != 1002 {
		t.Fatalf("expected restored checkpoint 1002, got %d", got)
	}

	events2 := make(chan EventPayload, 10)
	ctx2, cancel2 := context.WithCancel(context.Background())
	errCh2 := make(chan error, 1)
	go func() { errCh2 <- sub2.PollEvents(ctx2, events2) }()

	select {
	case start := <-starts2:
		if start != 1003 {
			t.Fatalf("expected restart to resume from lastProcessedLedger+1 (1003), got %d", start)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for restarted getEvents request")
	}

	select {
	case ev := <-events2:
		t.Fatalf("expected no re-emitted events after restart, got %s", ev.EventID)
	case <-time.After(50 * time.Millisecond):
	}

	cancel2()
	<-errCh2
}

func TestGetLatestLedger_MockServer(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{
			"jsonrpc": "2.0",
			"id": 1,
			"result": {
				"id": "abc",
				"protocolVersion": 22,
				"sequence": 5552604
			}
		}`))
	}))
	defer server.Close()

	sub := NewEventSubscriber(server.URL, testContractID, nil, nil)
	seq, err := sub.GetLatestLedger(context.Background())
	if err != nil {
		t.Fatalf("unexpected error calling GetLatestLedger: %v", err)
	}
	if seq != 5552604 {
		t.Fatalf("expected sequence 5552604, got %d", seq)
	}
}
