package logger

import (
	"context"
	"errors"
	"fmt"
	"math/big"
	"sync"
	"testing"
	"time"

	"go.uber.org/zap"
	"go.uber.org/zap/zapcore"
	"go.uber.org/zap/zaptest/observer"
)

func newObservedRedactLogger() (*RedactLogger, *observer.ObservedLogs) {
	core, logs := observer.New(zapcore.DebugLevel)
	rl := NewRedactLogger()
	rl.Logger = zap.New(core)
	return rl, logs
}

func TestRedactLogger_CorrelationAndEscrowID(t *testing.T) {
	rl := NewRedactLogger()
	if rl.Correlation() != "" {
		t.Fatalf("expected empty initial correlation ID, got %q", rl.Correlation())
	}
	if rl.EscrowID() != 0 {
		t.Fatalf("expected initial escrow ID 0, got %d", rl.EscrowID())
	}

	ret := rl.WithCorrelationID("corr-123").WithEscrowID(42)
	if ret != rl {
		t.Fatal("expected fluent methods to return same logger instance")
	}
	if rl.Correlation() != "corr-123" {
		t.Fatalf("expected correlation ID corr-123, got %q", rl.Correlation())
	}
	if rl.EscrowID() != 42 {
		t.Fatalf("expected escrow ID 42, got %d", rl.EscrowID())
	}
}

func TestRedactLogger_WithContextAndWith(t *testing.T) {
	rl, logs := newObservedRedactLogger()

	ctx := context.WithValue(context.Background(), "correlation_id", "ctx-corr-99")
	ctx = context.WithValue(ctx, "escrow_id", uint64(777))

	childCtx := rl.WithContext(ctx)
	if childCtx == rl {
		t.Fatal("expected WithContext to return a new child RedactLogger")
	}
	if rl.Correlation() != "" || rl.EscrowID() != 0 {
		t.Fatalf("expected parent IDs to remain unmutated, got cid=%q escrow=%d", rl.Correlation(), rl.EscrowID())
	}
	if childCtx.Correlation() != "ctx-corr-99" {
		t.Fatalf("expected correlation ID ctx-corr-99, got %q", childCtx.Correlation())
	}
	if childCtx.EscrowID() != 777 {
		t.Fatalf("expected escrow ID 777, got %d", childCtx.EscrowID())
	}

	// Wrong value types in context should not overwrite existing values.
	badCtx := context.WithValue(context.Background(), "correlation_id", 12345)
	badCtx = context.WithValue(badCtx, "escrow_id", "not-uint64")
	badChild := childCtx.WithContext(badCtx)
	if badChild == childCtx {
		t.Fatal("expected WithContext to return a new child RedactLogger even on invalid context types")
	}
	if badChild.Correlation() != "ctx-corr-99" || badChild.EscrowID() != 777 {
		t.Fatalf("expected existing IDs to be preserved on invalid context types")
	}

	child := childCtx.With(String("component", "relay"))
	if child == childCtx {
		t.Fatal("expected With to return a new child RedactLogger")
	}
	if child.Correlation() != "ctx-corr-99" || child.EscrowID() != 777 {
		t.Fatalf("expected child to inherit correlationID and escrowID")
	}
	child.Info("child log")

	entries := logs.All()
	if len(entries) != 1 {
		t.Fatalf("expected 1 log entry, got %d", len(entries))
	}
	if entries[0].ContextMap()["component"] != "relay" {
		t.Fatalf("expected component=relay field, got %v", entries[0].ContextMap())
	}
}

func TestRedactLogger_FieldHelpers(t *testing.T) {
	if f := String("k", "v"); f.Key != "k" || f.String != "v" {
		t.Fatalf("unexpected String field: %+v", f)
	}
	if f := Int64("i", -10); f.Key != "i" || f.Integer != -10 {
		t.Fatalf("unexpected Int64 field: %+v", f)
	}
	if f := Uint64("u", 99); f.Key != "u" || f.Integer != 99 {
		t.Fatalf("unexpected Uint64 field: %+v", f)
	}
	if f := Bool("b", true); f.Key != "b" || f.Integer != 1 {
		t.Fatalf("unexpected Bool field: %+v", f)
	}
	if f := Scalar("s", "hello"); f.Key != "s" || f.Interface != "hello" {
		t.Fatalf("unexpected Scalar field: %+v", f)
	}
	if f := Error("err", nil); f.Key != "" {
		t.Fatalf("expected empty field for nil error, got %+v", f)
	}
	if f := Error("err", errors.New("boom")); f.Type != zapcore.ErrorType {
		t.Fatalf("expected zapcore.ErrorType for non-nil error, got %+v", f)
	}
	if f := Sprintf("fmt", "id=%d", 7); f.Key != "fmt" || string(f.Interface.([]byte)) != "id=7" {
		t.Fatalf("unexpected Sprintf field: %+v", f)
	}

	safe := SafeFields(String("a", "1"), Int64("b", 2))
	if len(safe) != 2 {
		t.Fatalf("expected 2 safe fields, got %d", len(safe))
	}
}

func TestRedactLogger_LogEventStart(t *testing.T) {
	rl, logs := newObservedRedactLogger()
	ctx := context.WithValue(context.Background(), "correlation_id", "corr-start")

	child := LogEventStart(rl, "evt-101", "disburse", ctx)
	if child.Correlation() != "corr-start" {
		t.Fatalf("expected correlation ID corr-start, got %q", child.Correlation())
	}
	child.Info("processing started")

	entries := logs.All()
	if len(entries) != 1 {
		t.Fatalf("expected 1 log entry, got %d", len(entries))
	}
	ctxMap := entries[0].ContextMap()
	if ctxMap["event_id"] != "evt-101" {
		t.Fatalf("expected event_id=evt-101, got %v", ctxMap["event_id"])
	}
	if ctxMap["operation"] != "disburse" {
		t.Fatalf("expected operation=disburse, got %v", ctxMap["operation"])
	}
	if _, ok := ctxMap["timestamp"]; !ok {
		t.Fatal("expected timestamp field in LogEventStart")
	}
}

func TestRedactLogger_LogEventCompleteAndRPCCallAndKeeperAction(t *testing.T) {
	rl, logs := newObservedRedactLogger()
	ctx := context.Background()

	LogEventComplete(rl, "evt-202", 150*time.Millisecond, ctx).Info("done")
	LogRPCCall(rl, "getEvents", 25*time.Millisecond, true, ctx).Info("rpc ok")
	LogRPCCall(rl, "getLatestLedger", 30*time.Millisecond, false, ctx).Warn("rpc fail")
	LogKeeperAction(rl, "refund", "evt-303", 88, ctx).Info("keeper")

	entries := logs.All()
	if len(entries) != 4 {
		t.Fatalf("expected 4 log entries, got %d", len(entries))
	}
	if entries[0].ContextMap()["event_id"] != "evt-202" {
		t.Fatalf("unexpected LogEventComplete fields: %v", entries[0].ContextMap())
	}
	if entries[1].ContextMap()["rpc_status"] != "success" || entries[1].ContextMap()["rpc_method"] != "getEvents" {
		t.Fatalf("unexpected LogRPCCall success fields: %v", entries[1].ContextMap())
	}
	if entries[2].ContextMap()["rpc_status"] != "failure" {
		t.Fatalf("unexpected LogRPCCall failure fields: %v", entries[2].ContextMap())
	}
	if entries[3].ContextMap()["action"] != "refund" || entries[3].ContextMap()["escrow_id"] != uint64(88) {
		t.Fatalf("unexpected LogKeeperAction fields: %v", entries[3].ContextMap())
	}
}

func TestRedactLogger_LogContractEvent(t *testing.T) {
	rl, logs := newObservedRedactLogger()
	ctx := context.WithValue(context.Background(), "escrow_id", uint64(55))

	LogContractEvent(rl, "escrow_funded", 55, "abc123hash", big.NewInt(2500000), ctx).Info("contract event")
	LogContractEvent(rl, "escrow_refunded", 55, "abc123hash", nil, ctx).Info("nil amount")

	entries := logs.All()
	if len(entries) != 2 {
		t.Fatalf("expected 2 log entries, got %d", len(entries))
	}

	first := entries[0].ContextMap()
	if first["event_type"] != "escrow_funded" ||
		first["escrow_id"] != uint64(55) ||
		first["profile_hash"] != "abc123hash" ||
		first["payout_amount"] != "2500000" {
		t.Fatalf("unexpected LogContractEvent fields: %v", first)
	}

	second := entries[1].ContextMap()
	if second["payout_amount"] != "0" {
		t.Fatalf("expected payout_amount=0 for nil amount, got %v", second["payout_amount"])
	}
}

func TestRedactLogger_InitGlobalAndShutdownGlobal(t *testing.T) {
	prev := Global
	defer func() { Global = prev }()

	Global = nil
	if err := ShutdownGlobal(); err != nil {
		t.Fatalf("expected nil error when shutting down nil Global logger, got %v", err)
	}

	InitGlobal()
	if Global == nil {
		t.Fatal("expected Global logger to be non-nil after InitGlobal")
	}

	// Replace underlying core with nop core so Sync() succeeds deterministically
	// regardless of whether test stderr supports fsync.
	Global.Logger = zap.NewNop()
	if err := ShutdownGlobal(); err != nil {
		t.Fatalf("expected nil error from ShutdownGlobal, got %v", err)
	}
}

func TestRedactLogger_ConcurrentAccess(t *testing.T) {
	rl, _ := newObservedRedactLogger()
	var wg sync.WaitGroup
	for i := 0; i < 20; i++ {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			rl.WithCorrelationID("corr").WithEscrowID(uint64(id))
			_ = rl.Correlation()
			_ = rl.EscrowID()
			ctx := context.WithValue(context.Background(), "correlation_id", "ctx")
			rl.WithContext(ctx).With(Int64("worker", int64(id))).Info("concurrent")
		}(i)
	}
	wg.Wait()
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
