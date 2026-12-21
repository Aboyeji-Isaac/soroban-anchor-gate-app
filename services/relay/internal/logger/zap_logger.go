package logger

import (
	"context"
	"fmt"
	"math/big"
	"strings"
	"sync"
	"time"

	"go.uber.org/zap"
	"go.uber.org/zap/zapcore"
)

// RedactedValue is the replacement string emitted for redacted sensitive fields.
const RedactedValue = "[REDACTED]"

var sensitiveKeyTokens = []string{
	"token",
	"secret",
	"iban",
	"account_number",
	"accountnumber",
	"authorization",
}

// IsSensitiveKey reports whether key matches any sensitive field pattern requiring redaction.
func IsSensitiveKey(key string) bool {
	normalized := strings.ToLower(strings.TrimSpace(key))
	if normalized == "" {
		return false
	}
	for _, pat := range sensitiveKeyTokens {
		if strings.Contains(normalized, pat) {
			return true
		}
	}
	return false
}

// RedactField masks f with RedactedValue when its key matches a sensitive pattern.
func RedactField(f zap.Field) zap.Field {
	if IsSensitiveKey(f.Key) {
		return zap.String(f.Key, RedactedValue)
	}
	return f
}

// RedactFields returns a redacted copy of fields without mutating the input slice.
func RedactFields(fields ...zap.Field) []zap.Field {
	if len(fields) == 0 {
		return nil
	}
	out := make([]zap.Field, len(fields))
	for i, f := range fields {
		out[i] = RedactField(f)
	}
	return out
}

// RedactLogger is a zap.Logger wrapper that provides correlation ID support
// and sensitive field redaction for the SorobanAnchor Gate relay daemon.
type RedactLogger struct {
	*zap.Logger
	correlationID string
	escrowID      uint64
	loggerMu      sync.Mutex
}

// NewRedactLogger creates a new RedactLogger configured for the relay daemon.
func NewRedactLogger(opts ...zap.Option) *RedactLogger {
	logger, _ := zap.NewDevelopment(opts...)
	return &RedactLogger{
		Logger:        logger,
		correlationID: "",
		escrowID:      0,
	}
}

// WithCorrelationID sets the correlation ID for subsequent log entries.
func (rl *RedactLogger) WithCorrelationID(correlationID string) *RedactLogger {
	rl.loggerMu.Lock()
	rl.correlationID = correlationID
	rl.loggerMu.Unlock()
	return rl
}

// WithEscrowID sets the escrow ID for subsequent log entries.
func (rl *RedactLogger) WithEscrowID(escrowID uint64) *RedactLogger {
	rl.loggerMu.Lock()
	rl.escrowID = escrowID
	rl.loggerMu.Unlock()
	return rl
}

// WithContext returns a new child RedactLogger enriched with context values
// without mutating the parent logger's state.
func (rl *RedactLogger) WithContext(ctx context.Context) *RedactLogger {
	rl.loggerMu.Lock()
	baseLogger := rl.Logger
	cid := rl.correlationID
	eid := rl.escrowID
	rl.loggerMu.Unlock()

	var contextFields []zap.Field
	if ctx != nil {
		if ctxCID, ok := ctx.Value("correlation_id").(string); ok && ctxCID != "" {
			cid = ctxCID
			contextFields = append(contextFields, zap.String("correlation_id", cid))
		}
		if ctxEID, ok := ctx.Value("escrow_id").(uint64); ok {
			eid = ctxEID
			contextFields = append(contextFields, zap.Uint64("escrow_id", eid))
		}
	}

	childZap := baseLogger
	if len(contextFields) > 0 {
		childZap = baseLogger.With(contextFields...)
	}

	return &RedactLogger{
		Logger:        childZap,
		correlationID: cid,
		escrowID:      eid,
	}
}

// With creates a child logger with redacted fields.
func (rl *RedactLogger) With(fields ...zap.Field) *RedactLogger {
	rl.loggerMu.Lock()
	baseLogger := rl.Logger
	cid := rl.correlationID
	eid := rl.escrowID
	rl.loggerMu.Unlock()

	return &RedactLogger{
		Logger:        baseLogger.With(RedactFields(fields...)...),
		correlationID: cid,
		escrowID:      eid,
	}
}

// Debug logs a message at DebugLevel with automatic sensitive field redaction.
func (rl *RedactLogger) Debug(msg string, fields ...zap.Field) {
	rl.Logger.Debug(msg, RedactFields(fields...)...)
}

// Info logs a message at InfoLevel with automatic sensitive field redaction.
func (rl *RedactLogger) Info(msg string, fields ...zap.Field) {
	rl.Logger.Info(msg, RedactFields(fields...)...)
}

// Warn logs a message at WarnLevel with automatic sensitive field redaction.
func (rl *RedactLogger) Warn(msg string, fields ...zap.Field) {
	rl.Logger.Warn(msg, RedactFields(fields...)...)
}

// Error logs a message at ErrorLevel with automatic sensitive field redaction.
func (rl *RedactLogger) Error(msg string, fields ...zap.Field) {
	rl.Logger.Error(msg, RedactFields(fields...)...)
}

// DPanic logs a message at DPanicLevel with automatic sensitive field redaction.
func (rl *RedactLogger) DPanic(msg string, fields ...zap.Field) {
	rl.Logger.DPanic(msg, RedactFields(fields...)...)
}

// Panic logs a message at PanicLevel with automatic sensitive field redaction.
func (rl *RedactLogger) Panic(msg string, fields ...zap.Field) {
	rl.Logger.Panic(msg, RedactFields(fields...)...)
}

// Fatal logs a message at FatalLevel with automatic sensitive field redaction.
func (rl *RedactLogger) Fatal(msg string, fields ...zap.Field) {
	rl.Logger.Fatal(msg, RedactFields(fields...)...)
}

// Correlation returns the current correlation ID.
func (rl *RedactLogger) Correlation() string {
	rl.loggerMu.Lock()
	defer rl.loggerMu.Unlock()
	return rl.correlationID
}

// EscrowID returns the current escrow ID.
func (rl *RedactLogger) EscrowID() uint64 {
	rl.loggerMu.Lock()
	defer rl.loggerMu.Unlock()
	return rl.escrowID
}

// Scalar creates a zap.Field from a scalar interface value, redacting sensitive keys.
func Scalar(key string, val interface{}) zap.Field {
	if IsSensitiveKey(key) {
		return zap.String(key, RedactedValue)
	}
	return zap.Field{
		Key:       key,
		Type:      zapcore.ReflectType,
		Interface: val,
	}
}

// String creates a zap.Field from a string value, redacting sensitive keys.
func String(key, val string) zap.Field {
	if IsSensitiveKey(key) {
		return zap.String(key, RedactedValue)
	}
	return zap.String(key, val)
}

// Int64 creates a zap.Field from an int64 value, redacting sensitive keys.
func Int64(key string, val int64) zap.Field {
	if IsSensitiveKey(key) {
		return zap.String(key, RedactedValue)
	}
	return zap.Int64(key, val)
}

// Uint64 creates a zap.Field from a uint64 value, redacting sensitive keys.
func Uint64(key string, val uint64) zap.Field {
	if IsSensitiveKey(key) {
		return zap.String(key, RedactedValue)
	}
	return zap.Uint64(key, val)
}

// Bool creates a zap.Field from a bool value, redacting sensitive keys.
func Bool(key string, val bool) zap.Field {
	if IsSensitiveKey(key) {
		return zap.String(key, RedactedValue)
	}
	return zap.Bool(key, val)
}

// Error creates a zap.Field from an error value.
func Error(key string, err error) zap.Field {
	if err == nil {
		return zap.Field{}
	}
	if IsSensitiveKey(key) {
		return zap.String(key, RedactedValue)
	}
	return zap.Error(err)
}

// Sprintf creates a zap.Field from a formatted string, redacting sensitive keys.
func Sprintf(key, format string, args ...interface{}) zap.Field {
	if IsSensitiveKey(key) {
		return zap.String(key, RedactedValue)
	}
	return zap.ByteString(key, []byte(fmt.Sprintf(format, args...)))
}

// Helper functions for common logging patterns in the relay daemon

// LogEventStart logs the start of an event processing pipeline.
func LogEventStart(logger *RedactLogger, eventID, operation string, ctx context.Context) *RedactLogger {
	return logger.WithContext(ctx).With(
		zap.String("event_id", eventID),
		zap.String("operation", operation),
		zap.Uint64("timestamp", uint64(time.Now().Unix())),
	)
}

// LogEventComplete logs the completion of an event processing pipeline.
func LogEventComplete(logger *RedactLogger, eventID string, duration time.Duration, ctx context.Context) *RedactLogger {
	return logger.WithContext(ctx).With(
		zap.String("event_id", eventID),
		zap.Duration("duration", duration),
		zap.Uint64("timestamp", uint64(time.Now().Unix())),
	)
}

// LogRPCCall logs an RPC call with timing and result information.
func LogRPCCall(logger *RedactLogger, rpcMethod string, startTime time.Duration, success bool, ctx context.Context) *RedactLogger {
	status := "success"
	if !success {
		status = "failure"
	}

	return logger.WithContext(ctx).With(
		zap.String("rpc_method", rpcMethod),
		zap.Duration("rpc_duration", startTime),
		zap.String("rpc_status", status),
		zap.Uint64("timestamp", uint64(time.Now().Unix())),
	)
}

// LogKeeperAction logs a keeper action with escrow and correlation context.
func LogKeeperAction(logger *RedactLogger, action, eventID string, escrowID uint64, ctx context.Context) *RedactLogger {
	return logger.WithContext(ctx).With(
		zap.String("action", action),
		zap.String("event_id", eventID),
		zap.Uint64("escrow_id", escrowID),
		zap.Uint64("timestamp", uint64(time.Now().Unix())),
	)
}

// LogContractEvent logs a contract event with full context.
func LogContractEvent(logger *RedactLogger, eventType string, escrowID uint64, profileHash string, amount *big.Int, ctx context.Context) *RedactLogger {
	amountStr := "0"
	if amount != nil {
		amountStr = amount.String()
	}

	return logger.WithContext(ctx).With(
		zap.String("event_type", eventType),
		zap.Uint64("escrow_id", escrowID),
		zap.String("profile_hash", profileHash),
		zap.String("payout_amount", amountStr),
		zap.Uint64("timestamp", uint64(time.Now().Unix())),
	)
}

// SafeFields returns zap.Fields with sensitive keys redacted.
func SafeFields(fields ...zap.Field) []zap.Field {
	return RedactFields(fields...)
}

// Global logger instance.
var Global *RedactLogger

// InitGlobal initializes the global logger.
func InitGlobal(opts ...zap.Option) {
	Global = NewRedactLogger(opts...)
}

// ShutdownGlobal shuts down the global logger.
func ShutdownGlobal() error {
	if Global == nil {
		return nil
	}
	return Global.Sync()
}
