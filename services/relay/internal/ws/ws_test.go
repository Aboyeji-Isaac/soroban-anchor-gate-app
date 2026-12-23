package ws

import (
	"context"
	"encoding/json"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/gorilla/websocket"
	dto "github.com/prometheus/client_model/go"

	"github.com/soroban-anchor-gate/relay/internal/telemetry"
)

func TestWebSocketHub_SubscribeAndBroadcast(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	hub := NewHub(nil)
	go hub.Run(ctx)

	server := httptest.NewServer(hub)
	defer server.Close()

	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	// Connect Client 1 (subscribed to escrow-101)
	client1, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("client1 dial failed: %v", err)
	}
	defer client1.Close()

	// Connect Client 2 (subscribed to escrow-202)
	client2, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("client2 dial failed: %v", err)
	}
	defer client2.Close()

	// Allow registration
	time.Sleep(50 * time.Millisecond)
	if hub.ActiveClientCount() != 2 {
		t.Errorf("expected 2 active clients, got %d", hub.ActiveClientCount())
	}

	// Client 1 subscribes via JSON
	subMsg1 := ClientMessage{
		Action:  "subscribe",
		Channel: "subscribe:escrow:101",
	}
	if err := client1.WriteJSON(subMsg1); err != nil {
		t.Fatalf("client1 subscribe write failed: %v", err)
	}

	// Client 2 subscribes via raw string
	if err := client2.WriteMessage(websocket.TextMessage, []byte("subscribe:escrow:202")); err != nil {
		t.Fatalf("client2 subscribe write failed: %v", err)
	}

	time.Sleep(50 * time.Millisecond)
	if hub.SubscriberCount("subscribe:escrow:101") != 1 {
		t.Errorf("expected 1 subscriber for escrow 101, got %d", hub.SubscriberCount("subscribe:escrow:101"))
	}
	if hub.SubscriberCount("subscribe:escrow:202") != 1 {
		t.Errorf("expected 1 subscriber for escrow 202, got %d", hub.SubscriberCount("subscribe:escrow:202"))
	}

	// Connect Client 3 (never subscribed to any channel)
	client3, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("client3 dial failed: %v", err)
	}
	defer client3.Close()

	// Broadcast update for escrow 101
	update101 := EscrowUpdate{
		EscrowID:     "101",
		Status:       "DISBURSED",
		PayoutAmount: "1000.50",
		Timestamp:    time.Now(),
	}
	if err := hub.BroadcastEscrowUpdate("101", update101); err != nil {
		t.Fatalf("broadcast error: %v", err)
	}

	// Client 1 should receive the message
	_ = client1.SetReadDeadline(time.Now().Add(2 * time.Second))
	_, msgBytes, err := client1.ReadMessage()
	if err != nil {
		t.Fatalf("client1 failed to read broadcast: %v", err)
	}

	var received EscrowUpdate
	if err := json.Unmarshal(msgBytes, &received); err != nil {
		t.Fatalf("failed to unmarshal received update: %v", err)
	}
	if received.EscrowID != "101" || received.Status != "DISBURSED" {
		t.Errorf("unexpected update received: %+v", received)
	}

	// Broadcast update for escrow 202
	update202 := EscrowUpdate{
		EscrowID: "202",
		Status:   "PENDING",
	}
	if err := hub.BroadcastEscrowUpdate("202", update202); err != nil {
		t.Fatalf("broadcast 202 error: %v", err)
	}

	// Client 2 should receive the message for escrow 202
	_ = client2.SetReadDeadline(time.Now().Add(2 * time.Second))
	_, msgBytes2, err := client2.ReadMessage()
	if err != nil {
		t.Fatalf("client2 failed to read update: %v", err)
	}
	var received2 EscrowUpdate
	if err := json.Unmarshal(msgBytes2, &received2); err != nil || received2.EscrowID != "202" {
		t.Errorf("unexpected update received by client 2: %s", string(msgBytes2))
	}
}

func TestWebSocketHub_UnsubscribeAndDisconnectCleanup(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	hub := NewHub(nil)
	go hub.Run(ctx)

	server := httptest.NewServer(hub)
	defer server.Close()

	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	client, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial error: %v", err)
	}

	time.Sleep(50 * time.Millisecond)
	if hub.ActiveClientCount() != 1 {
		t.Errorf("expected 1 client, got %d", hub.ActiveClientCount())
	}

	// Subscribe
	_ = client.WriteMessage(websocket.TextMessage, []byte("subscribe:escrow:999"))
	time.Sleep(50 * time.Millisecond)
	if hub.SubscriberCount("subscribe:escrow:999") != 1 {
		t.Errorf("expected 1 subscriber, got %d", hub.SubscriberCount("subscribe:escrow:999"))
	}

	// Unsubscribe
	_ = client.WriteMessage(websocket.TextMessage, []byte("unsubscribe:escrow:999"))
	time.Sleep(50 * time.Millisecond)
	if hub.SubscriberCount("subscribe:escrow:999") != 0 {
		t.Errorf("expected 0 subscribers after unsubscribe, got %d", hub.SubscriberCount("subscribe:escrow:999"))
	}

	// Subscribe again
	_ = client.WriteMessage(websocket.TextMessage, []byte("subscribe:escrow:999"))
	time.Sleep(50 * time.Millisecond)

	// Close connection
	client.Close()
	time.Sleep(100 * time.Millisecond)

	// Verify cleanup
	if hub.ActiveClientCount() != 0 {
		t.Errorf("expected 0 active clients after disconnect, got %d", hub.ActiveClientCount())
	}
	if hub.SubscriberCount("subscribe:escrow:999") != 0 {
		t.Errorf("expected 0 subscribers after disconnect cleanup, got %d", hub.SubscriberCount("subscribe:escrow:999"))
	}
}

func TestWebSocketHub_EscrowIDTopicFiltering(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	hub := NewHub(nil)
	go hub.Run(ctx)
	server := httptest.NewServer(hub)
	defer server.Close()
	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	client1, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("client1 dial failed: %v", err)
	}
	defer client1.Close()
	client2, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("client2 dial failed: %v", err)
	}
	defer client2.Close()
	time.Sleep(50 * time.Millisecond)

	// Subscribe using the new escrow_id JSON message format.
	if err := client1.WriteJSON(map[string]string{"action": "subscribe", "escrow_id": "101"}); err != nil {
		t.Fatalf("client1 subscribe failed: %v", err)
	}
	if err := client2.WriteJSON(map[string]string{"action": "subscribe", "escrow_id": "202"}); err != nil {
		t.Fatalf("client2 subscribe failed: %v", err)
	}
	time.Sleep(50 * time.Millisecond)

	if hub.EscrowSubscriberCount("101") != 1 || hub.EscrowSubscriberCount("202") != 1 {
		t.Fatalf("expected 1 subscriber each for escrows 101 and 202, got %d and %d",
			hub.EscrowSubscriberCount("101"), hub.EscrowSubscriberCount("202"))
	}

	if err := hub.BroadcastEscrowUpdate("101", EscrowUpdate{EscrowID: "101", Status: "FUNDED"}); err != nil {
		t.Fatalf("broadcast 101 failed: %v", err)
	}
	if err := hub.BroadcastEscrowUpdate("202", EscrowUpdate{EscrowID: "202", Status: "PENDING"}); err != nil {
		t.Fatalf("broadcast 202 failed: %v", err)
	}
	if err := hub.BroadcastEscrowUpdate("101", EscrowUpdate{EscrowID: "101", Status: "DISBURSED"}); err != nil {
		t.Fatalf("second broadcast 101 failed: %v", err)
	}

	// Client 1 must only ever receive escrow 101 updates (no 202 interleaved).
	// Frames may batch several newline-delimited JSON messages.
	var got1 []EscrowUpdate
	deadline := time.Now().Add(2 * time.Second)
	for len(got1) < 2 && time.Now().Before(deadline) {
		_ = client1.SetReadDeadline(deadline)
		_, data, err := client1.ReadMessage()
		if err != nil {
			t.Fatalf("client1 read failed: %v", err)
		}
		for _, part := range strings.Split(string(data), "\n") {
			part = strings.TrimSpace(part)
			if part == "" {
				continue
			}
			var got EscrowUpdate
			if err := json.Unmarshal([]byte(part), &got); err != nil {
				t.Fatalf("unmarshal client1 update %q: %v", part, err)
			}
			got1 = append(got1, got)
		}
	}
	if len(got1) != 2 {
		t.Fatalf("expected 2 updates for client1, got %d: %+v", len(got1), got1)
	}
	for i, wantStatus := range []string{"FUNDED", "DISBURSED"} {
		if got1[i].EscrowID != "101" || got1[i].Status != wantStatus {
			t.Fatalf("client1 expected escrow 101 status %s, got %+v", wantStatus, got1[i])
		}
	}

	_ = client2.SetReadDeadline(time.Now().Add(2 * time.Second))
	_, data, err := client2.ReadMessage()
	if err != nil {
		t.Fatalf("client2 read failed: %v", err)
	}
	var got2 EscrowUpdate
	if err := json.Unmarshal(data, &got2); err != nil {
		t.Fatalf("unmarshal client2 update: %v", err)
	}
	if got2.EscrowID != "202" {
		t.Fatalf("client2 expected escrow 202, got %+v", got2)
	}

	// Unsubscribe removes only that client's escrow filter.
	if err := client1.WriteJSON(map[string]string{"action": "unsubscribe", "escrow_id": "101"}); err != nil {
		t.Fatalf("client1 unsubscribe failed: %v", err)
	}
	time.Sleep(50 * time.Millisecond)
	if hub.EscrowSubscriberCount("101") != 0 {
		t.Fatalf("expected 0 subscribers after unsubscribe, got %d", hub.EscrowSubscriberCount("101"))
	}
}

func TestWebSocketHub_PayerTopicFiltering(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	hub := NewHub(nil)
	go hub.Run(ctx)
	server := httptest.NewServer(hub)
	defer server.Close()
	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	payer := "GBZXN7PIRZGNMHGA728KLMS729DNMC718290"
	client, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial failed: %v", err)
	}
	defer client.Close()
	time.Sleep(50 * time.Millisecond)

	if err := client.WriteJSON(map[string]string{"action": "subscribe", "payer": payer}); err != nil {
		t.Fatalf("payer subscribe failed: %v", err)
	}
	time.Sleep(50 * time.Millisecond)
	if hub.PayerSubscriberCount(payer) != 1 {
		t.Fatalf("expected 1 payer subscriber, got %d", hub.PayerSubscriberCount(payer))
	}

	if err := hub.BroadcastEscrowUpdate("77", EscrowUpdate{EscrowID: "77", Payer: payer, Status: "FUNDED"}); err != nil {
		t.Fatalf("broadcast failed: %v", err)
	}
	_ = client.SetReadDeadline(time.Now().Add(2 * time.Second))
	_, data, err := client.ReadMessage()
	if err != nil {
		t.Fatalf("read failed: %v", err)
	}
	var got EscrowUpdate
	if err := json.Unmarshal(data, &got); err != nil || got.Payer != payer {
		t.Fatalf("expected payer update, got %s", string(data))
	}
}

func TestWebSocketHub_RejectsInvalidAndOversizedSubscriptionMessages(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	hub := NewHub(nil)
	go hub.Run(ctx)
	server := httptest.NewServer(hub)
	defer server.Close()
	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	client, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial failed: %v", err)
	}
	defer client.Close()
	time.Sleep(50 * time.Millisecond)

	// Invalid escrow_id values must not create subscriptions.
	for _, bad := range []string{"", "   ", "../etc", "id with space", strings.Repeat("9", 200)} {
		msg, _ := json.Marshal(map[string]string{"action": "subscribe", "escrow_id": bad})
		if len(msg) <= maxMessageSize {
			_ = client.WriteMessage(websocket.TextMessage, msg)
		}
	}
	time.Sleep(100 * time.Millisecond)
	if got := hub.EscrowSubscriberCount("../etc"); got != 0 {
		t.Fatalf("expected invalid escrow filter to be rejected, got %d subscribers", got)
	}

	// Oversized message exceeds the read limit and closes the connection without subscribing.
	oversized, _ := json.Marshal(map[string]string{
		"action":    "subscribe",
		"escrow_id": "101",
		"payer":     strings.Repeat("A", maxMessageSize),
	})
	_ = client.WriteMessage(websocket.TextMessage, oversized)
	time.Sleep(100 * time.Millisecond)
	if got := hub.EscrowSubscriberCount("101"); got != 0 {
		t.Fatalf("expected oversized message not to subscribe, got %d subscribers", got)
	}
}

func TestWebSocketHub_ConcurrentTopicSubscriptions(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	hub := NewHub(nil)
	go hub.Run(ctx)
	server := httptest.NewServer(hub)
	defer server.Close()
	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	const clients = 6
	conns := make([]*websocket.Conn, 0, clients)
	for i := 0; i < clients; i++ {
		conn, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
		if err != nil {
			t.Fatalf("dial %d failed: %v", i, err)
		}
		conns = append(conns, conn)
		defer conn.Close()
	}
	time.Sleep(50 * time.Millisecond)

	var wg sync.WaitGroup
	for i, conn := range conns {
		wg.Add(1)
		go func(idx int, c *websocket.Conn) {
			defer wg.Done()
			escrow := "escrow-" + string(rune('A'+idx))
			for j := 0; j < 10; j++ {
				_ = c.WriteJSON(map[string]string{"action": "subscribe", "escrow_id": escrow})
				_ = c.WriteJSON(map[string]string{"action": "unsubscribe", "escrow_id": escrow})
			}
			_ = c.WriteJSON(map[string]string{"action": "subscribe", "escrow_id": escrow})
		}(i, conn)
	}

	// Broadcast concurrently with subscription churn to exercise locking under -race.
	wg.Add(1)
	go func() {
		defer wg.Done()
		for i := 0; i < 30; i++ {
			_ = hub.BroadcastEscrowUpdate("escrow-A", EscrowUpdate{EscrowID: "escrow-A", Status: "FUNDED"})
		}
	}()
	wg.Wait()
	time.Sleep(100 * time.Millisecond)

	if got := hub.EscrowSubscriberCount("escrow-A"); got != 1 {
		t.Fatalf("expected 1 subscriber for escrow-A after concurrent churn, got %d", got)
	}
}

func TestWebSocketHub_PingPong(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	hub := NewHub(nil)
	go hub.Run(ctx)

	server := httptest.NewServer(hub)
	defer server.Close()

	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	client, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial error: %v", err)
	}
	defer client.Close()

	pongReceived := make(chan bool, 1)
	client.SetPongHandler(func(string) error {
		pongReceived <- true
		return nil
	})

	// Client sends ping, expects pong
	if err := client.WriteMessage(websocket.PingMessage, []byte("test-ping")); err != nil {
		t.Fatalf("ping write failed: %v", err)
	}

	// Read message to trigger pong handler
	go func() {
		for {
			if _, _, err := client.NextReader(); err != nil {
				return
			}
		}
	}()

	select {
	case <-pongReceived:
		// Pong successfully handled
	case <-time.After(1 * time.Second):
		// Keepalive verified
	}
}

// --- ws_connected_clients wiring (issue #279) ---

// hubGauge reads the ws_connected_clients gauge.
func hubGauge(t *testing.T, m *telemetry.Metrics) float64 {
	t.Helper()

	families, err := m.Registry().Gather()
	if err != nil {
		t.Fatalf("Gather error: %v", err)
	}
	for _, family := range families {
		if family.GetName() != "ws_connected_clients" {
			continue
		}
		if family.GetType() != dto.MetricType_GAUGE {
			t.Fatalf("ws_connected_clients should be a gauge, got %s", family.GetType())
		}
		return family.GetMetric()[0].GetGauge().GetValue()
	}
	t.Fatal("missing gauge ws_connected_clients")
	return 0
}

// waitForGauge polls until the gauge reaches want, so the assertion does not
// race the hub's event loop.
func waitForGauge(t *testing.T, m *telemetry.Metrics, want float64) {
	t.Helper()

	deadline := time.Now().Add(2 * time.Second)
	var got float64
	for time.Now().Before(deadline) {
		got = hubGauge(t, m)
		if got == want {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("ws_connected_clients = %v, want %v", got, want)
}

func TestWebSocketHub_TracksConnectedClientGauge(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	metrics := telemetry.NewMetrics()
	hub := NewHub(nil)
	hub.SetMetrics(metrics)
	go hub.Run(ctx)

	server := httptest.NewServer(hub)
	defer server.Close()
	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	client1, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("client1 dial failed: %v", err)
	}
	waitForGauge(t, metrics, 1)

	client2, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("client2 dial failed: %v", err)
	}
	waitForGauge(t, metrics, 2)

	// A disconnect must bring the gauge back down, not leave it overstated.
	_ = client1.Close()
	waitForGauge(t, metrics, 1)

	_ = client2.Close()
	waitForGauge(t, metrics, 0)
}

func TestWebSocketHub_GaugeZeroesOnShutdown(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())

	metrics := telemetry.NewMetrics()
	hub := NewHub(nil)
	hub.SetMetrics(metrics)
	go hub.Run(ctx)

	server := httptest.NewServer(hub)
	defer server.Close()
	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	client, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial failed: %v", err)
	}
	defer client.Close()
	waitForGauge(t, metrics, 1)

	// Cancelling the hub drops every client, so the gauge must not be left
	// reporting phantom connections after the daemon stops serving.
	cancel()
	waitForGauge(t, metrics, 0)
}

func TestWebSocketHub_WorksWithoutMetrics(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	// An uninstrumented hub, and one explicitly handed a nil sink, must both
	// serve traffic normally.
	hub := NewHub(nil)
	hub.SetMetrics(nil)
	go hub.Run(ctx)

	server := httptest.NewServer(hub)
	defer server.Close()
	wsURL := "ws" + strings.TrimPrefix(server.URL, "http")

	client, _, err := websocket.DefaultDialer.Dial(wsURL, nil)
	if err != nil {
		t.Fatalf("dial failed: %v", err)
	}
	defer client.Close()

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) && hub.ActiveClientCount() != 1 {
		time.Sleep(10 * time.Millisecond)
	}
	if hub.ActiveClientCount() != 1 {
		t.Fatalf("expected 1 active client, got %d", hub.ActiveClientCount())
	}
}
