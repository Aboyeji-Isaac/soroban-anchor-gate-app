package telemetry

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	dto "github.com/prometheus/client_model/go"
)

func TestMetrics_PrometheusExpositionFormat(t *testing.T) {
	metrics := NewMetrics()
	metrics.RecordEscrowEvent("received")
	metrics.RecordEscrowEvent("completed")
	metrics.RecordEscrowEvent("completed")
	metrics.RecordRPCError("getEvents")
	metrics.RecordAnchorRequest("anchor.test", "sep24_deposit", "success")
	metrics.ObserveLedgerProcessing(1500 * time.Millisecond)
	metrics.ObserveAnchorPayout("anchor.test", 42*time.Second)

	req := httptest.NewRequest(http.MethodGet, "/metrics", nil)
	rec := httptest.NewRecorder()
	metrics.Handler().ServeHTTP(rec, req)

	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200 from /metrics, got %d", rec.Code)
	}
	contentType := rec.Header().Get("Content-Type")
	if !strings.HasPrefix(contentType, "text/plain") {
		t.Fatalf("expected Prometheus text exposition content type, got %q", contentType)
	}

	body := rec.Body.String()
	expected := []string{
		"# HELP escrow_events_total",
		"# TYPE escrow_events_total counter",
		`escrow_events_total{status="received"} 1`,
		`escrow_events_total{status="completed"} 2`,
		"# TYPE rpc_errors_total counter",
		`rpc_errors_total{method="getEvents"} 1`,
		"# TYPE anchor_requests_total counter",
		`anchor_requests_total{anchor="anchor.test",operation="sep24_deposit",status="success"} 1`,
		"# TYPE ledger_processing_duration_seconds histogram",
		`ledger_processing_duration_seconds_count{result="success"} 1`,
		`ledger_processing_duration_seconds_sum{result="success"} 1.5`,
		"# TYPE anchor_payout_latency_seconds histogram",
		`anchor_payout_latency_seconds_count{anchor="anchor.test"} 1`,
		`anchor_payout_latency_seconds_sum{anchor="anchor.test"} 42`,
	}
	for _, snippet := range expected {
		if !strings.Contains(body, snippet) {
			t.Errorf("expected /metrics output to contain %q", snippet)
		}
	}
}

func TestMetrics_RegistersRequiredCollectors(t *testing.T) {
	metrics := NewMetrics()
	metrics.RecordEscrowEvent("received")
	metrics.RecordRPCError("getLatestLedger")
	metrics.RecordAnchorRequest("anchor.test", "sep38_prices", "success")
	metrics.ObserveLedgerProcessing(time.Second)
	metrics.ObserveAnchorPayout("anchor.test", time.Minute)

	families, err := metrics.Registry().Gather()
	if err != nil {
		t.Fatalf("Gather error: %v", err)
	}

	byName := make(map[string]*dto.MetricFamily, len(families))
	for _, family := range families {
		byName[family.GetName()] = family
	}

	counterNames := []string{"escrow_events_total", "rpc_errors_total", "anchor_requests_total"}
	for _, name := range counterNames {
		family, ok := byName[name]
		if !ok {
			t.Fatalf("missing counter %s", name)
		}
		if family.GetType() != dto.MetricType_COUNTER {
			t.Errorf("%s should be a counter, got %s", name, family.GetType())
		}
		if len(family.GetMetric()) == 0 {
			t.Errorf("%s has no samples", name)
		}
	}

	histogramNames := []string{"ledger_processing_duration_seconds", "anchor_payout_latency_seconds"}
	for _, name := range histogramNames {
		family, ok := byName[name]
		if !ok {
			t.Fatalf("missing histogram %s", name)
		}
		if family.GetType() != dto.MetricType_HISTOGRAM {
			t.Errorf("%s should be a histogram, got %s", name, family.GetType())
		}
		if len(family.GetMetric()) == 0 || family.GetMetric()[0].GetHistogram() == nil {
			t.Errorf("%s has no histogram samples", name)
		}
	}
}

func TestMetrics_NilSafety(t *testing.T) {
	var metrics *Metrics
	metrics.RecordEscrowEvent("received")
	metrics.RecordRPCError("getEvents")
	metrics.RecordAnchorRequest("anchor.test", "sep24_deposit", "success")
	metrics.ObserveLedgerProcessing(time.Second)
	metrics.ObserveAnchorPayout("anchor.test", time.Second)

	if metrics.Registry() != nil {
		t.Fatal("expected nil registry for nil metrics")
	}

	rec := httptest.NewRecorder()
	metrics.Handler().ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/metrics", nil))
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200 for nil metrics handler, got %d", rec.Code)
	}
}

func TestMetrics_EmptyLabelsAreNormalised(t *testing.T) {
	metrics := NewMetrics()
	metrics.RecordEscrowEvent("")
	metrics.RecordRPCError("")
	metrics.RecordAnchorRequest("", "", "")

	families, err := metrics.Registry().Gather()
	if err != nil {
		t.Fatalf("Gather error: %v", err)
	}

	body := &strings.Builder{}
	for _, family := range families {
		switch family.GetName() {
		case "escrow_events_total":
			body.WriteString(family.GetMetric()[0].GetLabel()[0].GetValue())
		case "anchor_requests_total":
			for _, label := range family.GetMetric()[0].GetLabel() {
				body.WriteString(label.GetValue())
			}
		}
	}
	if !strings.Contains(body.String(), "unknown") {
		t.Fatalf("expected empty labels to normalise to 'unknown', got %q", body.String())
	}
}

// --- Custom gauges and the RPC failover counter (issue #279) ---

// gaugeValue returns the single sample of a gauge family, failing the test when
// the family is missing or is not a gauge.
func gaugeValue(t *testing.T, m *Metrics, name string) float64 {
	t.Helper()

	families, err := m.Registry().Gather()
	if err != nil {
		t.Fatalf("Gather error: %v", err)
	}
	for _, family := range families {
		if family.GetName() != name {
			continue
		}
		if family.GetType() != dto.MetricType_GAUGE {
			t.Fatalf("%s should be a gauge, got %s", name, family.GetType())
		}
		samples := family.GetMetric()
		if len(samples) != 1 {
			t.Fatalf("expected exactly 1 sample for %s, got %d", name, len(samples))
		}
		return samples[0].GetGauge().GetValue()
	}
	t.Fatalf("missing gauge %s", name)
	return 0
}

// counterValue returns the value of one labelled series of a counter family, or
// 0 when that series has not been touched.
func counterValue(t *testing.T, m *Metrics, name string, labels map[string]string) float64 {
	t.Helper()

	families, err := m.Registry().Gather()
	if err != nil {
		t.Fatalf("Gather error: %v", err)
	}
	for _, family := range families {
		if family.GetName() != name {
			continue
		}
		if family.GetType() != dto.MetricType_COUNTER {
			t.Fatalf("%s should be a counter, got %s", name, family.GetType())
		}
		for _, sample := range family.GetMetric() {
			matched := 0
			for _, label := range sample.GetLabel() {
				if want, ok := labels[label.GetName()]; ok && want == label.GetValue() {
					matched++
				}
			}
			if matched == len(labels) {
				return sample.GetCounter().GetValue()
			}
		}
		return 0
	}
	t.Fatalf("missing counter %s", name)
	return 0
}

func TestMetrics_NewGaugesAreRegisteredAndExposed(t *testing.T) {
	metrics := NewMetrics()
	metrics.SetOutboxPending(7)
	metrics.SetWSConnectedClients(3)
	metrics.RecordRPCFailover(RPCFailoverTargetSecondary, RPCFailoverReasonPrimaryUnreachable)

	if got := gaugeValue(t, metrics, "outbox_pending_count"); got != 7 {
		t.Errorf("outbox_pending_count = %v, want 7", got)
	}
	if got := gaugeValue(t, metrics, "ws_connected_clients"); got != 3 {
		t.Errorf("ws_connected_clients = %v, want 3", got)
	}

	req := httptest.NewRequest(http.MethodGet, "/metrics", nil)
	rec := httptest.NewRecorder()
	metrics.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200 from /metrics, got %d", rec.Code)
	}

	body := rec.Body.String()
	expected := []string{
		"# TYPE outbox_pending_count gauge",
		"outbox_pending_count 7",
		"# TYPE ws_connected_clients gauge",
		"ws_connected_clients 3",
		"# TYPE rpc_failover_total counter",
		`rpc_failover_total{reason="primary_unreachable",target="secondary"} 1`,
	}
	for _, snippet := range expected {
		if !strings.Contains(body, snippet) {
			t.Errorf("expected /metrics output to contain %q", snippet)
		}
	}
}

func TestMetrics_GaugesAreSetNotAccumulated(t *testing.T) {
	metrics := NewMetrics()

	// A gauge must track the latest value, so a backlog that drains is visible
	// as a fall rather than an ever-growing total.
	metrics.SetOutboxPending(12)
	metrics.SetOutboxPending(4)
	if got := gaugeValue(t, metrics, "outbox_pending_count"); got != 4 {
		t.Errorf("outbox_pending_count = %v, want 4 after re-set", got)
	}

	metrics.SetWSConnectedClients(5)
	metrics.SetWSConnectedClients(0)
	if got := gaugeValue(t, metrics, "ws_connected_clients"); got != 0 {
		t.Errorf("ws_connected_clients = %v, want 0 after re-set", got)
	}
}

func TestMetrics_GaugesClampNegativeValues(t *testing.T) {
	metrics := NewMetrics()
	metrics.SetOutboxPending(-5)
	metrics.SetWSConnectedClients(-1)

	if got := gaugeValue(t, metrics, "outbox_pending_count"); got != 0 {
		t.Errorf("outbox_pending_count = %v, want 0 for a negative count", got)
	}
	if got := gaugeValue(t, metrics, "ws_connected_clients"); got != 0 {
		t.Errorf("ws_connected_clients = %v, want 0 for a negative count", got)
	}
}

func TestMetrics_RPCFailoverCounterAccumulatesPerLabelSet(t *testing.T) {
	metrics := NewMetrics()
	metrics.RecordRPCFailover(RPCFailoverTargetSecondary, RPCFailoverReasonPrimaryUnreachable)
	metrics.RecordRPCFailover(RPCFailoverTargetSecondary, RPCFailoverReasonPrimaryUnreachable)
	metrics.RecordRPCFailover(RPCFailoverTargetPrimary, RPCFailoverReasonSecondaryUnreachable)

	if got := counterValue(t, metrics, "rpc_failover_total", map[string]string{
		"target": RPCFailoverTargetSecondary,
		"reason": RPCFailoverReasonPrimaryUnreachable,
	}); got != 2 {
		t.Errorf("secondary/primary_unreachable = %v, want 2", got)
	}
	if got := counterValue(t, metrics, "rpc_failover_total", map[string]string{
		"target": RPCFailoverTargetPrimary,
		"reason": RPCFailoverReasonSecondaryUnreachable,
	}); got != 1 {
		t.Errorf("primary/secondary_unreachable = %v, want 1", got)
	}
}

func TestMetrics_RPCFailoverEmptyLabelsAreNormalised(t *testing.T) {
	metrics := NewMetrics()
	metrics.RecordRPCFailover("", "")

	if got := counterValue(t, metrics, "rpc_failover_total", map[string]string{
		"target": "unknown",
		"reason": "unknown",
	}); got != 1 {
		t.Errorf("expected empty failover labels to normalise to 'unknown', got %v", got)
	}
}

func TestMetrics_NewRecordersAreNilSafe(t *testing.T) {
	var metrics *Metrics
	metrics.SetOutboxPending(4)
	metrics.SetWSConnectedClients(9)
	metrics.RecordRPCFailover(RPCFailoverTargetPrimary, RPCFailoverReasonSecondaryAhead)
	metrics.SetAuthToken("ignored")

	if metrics.AuthEnabled() {
		t.Fatal("expected nil metrics to report authentication disabled")
	}
}

// --- Metrics endpoint authentication (issue #279) ---

// scrape performs a /metrics request carrying the supplied headers.
func scrape(t *testing.T, metrics *Metrics, headers map[string]string) *httptest.ResponseRecorder {
	t.Helper()

	req := httptest.NewRequest(http.MethodGet, "/metrics", nil)
	for name, value := range headers {
		req.Header.Set(name, value)
	}
	rec := httptest.NewRecorder()
	metrics.Handler().ServeHTTP(rec, req)
	return rec
}

func TestMetricsAuth_DisabledByDefaultKeepsEndpointOpen(t *testing.T) {
	t.Setenv(MetricsAuthTokenEnv, "")

	metrics := NewMetrics()
	if metrics.AuthEnabled() {
		t.Fatal("expected authentication to be disabled when no token is configured")
	}

	rec := scrape(t, metrics, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected an unauthenticated scrape to succeed, got %d", rec.Code)
	}
	if !strings.Contains(rec.Body.String(), "outbox_pending_count") {
		t.Error("expected exposition output when authentication is disabled")
	}
}

func TestMetricsAuth_TokenFromEnvironment(t *testing.T) {
	t.Setenv(MetricsAuthTokenEnv, "  env-scrape-token  ")

	metrics := NewMetrics()
	if !metrics.AuthEnabled() {
		t.Fatal("expected authentication to be enabled from the environment")
	}

	// The configured value is trimmed, so trailing whitespace in a deployment
	// manifest cannot silently become part of the secret.
	if rec := scrape(t, metrics, map[string]string{"Authorization": "Bearer env-scrape-token"}); rec.Code != http.StatusOK {
		t.Fatalf("expected trimmed env token to authenticate, got %d", rec.Code)
	}
	if rec := scrape(t, metrics, nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 without a token, got %d", rec.Code)
	}
}

func TestMetricsAuth_RejectsUnauthenticatedScrape(t *testing.T) {
	metrics := NewMetrics()
	metrics.SetAuthToken("scrape-token")

	rec := scrape(t, metrics, nil)
	if rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 without credentials, got %d", rec.Code)
	}
	if challenge := rec.Header().Get("WWW-Authenticate"); !strings.Contains(challenge, "Bearer") {
		t.Errorf("expected a Bearer challenge, got %q", challenge)
	}
	// A rejected scrape must not leak a single sample.
	if strings.Contains(rec.Body.String(), "outbox_pending_count") {
		t.Error("401 response leaked exposition output")
	}
	if strings.Contains(rec.Body.String(), "scrape-token") {
		t.Error("401 response echoed the expected token")
	}
}

func TestMetricsAuth_AcceptsEverySupportedHeaderForm(t *testing.T) {
	metrics := NewMetrics()
	metrics.SetAuthToken("scrape-token")

	cases := []struct {
		name    string
		headers map[string]string
	}{
		{"bearer", map[string]string{"Authorization": "Bearer scrape-token"}},
		{"bearer lowercase scheme", map[string]string{"Authorization": "bearer scrape-token"}},
		{"apikey", map[string]string{"Authorization": "ApiKey scrape-token"}},
		{"x-api-key", map[string]string{"X-API-Key": "scrape-token"}},
		{"x-api-key padded", map[string]string{"X-API-Key": " scrape-token "}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rec := scrape(t, metrics, tc.headers)
			if rec.Code != http.StatusOK {
				t.Fatalf("expected 200, got %d", rec.Code)
			}
			if !strings.Contains(rec.Body.String(), "outbox_pending_count") {
				t.Error("expected exposition output for an authenticated scrape")
			}
		})
	}
}

func TestMetricsAuth_RejectsBadCredentials(t *testing.T) {
	metrics := NewMetrics()
	metrics.SetAuthToken("scrape-token")

	cases := []struct {
		name    string
		headers map[string]string
	}{
		{"wrong token", map[string]string{"Authorization": "Bearer wrong-token"}},
		{"token prefix", map[string]string{"Authorization": "Bearer scrape-toke"}},
		{"token with suffix", map[string]string{"Authorization": "Bearer scrape-token-extra"}},
		{"unsupported scheme", map[string]string{"Authorization": "Basic scrape-token"}},
		{"bare token without scheme", map[string]string{"Authorization": "scrape-token"}},
		{"wrong x-api-key", map[string]string{"X-API-Key": "wrong-token"}},
		{"empty bearer", map[string]string{"Authorization": "Bearer "}},
		{"empty x-api-key", map[string]string{"X-API-Key": ""}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rec := scrape(t, metrics, tc.headers)
			if rec.Code != http.StatusUnauthorized {
				t.Fatalf("expected 401, got %d", rec.Code)
			}
		})
	}
}

func TestMetricsAuth_CanBeToggledAtRuntime(t *testing.T) {
	metrics := NewMetrics()

	// Enable.
	metrics.SetAuthToken("first-token")
	if rec := scrape(t, metrics, nil); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 once a token is set, got %d", rec.Code)
	}

	// Rotate: the superseded token must stop working immediately.
	metrics.SetAuthToken("second-token")
	if rec := scrape(t, metrics, map[string]string{"Authorization": "Bearer first-token"}); rec.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 for the rotated-out token, got %d", rec.Code)
	}
	if rec := scrape(t, metrics, map[string]string{"Authorization": "Bearer second-token"}); rec.Code != http.StatusOK {
		t.Fatalf("expected 200 for the current token, got %d", rec.Code)
	}

	// Disable: whitespace counts as empty.
	metrics.SetAuthToken("   ")
	if metrics.AuthEnabled() {
		t.Fatal("expected a whitespace-only token to disable authentication")
	}
	if rec := scrape(t, metrics, nil); rec.Code != http.StatusOK {
		t.Fatalf("expected 200 once authentication is disabled, got %d", rec.Code)
	}
}

func TestMetricsAuth_HandlerIsSafeUnderConcurrentRotation(t *testing.T) {
	metrics := NewMetrics()
	metrics.SetAuthToken("scrape-token")
	handler := metrics.Handler()

	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < 50; j++ {
				req := httptest.NewRequest(http.MethodGet, "/metrics", nil)
				req.Header.Set("Authorization", "Bearer scrape-token")
				handler.ServeHTTP(httptest.NewRecorder(), req)
			}
		}()
	}
	for i := 0; i < 4; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < 50; j++ {
				metrics.SetAuthToken("scrape-token")
				_ = metrics.AuthEnabled()
			}
		}()
	}
	wg.Wait()
}

func TestMetricsAuth_NilMetricsHandlerStaysOpen(t *testing.T) {
	var metrics *Metrics
	rec := scrape(t, metrics, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200 for the nil metrics handler, got %d", rec.Code)
	}
}

func TestMetricsAuth_NilRequestIsRejectedWhenTokenSet(t *testing.T) {
	metrics := NewMetrics()

	// Defensive guard: with no token the endpoint is open, but once a token is
	// configured a request carrying no headers at all must never be let through.
	if !metrics.authorize(nil) {
		t.Fatal("expected a nil request to be allowed while authentication is disabled")
	}

	metrics.SetAuthToken("scrape-token")
	if metrics.authorize(nil) {
		t.Fatal("expected a nil request to be rejected once a token is configured")
	}
}
