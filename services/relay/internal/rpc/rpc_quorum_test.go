package rpc

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
)

func newMockRPCServer(t *testing.T, handler http.HandlerFunc) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(handler)
	t.Cleanup(srv.Close)
	return srv
}

func jsonRPCHandler(ledger *atomic.Uint32, events []EventItem, statusCode *atomic.Int32) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		if statusCode != nil {
			if code := int(statusCode.Load()); code >= 400 {
				http.Error(w, "upstream error", code)
				return
			}
		}

		var req RPCRequest
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}

		w.Header().Set("Content-Type", "application/json")
		resp := RPCResponse{
			JSONRPC: "2.0",
			ID:      req.ID,
			Result: result{
				LatestLedger: ledger.Load(),
				Events:       events,
			},
		}
		_ = json.NewEncoder(w).Encode(resp)
	}
}

func TestRPCQuorumClient_InitialURLAndNilLogger(t *testing.T) {
	t.Parallel()

	client := NewRPCQuorumClient("http://primary.local", "http://secondary.local", nil)
	if got := client.URL(); got != "http://primary.local" {
		t.Fatalf("expected initial URL http://primary.local, got %q", got)
	}
}

func TestRPCQuorumClient_HTTPStatusErrors(t *testing.T) {
	t.Parallel()

	for _, code := range []int{http.StatusBadRequest, http.StatusTooManyRequests, http.StatusInternalServerError, http.StatusServiceUnavailable} {
		code := code
		t.Run(http.StatusText(code), func(t *testing.T) {
			t.Parallel()
			srv := newMockRPCServer(t, func(w http.ResponseWriter, r *http.Request) {
				http.Error(w, "gateway failure", code)
			})
			client := NewRPCQuorumClient(srv.URL, srv.URL, nil)

			if _, err := client.GetLatestLedger(context.Background()); err == nil || !strings.Contains(err.Error(), "RPC HTTP status") {
				t.Fatalf("expected HTTP status error for %d in GetLatestLedger, got %v", code, err)
			}
			if _, _, err := client.GetEvents(context.Background(), 1, nil); err == nil || !strings.Contains(err.Error(), "RPC HTTP status") {
				t.Fatalf("expected HTTP status error for %d in GetEvents, got %v", code, err)
			}
		})
	}
}

func TestRPCQuorumClient_RPCErrorResponse(t *testing.T) {
	t.Parallel()

	srv := newMockRPCServer(t, func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(RPCResponse{
			JSONRPC: "2.0",
			ID:      1,
			Error:   &RPCError{Code: -32600, Message: "invalid request"},
		})
	})

	client := NewRPCQuorumClient(srv.URL, srv.URL, nil)
	if _, err := client.GetLatestLedger(context.Background()); err == nil || !strings.Contains(err.Error(), "-32600") {
		t.Fatalf("expected RPC error, got %v", err)
	}
}

func TestRPCQuorumClient_GetLatestLedgerAndEvents(t *testing.T) {
	t.Parallel()

	var ledger atomic.Uint32
	ledger.Store(4200)
	sampleEvents := []EventItem{{ID: "ev-1", Ledger: 4200, ContractID: "CABC"}}

	srv := newMockRPCServer(t, jsonRPCHandler(&ledger, sampleEvents, nil))
	client := NewRPCQuorumClient(srv.URL, srv.URL, nil)

	gotLedger, err := client.GetLatestLedger(context.Background())
	if err != nil {
		t.Fatalf("GetLatestLedger failed: %v", err)
	}
	if gotLedger != 4200 {
		t.Fatalf("expected ledger 4200, got %d", gotLedger)
	}

	gotEvents, evLedger, err := client.GetEvents(context.Background(), 4190, []EventFilter{{Type: "contract"}})
	if err != nil {
		t.Fatalf("GetEvents failed: %v", err)
	}
	if evLedger != 4200 || len(gotEvents) != 1 || gotEvents[0].ID != "ev-1" {
		t.Fatalf("unexpected GetEvents result: ledger=%d events=%+v", evLedger, gotEvents)
	}
}

func TestRPCQuorumClient_FailoverTransitions(t *testing.T) {
	t.Parallel()

	var primaryLedger, secondaryLedger atomic.Uint32
	var primaryStatus, secondaryStatus atomic.Int32
	primaryStatus.Store(http.StatusOK)
	secondaryStatus.Store(http.StatusOK)

	primary := newMockRPCServer(t, func(w http.ResponseWriter, r *http.Request) {
		jsonRPCHandler(&primaryLedger, nil, &primaryStatus)(w, r)
	})
	secondary := newMockRPCServer(t, func(w http.ResponseWriter, r *http.Request) {
		jsonRPCHandler(&secondaryLedger, nil, &secondaryStatus)(w, r)
	})

	client := NewRPCQuorumClient(primary.URL, secondary.URL, nil)

	// Primary HTTP 503 -> failover to secondary.
	primaryStatus.Store(http.StatusServiceUnavailable)
	if got := client.Failover(context.Background()); got != secondary.URL || client.URL() != secondary.URL {
		t.Fatalf("expected failover to secondary %q, got %q", secondary.URL, got)
	}

	// Primary recovers and secondary fails -> switch back to primary.
	primaryStatus.Store(http.StatusOK)
	primaryLedger.Store(100)
	secondaryStatus.Store(http.StatusInternalServerError)
	if got := client.Failover(context.Background()); got != primary.URL || client.URL() != primary.URL {
		t.Fatalf("expected primary %q when secondary fails, got %q", primary.URL, got)
	}

	// Secondary caught up within threshold (diff == 2 -> primary).
	secondaryStatus.Store(http.StatusOK)
	primaryLedger.Store(105)
	secondaryLedger.Store(103)
	if got := client.Failover(context.Background()); got != primary.URL {
		t.Fatalf("expected primary %q for small diff, got %q", primary.URL, got)
	}

	// Secondary ahead (diff <= 0 -> secondary).
	primaryLedger.Store(105)
	secondaryLedger.Store(110)
	if got := client.Failover(context.Background()); got != secondary.URL {
		t.Fatalf("expected secondary %q when ahead, got %q", secondary.URL, got)
	}
}

func TestRPCQuorumClient_ConcurrentReadsAndFailover(t *testing.T) {
	t.Parallel()

	var primaryLedger, secondaryLedger atomic.Uint32
	primaryLedger.Store(500)
	secondaryLedger.Store(502)

	var primaryStatus atomic.Int32
	primaryStatus.Store(http.StatusOK)

	primary := newMockRPCServer(t, func(w http.ResponseWriter, r *http.Request) {
		jsonRPCHandler(&primaryLedger, []EventItem{{ID: "p-ev"}}, &primaryStatus)(w, r)
	})
	secondary := newMockRPCServer(t, func(w http.ResponseWriter, r *http.Request) {
		jsonRPCHandler(&secondaryLedger, []EventItem{{ID: "s-ev"}}, nil)(w, r)
	})

	client := NewRPCQuorumClient(primary.URL, secondary.URL, nil)
	ctx := context.Background()

	var wg sync.WaitGroup
	const readers = 12
	const writers = 4
	const iterations = 25

	for i := 0; i < writers; i++ {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			for j := 0; j < iterations; j++ {
				if (id+j)%2 == 0 {
					primaryStatus.Store(http.StatusServiceUnavailable)
					secondaryLedger.Add(1)
				} else {
					primaryStatus.Store(http.StatusOK)
					primaryLedger.Add(1)
				}
				u := client.Failover(ctx)
				if u != primary.URL && u != secondary.URL {
					t.Errorf("unexpected failover URL: %q", u)
				}
			}
		}(i)
	}

	for i := 0; i < readers; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < iterations; j++ {
				u := client.URL()
				if u != primary.URL && u != secondary.URL {
					t.Errorf("unexpected URL() value: %q", u)
				}
				_, _ = client.GetLatestLedger(ctx)
				_, _, _ = client.GetEvents(ctx, 1, nil)
			}
		}()
	}

	wg.Wait()
}
