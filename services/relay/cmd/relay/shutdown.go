package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"sync"
	"sync/atomic"
	"time"
)

// defaultDrainTimeout is how long the relay waits for in-flight anchor
// payouts to finish after SIGTERM/SIGINT before forcing shutdown.
const defaultDrainTimeout = 30 * time.Second

// ErrShuttingDown is returned by Track once the coordinator stopped accepting
// new work.
var ErrShuttingDown = errors.New("relay is shutting down")

// ErrDrainTimeout is returned by Shutdown when in-flight work did not finish
// within the drain timeout.
var ErrDrainTimeout = errors.New("timed out waiting for in-flight work to drain")

type namedCloser struct {
	name string
	fn   func(context.Context) error
}

// ShutdownCoordinator gates new ledger events during shutdown, waits for
// in-flight anchor payouts to finish (bounded by a drain timeout), and then
// closes registered resources (HTTP server, workers, database connections) in
// reverse registration order.
type ShutdownCoordinator struct {
	mu       sync.Mutex
	inflight sync.WaitGroup
	draining atomic.Bool
	closers  []namedCloser
	timeout  time.Duration
	logger   *slog.Logger
	once     sync.Once
	result   error

	// workCtx is handed to in-flight work so it is not cancelled by the
	// shutdown signal itself, only when the drain timeout elapses.
	workCtx    context.Context
	cancelWork context.CancelFunc
}

// NewShutdownCoordinator returns a coordinator with the given drain timeout.
// A non-positive timeout uses defaultDrainTimeout.
func NewShutdownCoordinator(timeout time.Duration, logger *slog.Logger) *ShutdownCoordinator {
	if timeout <= 0 {
		timeout = defaultDrainTimeout
	}
	if logger == nil {
		logger = slog.New(slog.NewTextHandler(io.Discard, nil))
	}
	ctx, cancel := context.WithCancel(context.Background())
	return &ShutdownCoordinator{timeout: timeout, logger: logger, workCtx: ctx, cancelWork: cancel}
}

// WorkContext is the context in-flight work should run under. It survives the
// shutdown signal and is cancelled only when draining times out or completes.
func (c *ShutdownCoordinator) WorkContext() context.Context { return c.workCtx }

// Accepting reports whether new events may still be started.
func (c *ShutdownCoordinator) Accepting() bool { return !c.draining.Load() }

// Track registers one unit of in-flight work. The returned func must be called
// when the work completes. It fails once shutdown has begun.
func (c *ShutdownCoordinator) Track() (func(), error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.draining.Load() {
		return nil, ErrShuttingDown
	}
	c.inflight.Add(1)
	var done sync.Once
	return func() { done.Do(c.inflight.Done) }, nil
}

// OnShutdown registers a resource to close after in-flight work drains.
// Closers run in reverse registration order (like defer).
func (c *ShutdownCoordinator) OnShutdown(name string, fn func(context.Context) error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.closers = append(c.closers, namedCloser{name: name, fn: fn})
}

// Shutdown stops accepting work, waits up to the drain timeout for in-flight
// work, then runs every closer. It is idempotent; later calls return the
// first call's result.
func (c *ShutdownCoordinator) Shutdown() error {
	c.once.Do(func() { c.result = c.shutdown() })
	return c.result
}

func (c *ShutdownCoordinator) shutdown() error {
	c.mu.Lock()
	c.draining.Store(true)
	closers := append([]namedCloser(nil), c.closers...)
	c.mu.Unlock()

	c.logger.Info("Graceful shutdown: no longer accepting ledger events; draining in-flight payouts",
		"timeout", c.timeout.String())

	drained := make(chan struct{})
	go func() {
		c.inflight.Wait()
		close(drained)
	}()

	var errs []error
	select {
	case <-drained:
		c.logger.Info("Graceful shutdown: in-flight work drained")
	case <-time.After(c.timeout):
		c.logger.Error("Graceful shutdown: drain timeout exceeded; cancelling in-flight work")
		errs = append(errs, ErrDrainTimeout)
	}
	c.cancelWork()

	closeCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	for i := len(closers) - 1; i >= 0; i-- {
		cl := closers[i]
		if err := cl.fn(closeCtx); err != nil {
			c.logger.Error("Graceful shutdown: failed to close resource", "resource", cl.name, "error", err)
			errs = append(errs, fmt.Errorf("%s: %w", cl.name, err))
			continue
		}
		c.logger.Info("Graceful shutdown: closed resource", "resource", cl.name)
	}
	return errors.Join(errs...)
}

// HealthGate wraps an HTTP handler so container healthchecks see the relay as
// unhealthy (503) while it drains, letting orchestrators stop routing to it.
func (c *ShutdownCoordinator) HealthGate(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !c.Accepting() && (r.URL.Path == "/health" || r.URL.Path == "/ready") {
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusServiceUnavailable)
			_, _ = w.Write([]byte(`{"status":"draining"}`))
			return
		}
		next.ServeHTTP(w, r)
	})
}
