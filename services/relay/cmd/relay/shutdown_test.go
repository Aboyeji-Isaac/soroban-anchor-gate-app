package main

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"os/signal"
	"sync"
	"syscall"
	"testing"
	"time"
)

func TestShutdownWaitsForInFlightWork(t *testing.T) {
	c := NewShutdownCoordinator(2*time.Second, nil)
	var order []string
	var mu sync.Mutex
	record := func(s string) { mu.Lock(); order = append(order, s); mu.Unlock() }
	c.OnShutdown("db", func(context.Context) error { record("db"); return nil })
	c.OnShutdown("http", func(context.Context) error { record("http"); return nil })

	done, err := c.Track()
	if err != nil {
		t.Fatal(err)
	}
	go func() {
		time.Sleep(100 * time.Millisecond)
		if c.WorkContext().Err() != nil {
			t.Error("work context cancelled before in-flight work finished")
		}
		record("payout")
		done()
	}()

	if err := c.Shutdown(); err != nil {
		t.Fatalf("unexpected shutdown error: %v", err)
	}
	want := []string{"payout", "http", "db"}
	if len(order) != len(want) {
		t.Fatalf("order = %v, want %v", order, want)
	}
	for i := range want {
		if order[i] != want[i] {
			t.Fatalf("order = %v, want %v", order, want)
		}
	}
	if c.WorkContext().Err() == nil {
		t.Fatal("work context should be cancelled after shutdown")
	}
}

func TestShutdownStopsAcceptingNewWork(t *testing.T) {
	c := NewShutdownCoordinator(time.Second, nil)
	if !c.Accepting() {
		t.Fatal("expected coordinator to accept work initially")
	}
	if err := c.Shutdown(); err != nil {
		t.Fatal(err)
	}
	if c.Accepting() {
		t.Fatal("expected coordinator to reject work after shutdown")
	}
	if _, err := c.Track(); !errors.Is(err, ErrShuttingDown) {
		t.Fatalf("Track after shutdown: got %v, want ErrShuttingDown", err)
	}
}

func TestShutdownDrainTimeout(t *testing.T) {
	c := NewShutdownCoordinator(50*time.Millisecond, nil)
	closed := false
	c.OnShutdown("db", func(context.Context) error { closed = true; return nil })
	if _, err := c.Track(); err != nil { // never completed
		t.Fatal(err)
	}
	start := time.Now()
	err := c.Shutdown()
	if !errors.Is(err, ErrDrainTimeout) {
		t.Fatalf("got %v, want ErrDrainTimeout", err)
	}
	if time.Since(start) > time.Second {
		t.Fatal("shutdown did not respect drain timeout")
	}
	if !closed {
		t.Fatal("resources must still be closed after a drain timeout")
	}
	if c.WorkContext().Err() == nil {
		t.Fatal("in-flight work should be cancelled after drain timeout")
	}
}

func TestShutdownIsIdempotentAndReportsCloserErrors(t *testing.T) {
	c := NewShutdownCoordinator(time.Second, nil)
	calls := 0
	boom := errors.New("boom")
	c.OnShutdown("db", func(context.Context) error { calls++; return boom })
	c.OnShutdown("ok", func(context.Context) error { calls++; return nil })
	err1 := c.Shutdown()
	err2 := c.Shutdown()
	if !errors.Is(err1, boom) || !errors.Is(err2, boom) {
		t.Fatalf("expected closer error, got %v / %v", err1, err2)
	}
	if calls != 2 {
		t.Fatalf("closers ran %d times, want 2", calls)
	}
}

func TestDefaultDrainTimeout(t *testing.T) {
	if c := NewShutdownCoordinator(0, nil); c.timeout != 30*time.Second {
		t.Fatalf("default drain timeout = %v, want 30s", c.timeout)
	}
}

func TestTrackDoneIsSafeToCallTwice(t *testing.T) {
	c := NewShutdownCoordinator(time.Second, nil)
	done, _ := c.Track()
	done()
	done()
	if err := c.Shutdown(); err != nil {
		t.Fatal(err)
	}
}

func TestHealthGateReportsDraining(t *testing.T) {
	c := NewShutdownCoordinator(time.Second, nil)
	h := c.HealthGate(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(http.StatusOK) }))

	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/health", nil))
	if rec.Code != http.StatusOK {
		t.Fatalf("healthy status = %d", rec.Code)
	}
	_ = c.Shutdown()
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/health", nil))
	if rec.Code != http.StatusServiceUnavailable {
		t.Fatalf("draining status = %d, want 503", rec.Code)
	}
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/metrics", nil))
	if rec.Code != http.StatusOK {
		t.Fatalf("non-health routes must still be served while draining, got %d", rec.Code)
	}
}

// TestSIGTERMTriggersGracefulShutdown exercises the same signal wiring main
// uses: a SIGTERM cancels the signal context and the coordinator drains.
func TestSIGTERMTriggersGracefulShutdown(t *testing.T) {
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	c := NewShutdownCoordinator(time.Second, nil)
	done, _ := c.Track()
	finished := make(chan struct{})
	go func() {
		<-ctx.Done()
		time.Sleep(20 * time.Millisecond)
		close(finished)
		done()
	}()

	if err := syscall.Kill(os.Getpid(), syscall.SIGTERM); err != nil {
		t.Fatal(err)
	}
	select {
	case <-ctx.Done():
	case <-time.After(2 * time.Second):
		t.Fatal("SIGTERM was not intercepted")
	}
	if err := c.Shutdown(); err != nil {
		t.Fatal(err)
	}
	select {
	case <-finished:
	default:
		t.Fatal("shutdown returned before in-flight work completed")
	}
}
