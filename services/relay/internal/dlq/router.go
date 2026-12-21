package dlq

import (
	"context"
	"fmt"
	"io"
	"log/slog"
)

// PayoutFunc performs one anchor payout for a dead-letterable event.
type PayoutFunc func(ctx context.Context, ev Event) error

// AlertFunc is invoked when the pending DLQ length exceeds the threshold.
type AlertFunc func(ctx context.Context, pending, threshold int)

// LogAlert returns an AlertFunc that logs an error-level alert, suitable for
// log-based paging.
func LogAlert(logger *slog.Logger) AlertFunc {
	return func(_ context.Context, pending, threshold int) {
		logger.Error("DLQ length exceeded alert threshold",
			"alert", "relay_dlq_threshold_exceeded",
			"pending", pending,
			"threshold", threshold,
		)
	}
}

// Router sends payouts to the anchor and dead-letters transient failures.
type Router struct {
	store     Store
	payout    PayoutFunc
	threshold int
	alert     AlertFunc
	logger    *slog.Logger
}

// RouterConfig configures a Router.
type RouterConfig struct {
	// AlertThreshold fires Alert when pending entries exceed it; 0 disables.
	AlertThreshold int
	// Alert is called when the threshold is exceeded. Defaults to LogAlert.
	Alert  AlertFunc
	Logger *slog.Logger
}

// NewRouter builds a Router.
func NewRouter(store Store, payout PayoutFunc, cfg RouterConfig) *Router {
	logger := cfg.Logger
	if logger == nil {
		logger = slog.New(slog.NewTextHandler(io.Discard, nil))
	}
	alert := cfg.Alert
	if alert == nil {
		alert = LogAlert(logger)
	}
	return &Router{store: store, payout: payout, threshold: cfg.AlertThreshold, alert: alert, logger: logger}
}

// Dispatch attempts the payout. Transient failures (network, timeout, 5xx)
// are persisted to the DLQ and reported as dead-lettered (nil error, true);
// permanent failures are returned to the caller unchanged.
func (r *Router) Dispatch(ctx context.Context, ev Event) (deadLettered bool, err error) {
	payoutErr := r.payout(ctx, ev)
	if payoutErr == nil {
		return false, nil
	}
	if !ShouldDeadLetter(payoutErr) {
		return false, payoutErr
	}
	ev.ErrorTrace = fmt.Sprintf("%+v", payoutErr)
	stored, err := r.store.Push(ctx, ev)
	if err != nil {
		return false, fmt.Errorf("dead-letter event %s: %w (payout error: %v)", ev.EventID, err, payoutErr)
	}
	r.logger.Warn("Anchor payout routed to DLQ",
		"dlq_id", stored.ID, "event_id", ev.EventID, "attempts", stored.AttemptCount, "error", payoutErr)
	r.checkThreshold(ctx)
	return true, nil
}

func (r *Router) checkThreshold(ctx context.Context) {
	if r.threshold <= 0 {
		return
	}
	n, err := r.store.CountPending(ctx)
	if err != nil {
		r.logger.Error("Failed to count DLQ entries", "error", err)
		return
	}
	if n > r.threshold {
		r.alert(ctx, n, r.threshold)
	}
}

// Retry replays one DLQ entry through the payout function. On success the
// entry is marked replayed; on failure its attempt count and error trace are
// updated and the payout error is returned.
func (r *Router) Retry(ctx context.Context, id int64) error {
	ev, err := r.store.Get(ctx, id)
	if err != nil {
		return err
	}
	if ev.Status == StatusReplayed {
		return ErrAlreadyReplayed
	}
	if payoutErr := r.payout(ctx, ev); payoutErr != nil {
		if err := r.store.RecordAttempt(ctx, id, fmt.Sprintf("%+v", payoutErr)); err != nil {
			return fmt.Errorf("record attempt: %w (payout error: %v)", err, payoutErr)
		}
		return payoutErr
	}
	return r.store.MarkReplayed(ctx, id)
}

// RetryAll replays every pending entry (up to limit) and returns how many
// succeeded. It is the automated replay path.
func (r *Router) RetryAll(ctx context.Context, limit int) (int, error) {
	events, err := r.store.List(ctx, StatusPending, limit)
	if err != nil {
		return 0, err
	}
	ok := 0
	for _, ev := range events {
		if ctx.Err() != nil {
			return ok, ctx.Err()
		}
		if err := r.Retry(ctx, ev.ID); err == nil {
			ok++
		}
	}
	return ok, nil
}
