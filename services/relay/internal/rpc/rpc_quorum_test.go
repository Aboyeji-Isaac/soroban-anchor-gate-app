package rpc

import (
	"context"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func newTestLogger() *slog.Logger {
	return slog.New(slog.NewTextHandler(io.Discard, nil))
}

func writeRPCResult(w http.ResponseWriter, latestLedger uint32, events []EventItem) {
	w.Header().Set("Content-Type", "application/json")
	resp := RPCResponse{
		JSONRPC: "2.0",
		ID:      1,
		Result: result{
			Events:       events,
			LatestLedger: latestLedger,
		},
	}
	_ = json.NewEncoder(w).Encode(resp)
}

func writeRPCError(w http.ResponseWriter, code int, msg string) {
	w.Header().Set("Content-Type", "application/json")
	resp := RPCResponse{
		JSONRPC: "2.0",
		ID:      1,
		Error: &RPCError{
			Code:    code,
			Message: msg,
		},
	}
	_ = json.NewEncoder(w).Encode(resp)
}

func TestNewRPCQuorumClient_InitialURL(t *testing.T) {
	client := NewRPCQuorumClient("http://primary.local", "http://secondary.local", newTestLogger())
	if client.URL() != "http://primary.local" {
		t.Fatalf("expected initial URL http://primary.local, got %q", client.URL())
	}
}

func TestRPCQuorumClient_Failover_PrimaryUnreachable(t *testing.T) {
	primary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {}))
	primaryURL := primary.URL
	primary.Close() // Simulate unreachable primary

	secondary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 200, nil)
	}))
	defer secondary.Close()

	client := NewRPCQuorumClient(primaryURL, secondary.URL, newTestLogger())
	active := client.Failover(context.Background())
	if active != secondary.URL {
		t.Fatalf("expected failover to secondary %q, got %q", secondary.URL, active)
	}
	if client.URL() != secondary.URL {
		t.Fatalf("expected client.URL() == %q, got %q", secondary.URL, client.URL())
	}

	ledger, err := client.GetLatestLedger(context.Background())
	if err != nil {
		t.Fatalf("expected GetLatestLedger on secondary to succeed, got error: %v", err)
	}
	if ledger != 200 {
		t.Fatalf("expected ledger 200, got %d", ledger)
	}
}

func TestRPCQuorumClient_Failover_PrimaryLaggingBehindSecondary(t *testing.T) {
	primary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 100, nil)
	}))
	defer primary.Close()

	secondary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 110, nil)
	}))
	defer secondary.Close()

	client := NewRPCQuorumClient(primary.URL, secondary.URL, newTestLogger())
	active := client.Failover(context.Background())
	if active != secondary.URL {
		t.Fatalf("expected failover to secondary %q when primary lags behind, got %q", secondary.URL, active)
	}
}

func TestRPCQuorumClient_Failover_PrimaryAheadWithinThreshold(t *testing.T) {
	primary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 103, nil)
	}))
	defer primary.Close()

	secondary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 100, nil)
	}))
	defer secondary.Close()

	client := NewRPCQuorumClient(primary.URL, secondary.URL, newTestLogger())
	// Start on secondary to verify Failover switches back to primary when diff is in (0, 5].
	client.currentURL = secondary.URL

	active := client.Failover(context.Background())
	if active != primary.URL {
		t.Fatalf("expected active URL %q when primary is ahead within threshold, got %q", primary.URL, active)
	}
}

func TestRPCQuorumClient_Failover_DiffExceedsThreshold(t *testing.T) {
	primary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 120, nil)
	}))
	defer primary.Close()

	secondary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 100, nil)
	}))
	defer secondary.Close()

	client := NewRPCQuorumClient(primary.URL, secondary.URL, newTestLogger())
	active := client.Failover(context.Background())
	if active != secondary.URL {
		t.Fatalf("expected active URL %q when diff > 5, got %q", secondary.URL, active)
	}
}

func TestRPCQuorumClient_Failover_SecondaryUnreachable(t *testing.T) {
	primary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 150, nil)
	}))
	defer primary.Close()

	secondary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {}))
	secondaryURL := secondary.URL
	secondary.Close()

	client := NewRPCQuorumClient(primary.URL, secondaryURL, newTestLogger())
	active := client.Failover(context.Background())
	if active != primary.URL {
		t.Fatalf("expected to keep primary %q when secondary fails, got %q", primary.URL, active)
	}
}

func TestRPCQuorumClient_Failover_PrimaryJSONRPCError(t *testing.T) {
	primary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCError(w, -32603, "internal error")
	}))
	defer primary.Close()

	secondary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 300, nil)
	}))
	defer secondary.Close()

	client := NewRPCQuorumClient(primary.URL, secondary.URL, newTestLogger())
	active := client.Failover(context.Background())
	if active != secondary.URL {
		t.Fatalf("expected failover to secondary %q on primary JSON-RPC error, got %q", secondary.URL, active)
	}
}

func TestRPCQuorumClient_JSONRPCErrorPayload(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCError(w, -32600, "invalid request")
	}))
	defer srv.Close()

	client := NewRPCQuorumClient(srv.URL, srv.URL, newTestLogger())

	_, err := client.GetLatestLedger(context.Background())
	if err == nil {
		t.Fatal("expected error from GetLatestLedger on JSON-RPC error payload, got nil")
	}
	if !strings.Contains(err.Error(), "RPC error: -32600: invalid request") {
		t.Fatalf("unexpected error message: %v", err)
	}

	_, _, err = client.GetEvents(context.Background(), 100, nil)
	if err == nil {
		t.Fatal("expected error from GetEvents on JSON-RPC error payload, got nil")
	}
	if !strings.Contains(err.Error(), "RPC error: -32600: invalid request") {
		t.Fatalf("unexpected error message: %v", err)
	}
}

func TestRPCQuorumClient_HTTPErrorAndInvalidJSON(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusBadGateway)
		_, _ = w.Write([]byte("not-json"))
	}))
	defer srv.Close()

	client := NewRPCQuorumClient(srv.URL, srv.URL, newTestLogger())

	if _, err := client.GetLatestLedger(context.Background()); err == nil || !strings.Contains(err.Error(), "unmarshal error") {
		t.Fatalf("expected unmarshal error from GetLatestLedger, got %v", err)
	}

	if _, _, err := client.GetEvents(context.Background(), 1, nil); err == nil || !strings.Contains(err.Error(), "unmarshal error") {
		t.Fatalf("expected unmarshal error from GetEvents, got %v", err)
	}
}

func TestRPCQuorumClient_ContextTimeout(t *testing.T) {
	slowServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		select {
		case <-time.After(200 * time.Millisecond):
			writeRPCResult(w, 400, nil)
		case <-r.Context().Done():
		}
	}))
	defer slowServer.Close()

	secondary := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		writeRPCResult(w, 401, nil)
	}))
	defer secondary.Close()

	client := NewRPCQuorumClient(slowServer.URL, secondary.URL, newTestLogger())

	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()

	if _, err := client.GetLatestLedger(ctx); err == nil || !strings.Contains(err.Error(), "RPC HTTP error") {
		t.Fatalf("expected RPC HTTP timeout error from GetLatestLedger, got %v", err)
	}

	ctx2, cancel2 := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel2()

	if _, _, err := client.GetEvents(ctx2, 10, nil); err == nil || !strings.Contains(err.Error(), "RPC HTTP error") {
		t.Fatalf("expected RPC HTTP timeout error from GetEvents, got %v", err)
	}

	ctx3, cancel3 := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel3()

	active := client.Failover(ctx3)
	if active != secondary.URL {
		t.Fatalf("expected Failover to switch to secondary %q on primary timeout, got %q", secondary.URL, active)
	}
}

func TestRPCQuorumClient_GetEvents_Success(t *testing.T) {
	var capturedReq RPCRequest
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			t.Errorf("expected POST, got %s", r.Method)
		}
		if ct := r.Header.Get("Content-Type"); ct != "application/json" {
			t.Errorf("expected Content-Type application/json, got %q", ct)
		}
		if err := json.NewDecoder(r.Body).Decode(&capturedReq); err != nil {
			t.Errorf("failed to decode request: %v", err)
		}
		writeRPCResult(w, 555, []EventItem{
			{
				ID:                       "evt-1",
				Type:                     "contract",
				Ledger:                   550,
				ContractID:               "C123",
				Topic:                    []string{"escrow_created"},
				Value:                    EventValue{XDR: "AAAA"},
				InSuccessfulContractCall: true,
			},
		})
	}))
	defer srv.Close()

	client := NewRPCQuorumClient(srv.URL, srv.URL, newTestLogger())
	filters := []EventFilter{{Type: "contract", ContractIDs: []string{"C123"}}}
	events, latest, err := client.GetEvents(context.Background(), 500, filters)
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if latest != 555 {
		t.Fatalf("expected latest ledger 555, got %d", latest)
	}
	if len(events) != 1 || events[0].ID != "evt-1" || !events[0].InSuccessfulContractCall {
		t.Fatalf("unexpected events returned: %+v", events)
	}
	if capturedReq.Method != "getEvents" {
		t.Fatalf("expected method getEvents, got %q", capturedReq.Method)
	}
}
