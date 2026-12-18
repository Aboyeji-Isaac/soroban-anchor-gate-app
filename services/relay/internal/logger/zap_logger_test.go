package logger

import (
	"context"
	"fmt"
	"sync"
	"testing"

	"go.uber.org/zap"
	"go.uber.org/zap/zapcore"
	"go.uber.org/zap/zaptest/observer"
)

func newObservedRedactLogger() (*RedactLogger, *observer.ObservedLogs) {
	core, logs := observer.New(zapcore.DebugLevel)
	rl := NewRedactLogger(zap.WrapCore(func(zapcore.Core) zapcore.Core {
		return core
	}))
	return rl, logs
}

func TestRedactLogger_WithContextClonesWithoutMutatingParent(t *testing.T) {
	t.Parallel()

	parent, logs := newObservedRedactLogger()
	parent.WithCorrelationID("parent-cid").WithEscrowID(10)

	ctx1 := context.WithValue(context.Background(), "correlation_id", "child-cid-1")
	ctx1 = context.WithValue(ctx1, "escrow_id", uint64(101))

	ctx2 := context.WithValue(context.Background(), "correlation_id", "child-cid-2")
	ctx2 = context.WithValue(ctx2, "escrow_id", uint64(202))

	child1 := parent.WithContext(ctx1)
	child2 := parent.WithContext(ctx2)

	if child1 == parent || child2 == parent || child1 == child2 {
		t.Fatal("expected WithContext to return distinct child RedactLogger instances")
	}
	if parent.Correlation() != "parent-cid" || parent.EscrowID() != 10 {
		t.Fatalf("parent logger was mutated: cid=%q escrow=%d", parent.Correlation(), parent.EscrowID())
	}
	if child1.Correlation() != "child-cid-1" || child1.EscrowID() != 101 {
		t.Fatalf("child1 unexpected state: cid=%q escrow=%d", child1.Correlation(), child1.EscrowID())
	}
	if child2.Correlation() != "child-cid-2" || child2.EscrowID() != 202 {
		t.Fatalf("child2 unexpected state: cid=%q escrow=%d", child2.Correlation(), child2.EscrowID())
	}

	// Nil context must not panic and must clone parent state cleanly.
	nilChild := parent.WithContext(nil)
	if nilChild == parent {
		t.Fatal("expected WithContext(nil) to return a new child instance")
	}
	if nilChild.Correlation() != "parent-cid" || nilChild.EscrowID() != 10 {
		t.Fatalf("nilChild unexpected state: cid=%q escrow=%d", nilChild.Correlation(), nilChild.EscrowID())
	}

	child1.Info("child1 log")
	entries := logs.All()
	if len(entries) != 1 {
		t.Fatalf("expected 1 log entry, got %d", len(entries))
	}
	ctxMap := entries[0].ContextMap()
	if ctxMap["correlation_id"] != "child-cid-1" {
		t.Fatalf("expected correlation_id=child-cid-1, got %v", ctxMap["correlation_id"])
	}
	if ctxMap["escrow_id"] != uint64(101) {
		t.Fatalf("expected escrow_id=101, got %v", ctxMap["escrow_id"])
	}
}

func TestRedactLogger_RedactsSensitiveFields(t *testing.T) {
	t.Parallel()

	rl, logs := newObservedRedactLogger()

	child := rl.With(
		zap.String("token", "eyJhbGciOiJIUzI1NiJ9.secret"),
		zap.String("client_secret", "super-secret-value"),
		zap.String("escrow_id", "esc-42"),
	)

	child.Info("processing payout",
		zap.String("iban", "DE89370400440532013000"),
		zap.String("bank_account_number", "0123456789"),
		zap.String("Authorization", "Bearer top-secret-jwt"),
		String("accessToken", "tok-12345"),
		Scalar("recipient_iban", "FR7630006000011234567890189"),
		Sprintf("api_token", "bearer-%s", "abc"),
		zap.String("public_status", "disbursed"),
	)

	entries := logs.All()
	if len(entries) != 1 {
		t.Fatalf("expected 1 log entry, got %d", len(entries))
	}

	fields := entries[0].ContextMap()
	sensitiveKeys := []string{
		"token",
		"client_secret",
		"iban",
		"bank_account_number",
		"Authorization",
		"accessToken",
		"recipient_iban",
		"api_token",
	}
	for _, k := range sensitiveKeys {
		if got := fields[k]; got != RedactedValue {
			t.Errorf("expected key %q to be %q, got %v", k, RedactedValue, got)
		}
	}

	if fields["escrow_id"] != "esc-42" {
		t.Errorf("expected non-sensitive key escrow_id to remain unredacted, got %v", fields["escrow_id"])
	}
	if fields["public_status"] != "disbursed" {
		t.Errorf("expected non-sensitive key public_status to remain unredacted, got %v", fields["public_status"])
	}
}

func TestSafeFields_RedactsWithoutMutatingInput(t *testing.T) {
	t.Parallel()

	in := []zap.Field{
		zap.String("secret", "s-123"),
		zap.String("account_number", "9876543210"),
		zap.String("currency", "EUR"),
	}
	out := SafeFields(in...)

	if len(out) != 3 {
		t.Fatalf("expected 3 fields, got %d", len(out))
	}
	if out[0].String != RedactedValue || out[1].String != RedactedValue {
		t.Fatalf("expected redacted fields, got %+v", out)
	}
	if out[2].String != "EUR" {
		t.Fatalf("expected currency=EUR, got %q", out[2].String)
	}
	if in[0].String != "s-123" {
		t.Fatalf("expected input slice not to be mutated, got %q", in[0].String)
	}
}

func TestRedactLogger_ConcurrentWithContextAndLogging(t *testing.T) {
	t.Parallel()

	parent, logs := newObservedRedactLogger()
	parent.WithCorrelationID("root").WithEscrowID(1)

	const workers = 16
	const iterations = 25

	var wg sync.WaitGroup
	for i := 0; i < workers; i++ {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			for j := 0; j < iterations; j++ {
				cid := fmt.Sprintf("cid-%d-%d", id, j)
				eid := uint64(id*100 + j)
				ctx := context.WithValue(context.Background(), "correlation_id", cid)
				ctx = context.WithValue(ctx, "escrow_id", eid)

				child := parent.WithContext(ctx)
				if child.Correlation() != cid {
					t.Errorf("child correlation mismatch: got %q want %q", child.Correlation(), cid)
				}
				if child.EscrowID() != eid {
					t.Errorf("child escrow mismatch: got %d want %d", child.EscrowID(), eid)
				}

				child.Warn("concurrent check",
					zap.String("token", "secret-"+cid),
					zap.String("authorization", "Bearer "+cid),
					zap.Int("worker", id),
				)
			}
		}(i)
	}
	wg.Wait()

	if parent.Correlation() != "root" || parent.EscrowID() != 1 {
		t.Fatalf("parent state mutated after concurrent children: cid=%q escrow=%d", parent.Correlation(), parent.EscrowID())
	}

	entries := logs.All()
	if len(entries) != workers*iterations {
		t.Fatalf("expected %d log entries, got %d", workers*iterations, len(entries))
	}
	for _, entry := range entries {
		m := entry.ContextMap()
		if m["token"] != RedactedValue || m["authorization"] != RedactedValue {
			t.Fatalf("unredacted sensitive value in concurrent log: %+v", m)
		}
	}
}
