// Package dlq implements a persistent dead-letter queue (DLQ) and replay
// engine for anchor payouts that fail with transient network or 5xx errors.
//
// A Router wraps the payout call: when the anchor endpoint is unreachable or
// answers with a server error, the event is stored in the dlq_events table
// together with its error trace, attempt count, and payload instead of being
// dropped. Operators inspect and replay entries with `relay-cli dlq list` and
// `relay-cli dlq retry --id=N`, and an Alerter fires whenever the queue grows
// past a configured threshold.
package dlq

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/url"
	"time"
)

// Status values for a DLQ entry.
const (
	StatusPending  = "pending"
	StatusReplayed = "replayed"
)

// ErrNotFound is returned when a DLQ entry does not exist.
var ErrNotFound = errors.New("dlq event not found")

// ErrAlreadyReplayed is returned when retrying an entry that already succeeded.
var ErrAlreadyReplayed = errors.New("dlq event already replayed")

// Event is one dead-lettered payout.
type Event struct {
	ID           int64     `json:"id"`
	EventID      string    `json:"event_id"`
	EventType    string    `json:"event_type"`
	Payload      string    `json:"payload"`
	ErrorTrace   string    `json:"error_trace"`
	AttemptCount int       `json:"attempt_count"`
	Status       string    `json:"status"`
	CreatedAt    time.Time `json:"created_at"`
	UpdatedAt    time.Time `json:"updated_at"`
}

// Store persists DLQ entries.
type Store interface {
	// Push records a failure. If a pending entry for the same EventID exists,
	// its attempt count is incremented and the error trace updated.
	Push(ctx context.Context, ev Event) (Event, error)
	// List returns entries with the given status ("" for all), oldest first.
	List(ctx context.Context, status string, limit int) ([]Event, error)
	// Get returns one entry by id.
	Get(ctx context.Context, id int64) (Event, error)
	// RecordAttempt increments the attempt count and stores a new error trace.
	RecordAttempt(ctx context.Context, id int64, errorTrace string) error
	// MarkReplayed marks an entry as successfully replayed.
	MarkReplayed(ctx context.Context, id int64) error
	// CountPending returns the number of pending entries.
	CountPending(ctx context.Context) (int, error)
}

// StatusError is implemented by errors that carry an HTTP status code.
type StatusError interface {
	error
	StatusCode() int
}

// HTTPStatusError is a simple StatusError for anchor HTTP responses.
type HTTPStatusError struct {
	Code int
	Body string
}

func (e *HTTPStatusError) Error() string {
	return fmt.Sprintf("anchor responded with HTTP %d: %s", e.Code, e.Body)
}

// StatusCode returns the HTTP status code.
func (e *HTTPStatusError) StatusCode() int { return e.Code }

// ShouldDeadLetter reports whether err is a transient anchor failure that must
// be routed to the DLQ: network errors, timeouts, and HTTP 5xx responses.
// Client errors (4xx) and validation failures are not retryable and are not
// dead-lettered.
func ShouldDeadLetter(err error) bool {
	if err == nil {
		return false
	}
	var se StatusError
	if errors.As(err, &se) {
		return se.StatusCode() >= 500
	}
	if errors.Is(err, context.DeadlineExceeded) {
		return true
	}
	var netErr net.Error
	if errors.As(err, &netErr) {
		return true
	}
	var urlErr *url.Error
	return errors.As(err, &urlErr)
}
