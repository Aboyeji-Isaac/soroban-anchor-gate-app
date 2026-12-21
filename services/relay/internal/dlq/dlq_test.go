package dlq

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

// anchorPayout posts to an anchor endpoint and maps non-2xx to HTTPStatusError.
func anchorPayout(client *http.Client, url string) PayoutFunc {
	return func(ctx context.Context, ev Event) error {
		req, _ := http.NewRequestWithContext(ctx, http.MethodPost, url, nil)
		resp, err := client.Do(req)
		if err != nil {
			return err
		}
		defer resp.Body.Close()
		if resp.StatusCode >= 300 {
			return &HTTPStatusError{Code: resp.StatusCode}
		}
		return nil
	}
}

func TestShouldDeadLetter(t *testing.T) {
	cases := []struct {
		name string
		err  error
		want bool
	}{
		{"nil", nil, false},
		{"500", &HTTPStatusError{Code: 500}, true},
		{"503 wrapped", fmt.Errorf("payout: %w", &HTTPStatusError{Code: 503}), true},
		{"400", &HTTPStatusError{Code: 400}, false},
		{"timeout", context.DeadlineExceeded, true},
		{"net", &net.OpError{Op: "dial", Err: errors.New("refused")}, true},
		{"validation", errors.New("bad amount"), false},
	}
	for _, c := range cases {
		if got := ShouldDeadLetter(c.err); got != c.want {
			t.Errorf("%s: ShouldDeadLetter = %v, want %v", c.name, got, c.want)
		}
	}
}

func TestRouterDeadLettersOn5xx(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusBadGateway)
	}))
	defer srv.Close()

	store := NewMemoryStore()
	r := NewRouter(store, anchorPayout(srv.Client(), srv.URL), RouterConfig{})
	dl, err := r.Dispatch(context.Background(), Event{EventID: "ev-1", EventType: "disbursed", Payload: `{"a":1}`})
	if err != nil || !dl {
		t.Fatalf("Dispatch = (%v, %v), want (true, nil)", dl, err)
	}
	events, _ := store.List(context.Background(), StatusPending, 0)
	if len(events) != 1 {
		t.Fatalf("expected 1 DLQ entry, got %d", len(events))
	}
	e := events[0]
	if e.EventID != "ev-1" || e.Payload != `{"a":1}` || e.AttemptCount != 1 || e.ErrorTrace == "" {
		t.Fatalf("unexpected entry: %+v", e)
	}
}

func TestRouterDeadLettersOnNetworkFailure(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {}))
	url := srv.URL
	srv.Close() // connection refused

	store := NewMemoryStore()
	r := NewRouter(store, anchorPayout(&http.Client{Timeout: time.Second}, url), RouterConfig{})
	for i := 0; i < 3; i++ {
		if dl, err := r.Dispatch(context.Background(), Event{EventID: "ev-net"}); err != nil || !dl {
			t.Fatalf("Dispatch = (%v, %v)", dl, err)
		}
	}
	events, _ := store.List(context.Background(), "", 0)
	if len(events) != 1 || events[0].AttemptCount != 3 {
		t.Fatalf("expected one entry with 3 attempts, got %+v", events)
	}
}

func TestRouterDoesNotDeadLetterClientErrorsOrSuccess(t *testing.T) {
	store := NewMemoryStore()
	permanent := &HTTPStatusError{Code: 422}
	r := NewRouter(store, func(context.Context, Event) error { return permanent }, RouterConfig{})
	if dl, err := r.Dispatch(context.Background(), Event{EventID: "x"}); dl || !errors.Is(err, permanent) {
		t.Fatalf("Dispatch = (%v, %v)", dl, err)
	}
	r = NewRouter(store, func(context.Context, Event) error { return nil }, RouterConfig{})
	if dl, err := r.Dispatch(context.Background(), Event{EventID: "y"}); dl || err != nil {
		t.Fatalf("Dispatch = (%v, %v)", dl, err)
	}
	if n, _ := store.CountPending(context.Background()); n != 0 {
		t.Fatalf("expected empty DLQ, got %d", n)
	}
}

func TestRouterAlertsAboveThreshold(t *testing.T) {
	store := NewMemoryStore()
	var alerts []int
	r := NewRouter(store, func(context.Context, Event) error { return &HTTPStatusError{Code: 500} }, RouterConfig{
		AlertThreshold: 2,
		Alert:          func(_ context.Context, pending, _ int) { alerts = append(alerts, pending) },
	})
	for i := 0; i < 4; i++ {
		_, _ = r.Dispatch(context.Background(), Event{EventID: fmt.Sprintf("ev-%d", i)})
	}
	if len(alerts) != 2 || alerts[0] != 3 || alerts[1] != 4 {
		t.Fatalf("alerts = %v, want [3 4]", alerts)
	}
}

func TestRetry(t *testing.T) {
	ctx := context.Background()
	store := NewMemoryStore()
	fail := true
	r := NewRouter(store, func(context.Context, Event) error {
		if fail {
			return &HTTPStatusError{Code: 503}
		}
		return nil
	}, RouterConfig{})
	_, _ = r.Dispatch(ctx, Event{EventID: "ev"})

	if err := r.Retry(ctx, 1); err == nil {
		t.Fatal("expected retry to fail while anchor is down")
	}
	e, _ := store.Get(ctx, 1)
	if e.AttemptCount != 2 || e.Status != StatusPending {
		t.Fatalf("after failed retry: %+v", e)
	}

	fail = false
	if err := r.Retry(ctx, 1); err != nil {
		t.Fatalf("retry: %v", err)
	}
	e, _ = store.Get(ctx, 1)
	if e.Status != StatusReplayed {
		t.Fatalf("expected replayed, got %s", e.Status)
	}
	if err := r.Retry(ctx, 1); !errors.Is(err, ErrAlreadyReplayed) {
		t.Fatalf("got %v, want ErrAlreadyReplayed", err)
	}
	if err := r.Retry(ctx, 99); !errors.Is(err, ErrNotFound) {
		t.Fatalf("got %v, want ErrNotFound", err)
	}
	// A new failure for the same event after replay creates a fresh entry.
	fail = true
	_, _ = r.Dispatch(ctx, Event{EventID: "ev"})
	if n, _ := store.CountPending(ctx); n != 1 {
		t.Fatalf("pending = %d, want 1", n)
	}
}

func TestRetryAll(t *testing.T) {
	ctx := context.Background()
	store := NewMemoryStore()
	down := true
	r := NewRouter(store, func(_ context.Context, ev Event) error {
		if down || ev.EventID == "bad" {
			return &HTTPStatusError{Code: 500}
		}
		return nil
	}, RouterConfig{})
	for _, id := range []string{"a", "b", "bad"} {
		_, _ = r.Dispatch(ctx, Event{EventID: id})
	}
	down = false
	ok, err := r.RetryAll(ctx, 0)
	if err != nil || ok != 2 {
		t.Fatalf("RetryAll = (%d, %v), want (2, nil)", ok, err)
	}
	if n, _ := store.CountPending(ctx); n != 1 {
		t.Fatalf("pending = %d, want 1", n)
	}
}

func TestMemoryStoreListLimitAndMissing(t *testing.T) {
	ctx := context.Background()
	s := NewMemoryStore()
	for i := 0; i < 5; i++ {
		_, _ = s.Push(ctx, Event{EventID: fmt.Sprint(i)})
	}
	got, _ := s.List(ctx, "", 2)
	if len(got) != 2 || got[0].ID != 1 || got[1].ID != 2 {
		t.Fatalf("List limit: %+v", got)
	}
	if err := s.RecordAttempt(ctx, 42, "x"); !errors.Is(err, ErrNotFound) {
		t.Fatal(err)
	}
	if err := s.MarkReplayed(ctx, 42); !errors.Is(err, ErrNotFound) {
		t.Fatal(err)
	}
}
