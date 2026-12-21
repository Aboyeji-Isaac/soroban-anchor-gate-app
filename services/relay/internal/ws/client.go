package ws

import (
	"encoding/json"
	"strings"
	"sync"
	"time"

	"github.com/gorilla/websocket"
)

const (
	writeWait      = 10 * time.Second
	pongWait       = 60 * time.Second
	pingPeriod     = (pongWait * 9) / 10
	maxMessageSize = 512

	// maxSubscriptionValueLen bounds escrow IDs and payer addresses accepted in
	// inbound subscription messages.
	maxSubscriptionValueLen = 128
)

// Client is a middleman between the WebSocket connection and the Hub.
type Client struct {
	hub      *Hub
	conn     *websocket.Conn
	send     chan []byte
	channels map[string]bool
	// escrowTopics and payerTopics hold per-client topic filters.
	escrowTopics map[string]bool
	payerTopics  map[string]bool
	mu           sync.Mutex
}

// readPump pumps messages from the websocket connection to the hub.
func (c *Client) readPump() {
	defer func() {
		c.hub.unregister <- c
		_ = c.conn.Close()
	}()

	c.conn.SetReadLimit(maxMessageSize)
	_ = c.conn.SetReadDeadline(time.Now().Add(pongWait))
	c.conn.SetPongHandler(func(string) error {
		_ = c.conn.SetReadDeadline(time.Now().Add(pongWait))
		return nil
	})

	for {
		_, message, err := c.conn.ReadMessage()
		if err != nil {
			break
		}

		c.handleIncomingMessage(message)
	}
}

// sanitizeSubscriptionValue trims and validates an escrow_id or payer filter.
// It rejects empty values, over-long values, whitespace, control bytes and '/'.
func sanitizeSubscriptionValue(raw string) string {
	value := strings.TrimSpace(raw)
	if value == "" || len(value) > maxSubscriptionValueLen {
		return ""
	}
	for i := 0; i < len(value); i++ {
		b := value[i]
		if b < 0x21 || b > 0x7e || b == '/' {
			return ""
		}
	}
	return value
}

// handleIncomingMessage parses client messages (such as channel, escrow and payer subscriptions).
func (c *Client) handleIncomingMessage(data []byte) {
	// Enforce the message size limit defensively even if the transport limit changes.
	if len(data) == 0 || len(data) > maxMessageSize {
		return
	}

	var msg ClientMessage
	if err := json.Unmarshal(data, &msg); err == nil && strings.TrimSpace(msg.Action) != "" {
		action := strings.ToLower(strings.TrimSpace(msg.Action))
		switch action {
		case "subscribe":
			c.applyTopicFilters(msg, true)
		case "unsubscribe":
			c.applyTopicFilters(msg, false)
		}
		return
	}

	// Also support raw string commands like "subscribe:escrow:123" or "subscribe:payer:G..."
	str := strings.TrimSpace(string(data))
	if strings.HasPrefix(str, "subscribe:") && len(str) <= maxMessageSize {
		if channel := validateRawChannel(str); channel != "" {
			c.hub.Subscribe(c, channel)
		}
	} else if strings.HasPrefix(str, "unsubscribe:") && len(str) <= maxMessageSize {
		channel := strings.TrimPrefix(str, "un")
		if channel = validateRawChannel(channel); channel != "" {
			c.hub.Unsubscribe(c, channel)
		}
	}
}

// applyTopicFilters applies escrow_id, payer and channel filters from a parsed message.
func (c *Client) applyTopicFilters(msg ClientMessage, subscribe bool) {
	if escrowID := sanitizeSubscriptionValue(msg.EscrowID); escrowID != "" {
		if subscribe {
			c.hub.SubscribeEscrow(c, escrowID)
		} else {
			c.hub.UnsubscribeEscrow(c, escrowID)
		}
	}
	if payer := sanitizeSubscriptionValue(msg.Payer); payer != "" {
		if subscribe {
			c.hub.SubscribePayer(c, payer)
		} else {
			c.hub.UnsubscribePayer(c, payer)
		}
	}
	if channel := strings.TrimSpace(msg.Channel); channel != "" && len(channel) <= maxMessageSize {
		if subscribe {
			c.hub.Subscribe(c, channel)
		} else {
			c.hub.Unsubscribe(c, channel)
		}
	}
}

// validateRawChannel validates a raw channel token like "subscribe:escrow:101".
func validateRawChannel(str string) string {
	if len(str) == 0 || len(str) > maxSubscriptionValueLen+32 {
		return ""
	}
	for i := 0; i < len(str); i++ {
		b := str[i]
		if b < 0x21 || b > 0x7e {
			return ""
		}
	}
	return str
}

// writePump pumps messages from the hub to the websocket connection.
func (c *Client) writePump() {
	ticker := time.NewTicker(pingPeriod)
	defer func() {
		ticker.Stop()
		_ = c.conn.Close()
	}()

	for {
		select {
		case message, ok := <-c.send:
			_ = c.conn.SetWriteDeadline(time.Now().Add(writeWait))
			if !ok {
				// The hub closed the channel
				_ = c.conn.WriteMessage(websocket.CloseMessage, []byte{})
				return
			}

			w, err := c.conn.NextWriter(websocket.TextMessage)
			if err != nil {
				return
			}
			_, _ = w.Write(message)

			// Add queued messages to the current websocket frame
			n := len(c.send)
			for i := 0; i < n; i++ {
				_, _ = w.Write([]byte{'\n'})
				_, _ = w.Write(<-c.send)
			}

			if err := w.Close(); err != nil {
				return
			}

		case <-ticker.C:
			_ = c.conn.SetWriteDeadline(time.Now().Add(writeWait))
			if err := c.conn.WriteMessage(websocket.PingMessage, nil); err != nil {
				return
			}
		}
	}
}
