// Package telemetry provides Prometheus metrics and OpenTelemetry trace
// context propagation for the relay daemon.
package telemetry

import (
	"crypto/subtle"
	"io"
	"net/http"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/prometheus/client_golang/prometheus"
	"github.com/prometheus/client_golang/prometheus/collectors"
	"github.com/prometheus/client_golang/prometheus/promhttp"
)

// MetricsAuthTokenEnv names the environment variable that, when set to a
// non-empty value, requires callers of the Prometheus endpoint to present that
// token. Authentication is opt-in so existing scrape configurations keep
// working unchanged; when the variable is unset the endpoint must be protected
// at the network layer instead.
const MetricsAuthTokenEnv = "METRICS_API_KEY"

// metricsAuthRealm is advertised in the WWW-Authenticate challenge returned to
// unauthenticated callers.
const metricsAuthRealm = `Bearer realm="relay-metrics"`

// Label values for rpc_failover_total. Keeping the vocabulary here stops
// producers from inventing divergent spellings for the same condition, which
// would silently split a single alert series in two.
const (
	// RPCFailoverTargetPrimary marks a switch onto the primary RPC endpoint.
	RPCFailoverTargetPrimary = "primary"
	// RPCFailoverTargetSecondary marks a switch onto the secondary RPC endpoint.
	RPCFailoverTargetSecondary = "secondary"

	// RPCFailoverReasonPrimaryUnreachable means the primary ledger probe failed.
	RPCFailoverReasonPrimaryUnreachable = "primary_unreachable"
	// RPCFailoverReasonSecondaryUnreachable means the secondary ledger probe failed.
	RPCFailoverReasonSecondaryUnreachable = "secondary_unreachable"
	// RPCFailoverReasonSecondaryLagging means the secondary trails the primary
	// by more than the quorum lag threshold.
	RPCFailoverReasonSecondaryLagging = "secondary_lagging"
	// RPCFailoverReasonSecondaryBehind means the secondary trails the primary
	// but remains within the quorum lag threshold.
	RPCFailoverReasonSecondaryBehind = "secondary_behind"
	// RPCFailoverReasonSecondaryAhead means the secondary is level with or
	// ahead of the primary.
	RPCFailoverReasonSecondaryAhead = "secondary_ahead"
)

// Metrics holds every relay Prometheus collector. All recording methods are
// nil-safe so callers can run without instrumentation.
//
// A Metrics value carries a mutex guarding the endpoint token and must be used
// through its pointer; it is never copied.
type Metrics struct {
	registry *prometheus.Registry

	escrowEvents     *prometheus.CounterVec
	rpcErrors        *prometheus.CounterVec
	anchorRequests   *prometheus.CounterVec
	ledgerProcessing *prometheus.HistogramVec
	anchorPayout     *prometheus.HistogramVec
	rpcFailover      *prometheus.CounterVec

	outboxPending prometheus.Gauge
	wsClients     prometheus.Gauge

	authMu    sync.RWMutex
	authToken string
}

// NewMetrics builds a relay metrics registry and registers every collector on
// it. A dedicated registry (instead of the Prometheus default one) keeps tests
// isolated and avoids duplicate registration panics.
//
// Endpoint authentication is enabled when MetricsAuthTokenEnv is set; callers
// that configure the relay programmatically should use SetAuthToken instead.
func NewMetrics() *Metrics {
	registry := prometheus.NewRegistry()

	escrowEvents := prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "escrow_events_total",
		Help: "Total number of Soroban escrow events processed by the relay, partitioned by processing outcome.",
	}, []string{"status"})

	rpcErrors := prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "rpc_errors_total",
		Help: "Total number of Soroban RPC or Horizon call failures, partitioned by RPC method.",
	}, []string{"method"})

	anchorRequests := prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "anchor_requests_total",
		Help: "Total number of anchor HTTP requests issued by the relay, partitioned by anchor, operation and outcome.",
	}, []string{"anchor", "operation", "status"})

	ledgerProcessing := prometheus.NewHistogramVec(prometheus.HistogramOpts{
		Name:    "ledger_processing_duration_seconds",
		Help:    "Time spent processing a single ledger event window, in seconds.",
		Buckets: []float64{0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10},
	}, []string{"result"})

	anchorPayout := prometheus.NewHistogramVec(prometheus.HistogramOpts{
		Name:    "anchor_payout_latency_seconds",
		Help:    "Latency between a SEP-24 transaction starting and its anchor payout completing, in seconds.",
		Buckets: []float64{1, 5, 15, 30, 60, 120, 300, 600, 1800, 3600},
	}, []string{"anchor"})

	rpcFailover := prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "rpc_failover_total",
		Help: "Total number of RPC endpoint failovers, partitioned by the endpoint that became active and the probe outcome that triggered the switch.",
	}, []string{"target", "reason"})

	outboxPending := prometheus.NewGauge(prometheus.GaugeOpts{
		Name: "outbox_pending_count",
		Help: "Current number of durable outbox events awaiting delivery, including retryable failures.",
	})

	wsClients := prometheus.NewGauge(prometheus.GaugeOpts{
		Name: "ws_connected_clients",
		Help: "Current number of WebSocket clients connected to the relay hub.",
	})

	registry.MustRegister(
		escrowEvents,
		rpcErrors,
		anchorRequests,
		ledgerProcessing,
		anchorPayout,
		rpcFailover,
		outboxPending,
		wsClients,
		collectors.NewGoCollector(),
		collectors.NewProcessCollector(collectors.ProcessCollectorOpts{}),
	)

	return &Metrics{
		registry:         registry,
		escrowEvents:     escrowEvents,
		rpcErrors:        rpcErrors,
		anchorRequests:   anchorRequests,
		ledgerProcessing: ledgerProcessing,
		anchorPayout:     anchorPayout,
		rpcFailover:      rpcFailover,
		outboxPending:    outboxPending,
		wsClients:        wsClients,
		authToken:        strings.TrimSpace(os.Getenv(MetricsAuthTokenEnv)),
	}
}

// Registry exposes the underlying Prometheus registry.
func (m *Metrics) Registry() *prometheus.Registry {
	if m == nil {
		return nil
	}
	return m.registry
}

// SetAuthToken configures the token required by the Prometheus endpoint. An
// empty or whitespace-only token disables authentication, leaving the endpoint
// open as before.
func (m *Metrics) SetAuthToken(token string) {
	if m == nil {
		return
	}
	m.authMu.Lock()
	m.authToken = strings.TrimSpace(token)
	m.authMu.Unlock()
}

// AuthEnabled reports whether the Prometheus endpoint currently requires a token.
func (m *Metrics) AuthEnabled() bool {
	if m == nil {
		return false
	}
	m.authMu.RLock()
	defer m.authMu.RUnlock()
	return m.authToken != ""
}

// authorize reports whether r may read the metrics endpoint. It accepts the
// token as "Authorization: Bearer <token>", "Authorization: ApiKey <token>" or
// "X-API-Key: <token>", matching the admin API convention, and compares in
// constant time so a rejected request leaks nothing about the expected value.
func (m *Metrics) authorize(r *http.Request) bool {
	m.authMu.RLock()
	expected := m.authToken
	m.authMu.RUnlock()

	if expected == "" {
		return true
	}
	if r == nil {
		return false
	}

	if authHeader := r.Header.Get("Authorization"); authHeader != "" {
		parts := strings.SplitN(authHeader, " ", 2)
		if len(parts) == 2 && (strings.EqualFold(parts[0], "bearer") || strings.EqualFold(parts[0], "apikey")) {
			provided := strings.TrimSpace(parts[1])
			if subtle.ConstantTimeCompare([]byte(provided), []byte(expected)) == 1 {
				return true
			}
		}
	}

	if apiKey := r.Header.Get("X-API-Key"); apiKey != "" {
		provided := strings.TrimSpace(apiKey)
		if subtle.ConstantTimeCompare([]byte(provided), []byte(expected)) == 1 {
			return true
		}
	}

	return false
}

// Handler serves the Prometheus text exposition format at /metrics, enforcing
// token authentication when one is configured.
func (m *Metrics) Handler() http.Handler {
	if m == nil {
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "text/plain; version=0.0.4; charset=utf-8")
			w.WriteHeader(http.StatusOK)
		})
	}

	exposition := promhttp.HandlerFor(m.registry, promhttp.HandlerOpts{})
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !m.authorize(r) {
			w.Header().Set("WWW-Authenticate", metricsAuthRealm)
			w.Header().Set("Content-Type", "text/plain; charset=utf-8")
			w.WriteHeader(http.StatusUnauthorized)
			_, _ = io.WriteString(w, "unauthorized\n")
			return
		}
		exposition.ServeHTTP(w, r)
	})
}

// RecordEscrowEvent increments escrow_events_total for the given outcome
// (for example "received", "completed" or "failed").
func (m *Metrics) RecordEscrowEvent(status string) {
	if m == nil {
		return
	}
	m.escrowEvents.WithLabelValues(labelOrUnknown(status)).Inc()
}

// RecordRPCError increments rpc_errors_total for a failing RPC method.
func (m *Metrics) RecordRPCError(method string) {
	if m == nil {
		return
	}
	m.rpcErrors.WithLabelValues(labelOrUnknown(method)).Inc()
}

// RecordAnchorRequest increments anchor_requests_total for an anchor call.
func (m *Metrics) RecordAnchorRequest(anchor, operation, status string) {
	if m == nil {
		return
	}
	m.anchorRequests.WithLabelValues(labelOrUnknown(anchor), labelOrUnknown(operation), labelOrUnknown(status)).Inc()
}

// RecordRPCFailover increments rpc_failover_total when the relay switches its
// active RPC endpoint. Callers must only record an actual change of endpoint,
// never a routine quorum probe.
func (m *Metrics) RecordRPCFailover(target, reason string) {
	if m == nil {
		return
	}
	m.rpcFailover.WithLabelValues(labelOrUnknown(target), labelOrUnknown(reason)).Inc()
}

// SetOutboxPending records the current depth of the durable outbox backlog.
// Negative counts are clamped to zero: a queue depth cannot be negative, and
// exporting one would break range-based alert expressions.
func (m *Metrics) SetOutboxPending(count int) {
	if m == nil {
		return
	}
	if count < 0 {
		count = 0
	}
	m.outboxPending.Set(float64(count))
}

// SetWSConnectedClients records the current number of connected WebSocket
// clients. Negative counts are clamped to zero.
func (m *Metrics) SetWSConnectedClients(count int) {
	if m == nil {
		return
	}
	if count < 0 {
		count = 0
	}
	m.wsClients.Set(float64(count))
}

// ObserveLedgerProcessing records how long a ledger event window took to
// process.
func (m *Metrics) ObserveLedgerProcessing(duration time.Duration) {
	if m == nil {
		return
	}
	result := "success"
	if duration < 0 {
		duration = 0
		result = "error"
	}
	m.ledgerProcessing.WithLabelValues(result).Observe(duration.Seconds())
}

// ObserveAnchorPayout records the latency of a completed anchor payout.
func (m *Metrics) ObserveAnchorPayout(anchor string, duration time.Duration) {
	if m == nil || duration < 0 {
		return
	}
	m.anchorPayout.WithLabelValues(labelOrUnknown(anchor)).Observe(duration.Seconds())
}

func labelOrUnknown(value string) string {
	if value == "" {
		return "unknown"
	}
	return value
}
