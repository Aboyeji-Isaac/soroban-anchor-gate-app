package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"strings"
	"testing"

	"github.com/soroban-anchor-gate/relay/internal/dlq"
)

func withDLQ(t *testing.T, payoutErr *error) *dlq.MemoryStore {
	t.Helper()
	store := dlq.NewMemoryStore()
	origOpen, origPayout := openDLQStore, newPayoutFunc
	openDLQStore = func() (dlq.Store, func() error, error) { return store, nil, nil }
	newPayoutFunc = func(string) (dlq.PayoutFunc, error) {
		return func(context.Context, dlq.Event) error { return *payoutErr }, nil
	}
	t.Cleanup(func() { openDLQStore, newPayoutFunc = origOpen, origPayout })
	return store
}

func TestDLQListAndRetry(t *testing.T) {
	var payoutErr error = &dlq.HTTPStatusError{Code: 503}
	store := withDLQ(t, &payoutErr)
	ctx := context.Background()
	_, _ = store.Push(ctx, dlq.Event{EventID: "ev-1", EventType: "disbursed", Payload: "{}", ErrorTrace: "HTTP 502"})
	_, _ = store.Push(ctx, dlq.Event{EventID: "ev-2", EventType: "disbursed", Payload: "{}", ErrorTrace: "timeout"})

	var out, errOut bytes.Buffer
	if code := realMain([]string{"dlq", "list"}, nil, &out, &errOut); code != 0 {
		t.Fatalf("list exit %d: %s", code, errOut.String())
	}
	if !strings.Contains(out.String(), "ev-1") || !strings.Contains(out.String(), "ev-2") {
		t.Fatalf("list output missing events:\n%s", out.String())
	}

	out.Reset()
	if code := realMain([]string{"dlq", "retry", "--id=1"}, nil, &out, &errOut); code != 1 {
		t.Fatalf("retry against failing anchor should exit 1, got %d", code)
	}
	if e, _ := store.Get(ctx, 1); e.AttemptCount != 2 {
		t.Fatalf("attempt count = %d, want 2", e.AttemptCount)
	}

	payoutErr = nil
	out.Reset()
	if code := realMain([]string{"dlq", "retry", "--id=1"}, nil, &out, &errOut); code != 0 {
		t.Fatalf("retry exit %d: %s", code, errOut.String())
	}
	if !strings.Contains(out.String(), "replayed successfully") {
		t.Fatalf("unexpected output: %s", out.String())
	}

	out.Reset()
	if code := realMain([]string{"dlq", "list", "--format=json", "--status=all"}, nil, &out, &errOut); code != 0 {
		t.Fatalf("json list exit %d", code)
	}
	var events []dlq.Event
	if err := json.Unmarshal(out.Bytes(), &events); err != nil || len(events) != 2 || events[0].Status != dlq.StatusReplayed {
		t.Fatalf("json list: %v %+v", err, events)
	}
}

func TestDLQUsageErrors(t *testing.T) {
	var payoutErr error
	withDLQ(t, &payoutErr)
	for _, args := range [][]string{
		{"dlq"},
		{"dlq", "bogus"},
		{"dlq", "retry"},
		{"dlq", "retry", "--id=0"},
		{"dlq", "retry", "--id=99"},
		{"dlq", "list", "--status=weird"},
		{"dlq", "list", "--format=xml"},
		{"dlq", "list", "--limit=0"},
	} {
		var out, errOut bytes.Buffer
		if code := realMain(args, nil, &out, &errOut); code == 0 {
			t.Errorf("%v: expected non-zero exit", args)
		}
	}
}

func TestDLQRequiresDatabaseURL(t *testing.T) {
	t.Setenv("DATABASE_URL", "")
	if _, _, err := openDLQStore(); err == nil {
		t.Fatal("expected error without DATABASE_URL")
	}
	if _, err := newPayoutFunc(""); err == nil || !errors.Is(err, err) {
		t.Fatal("expected error without anchor URL")
	}
}
