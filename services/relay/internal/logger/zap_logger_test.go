package logger

import (
	"context"
	"errors"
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

	rl.WithContext(ctx)
	if rl.Correlation() != "ctx-corr-99" {
		t.Fatalf("expected correlation ID ctx-corr-99, got %q", rl.Correlation())
	}
	if rl.EscrowID() != 777 {
		t.Fatalf("expected escrow ID 777, got %d", rl.EscrowID())
	}

	// Wrong value types in context should not overwrite existing values.
	badCtx := context.WithValue(context.Background(), "correlation_id", 12345)
	badCtx = context.WithValue(badCtx, "escrow_id", "not-uint64")
	rl.WithContext(badCtx)
	if rl.Correlation() != "ctx-corr-99" || rl.EscrowID() != 777 {
		t.Fatalf("expected existing IDs to be preserved on invalid context types")
	}

	child := rl.With(String("component", "relay"))
	if child == rl {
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
