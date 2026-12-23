package store

import (
	"context"
	"errors"
	"fmt"
	"testing"
)

func TestMemoryOutboxStore_AtomicLedgerInsertion(t *testing.T) {
	st := NewMemoryOutboxStore()
	ctx := context.Background()

	events := []OutboxEvent{
		{
			EventID:   "ev-1",
			EventType: "disbursed",
			Payload:   `{"escrow_id":1,"amount":"5000"}`,
		},
		{
			EventID:   "ev-2",
			EventType: "disbursed",
			Payload:   `{"escrow_id":2,"amount":"7500"}`,
		},
	}

	// 1. First atomic insertion
	err := st.InsertLedgerEventsAtomic(ctx, 100, events)
	if err != nil {
		t.Fatalf("InsertLedgerEventsAtomic failed: %v", err)
	}

	processed, err := st.IsLedgerProcessed(ctx, 100)
	if err != nil || !processed {
		t.Fatalf("expected ledger 100 to be processed, got %v, err=%v", processed, err)
	}

	if st.Cursor() != 100 {
		t.Fatalf("expected cursor 100, got %d", st.Cursor())
	}

	// 2. Duplicate insertion of same ledger must be rejected atomically
	err = st.InsertLedgerEventsAtomic(ctx, 100, events)
	if err == nil || !errors.Is(err, ErrLedgerAlreadyProcessed) {
		t.Fatalf("expected ErrLedgerAlreadyProcessed, got: %v", err)
	}

	// 3. Batch retrieval
	batch, err := st.FetchPendingBatch(ctx, 10)
	if err != nil {
		t.Fatalf("FetchPendingBatch failed: %v", err)
	}
	if len(batch) != 2 {
		t.Fatalf("expected 2 pending events, got %d", len(batch))
	}
}

func TestMemoryOutboxStore_StatusTransitions(t *testing.T) {
	st := NewMemoryOutboxStore()
	ctx := context.Background()

	ev := OutboxEvent{
		EventID:   "ev-test",
		EventType: "payout",
		Payload:   `{"id":42}`,
	}
	_ = st.InsertLedgerEventsAtomic(ctx, 50, []OutboxEvent{ev})

	// 1. Mark processing
	err := st.MarkEventProcessing(ctx, "ev-test")
	if err != nil {
		t.Fatalf("MarkEventProcessing failed: %v", err)
	}
	item, _ := st.GetEvent(ctx, "ev-test")
	if item.Status != OutboxStatusProcessing {
		t.Fatalf("expected status %s, got %s", OutboxStatusProcessing, item.Status)
	}

	// 2. Mark completed
	err = st.MarkEventCompleted(ctx, "ev-test")
	if err != nil {
		t.Fatalf("MarkEventCompleted failed: %v", err)
	}
	item, _ = st.GetEvent(ctx, "ev-test")
	if item.Status != OutboxStatusCompleted {
		t.Fatalf("expected status %s, got %s", OutboxStatusCompleted, item.Status)
	}
	if item.ProcessedAt == nil {
		t.Fatal("expected non-nil ProcessedAt")
	}

	// 3. Completed events should not be returned in pending batch
	batch, _ := st.FetchPendingBatch(ctx, 10)
	if len(batch) != 0 {
		t.Fatalf("expected 0 pending events after completion, got %d", len(batch))
	}
}

func TestMemoryOutboxStore_AdvisoryLock(t *testing.T) {
	st := NewMemoryOutboxStore()
	ctx := context.Background()

	lockID := int64(123456)

	// First acquire must succeed
	acquired, err := st.AcquireAdvisoryLock(ctx, lockID)
	if err != nil || !acquired {
		t.Fatalf("expected lock acquired, got %v, err=%v", acquired, err)
	}

	// Second acquire on same lock must fail (already locked)
	secondAcquire, err := st.AcquireAdvisoryLock(ctx, lockID)
	if err != nil || secondAcquire {
		t.Fatalf("expected second lock acquisition to fail, got %v", secondAcquire)
	}

	// Release lock
	err = st.ReleaseAdvisoryLock(ctx, lockID)
	if err != nil {
		t.Fatalf("ReleaseAdvisoryLock failed: %v", err)
	}

	// Third acquire after release must succeed
	thirdAcquire, err := st.AcquireAdvisoryLock(ctx, lockID)
	if err != nil || !thirdAcquire {
		t.Fatalf("expected third lock acquisition to succeed, got %v", thirdAcquire)
	}
}

func TestMemoryOutboxStore_CountPending(t *testing.T) {
	st := NewMemoryOutboxStore()
	ctx := context.Background()

	count, err := st.CountPending(ctx)
	if err != nil {
		t.Fatalf("CountPending on an empty store: %v", err)
	}
	if count != 0 {
		t.Fatalf("expected 0 pending on an empty store, got %d", count)
	}

	events := []OutboxEvent{
		{EventID: "evt-1", EventType: "disbursed", Payload: "{}"},
		{EventID: "evt-2", EventType: "disbursed", Payload: "{}"},
		{EventID: "evt-3", EventType: "disbursed", Payload: "{}"},
	}
	if err := st.InsertLedgerEventsAtomic(ctx, 500, events); err != nil {
		t.Fatalf("InsertLedgerEventsAtomic: %v", err)
	}

	count, err = st.CountPending(ctx)
	if err != nil {
		t.Fatalf("CountPending: %v", err)
	}
	if count != 3 {
		t.Fatalf("expected 3 pending events, got %d", count)
	}

	// A completed event leaves the backlog.
	if err := st.MarkEventCompleted(ctx, "evt-1"); err != nil {
		t.Fatalf("MarkEventCompleted: %v", err)
	}
	count, _ = st.CountPending(ctx)
	if count != 2 {
		t.Fatalf("expected 2 pending after one completion, got %d", count)
	}

	// A retryable failure stays in the backlog: the worker will pick it up again.
	if err := st.MarkEventFailed(ctx, "evt-2", "downstream timeout"); err != nil {
		t.Fatalf("MarkEventFailed: %v", err)
	}
	count, _ = st.CountPending(ctx)
	if count != 2 {
		t.Fatalf("expected a retryable failure to stay pending, got %d", count)
	}
}

func TestMemoryOutboxStore_CountPendingExcludesRetryExhausted(t *testing.T) {
	st := NewMemoryOutboxStore()
	ctx := context.Background()

	if err := st.InsertLedgerEventsAtomic(ctx, 501, []OutboxEvent{
		{EventID: "evt-doomed", EventType: "disbursed", Payload: "{}", MaxRetries: 2},
	}); err != nil {
		t.Fatalf("InsertLedgerEventsAtomic: %v", err)
	}

	// Burn through every retry. Once no attempt remains, the event can never
	// drain, so counting it as backlog would wedge the gauge above zero forever
	// and keep a queue-depth alert firing on work nobody will ever do.
	for i := 0; i < 2; i++ {
		if err := st.MarkEventFailed(ctx, "evt-doomed", "permanent failure"); err != nil {
			t.Fatalf("MarkEventFailed: %v", err)
		}
	}

	count, err := st.CountPending(ctx)
	if err != nil {
		t.Fatalf("CountPending: %v", err)
	}
	if count != 0 {
		t.Fatalf("expected retry-exhausted events to be excluded, got %d", count)
	}

	// CountPending must agree with what the worker would actually fetch.
	batch, err := st.FetchPendingBatch(ctx, 10)
	if err != nil {
		t.Fatalf("FetchPendingBatch: %v", err)
	}
	if len(batch) != count {
		t.Fatalf("CountPending (%d) disagrees with FetchPendingBatch (%d)", count, len(batch))
	}
}

func TestMemoryOutboxStore_CountPendingIsNotCappedByBatchSize(t *testing.T) {
	st := NewMemoryOutboxStore()
	ctx := context.Background()

	events := make([]OutboxEvent, 0, 25)
	for i := 0; i < 25; i++ {
		events = append(events, OutboxEvent{
			EventID:   fmt.Sprintf("evt-bulk-%d", i),
			EventType: "disbursed",
			Payload:   "{}",
		})
	}
	if err := st.InsertLedgerEventsAtomic(ctx, 502, events); err != nil {
		t.Fatalf("InsertLedgerEventsAtomic: %v", err)
	}

	// The whole point of a dedicated count: FetchPendingBatch saturates at the
	// batch size, so a gauge derived from it would silently flatline at 10 and
	// hide a growing backlog.
	batch, err := st.FetchPendingBatch(ctx, 10)
	if err != nil {
		t.Fatalf("FetchPendingBatch: %v", err)
	}
	if len(batch) != 10 {
		t.Fatalf("expected the batch to saturate at 10, got %d", len(batch))
	}

	count, err := st.CountPending(ctx)
	if err != nil {
		t.Fatalf("CountPending: %v", err)
	}
	if count != 25 {
		t.Fatalf("expected the full backlog of 25, got %d", count)
	}
}
