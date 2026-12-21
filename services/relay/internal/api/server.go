package api

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	_ "embed"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/soroban-anchor-gate/relay/internal/store"
)

// RequestIDHeader is the HTTP header name used to carry request correlation IDs.
const RequestIDHeader = "X-Request-ID"

// Standardized machine-readable error codes returned in ErrorResponse payloads.
const (
	ErrCodeBadRequest       = "BAD_REQUEST"
	ErrCodeUnauthorized     = "UNAUTHORIZED"
	ErrCodeNotFound         = "NOT_FOUND"
	ErrCodeMethodNotAllowed = "METHOD_NOT_ALLOWED"
	ErrCodeInternalError    = "INTERNAL_ERROR"
)

type requestIDContextKey struct{}

var requestIDFallbackCounter atomic.Uint64

// RequestIDFromContext returns the request ID stored in ctx, or an empty string if unset.
func RequestIDFromContext(ctx context.Context) string {
	if ctx == nil {
		return ""
	}
	if id, ok := ctx.Value(requestIDContextKey{}).(string); ok {
		return id
	}
	return ""
}

// WithRequestID returns a copy of ctx carrying requestID.
func WithRequestID(ctx context.Context, requestID string) context.Context {
	return context.WithValue(ctx, requestIDContextKey{}, requestID)
}

//go:embed openapi.json
var openAPISpec []byte

// Server provides an HTTP REST API for relay monitoring, health, admin operations, and escrow queries.
type Server struct {
	mu         sync.RWMutex
	contractID string
	rpcURL     string
	relayStore store.IdempotencyStore
	startedAt  time.Time
	adminKey   string
	paused     bool
	escrows    map[string]EscrowResponse
	logger     *slog.Logger
}

// HealthResponse represents the health status of the relay daemon.
type HealthResponse struct {
	Status        string `json:"status"`
	ContractID    string `json:"contract_id"`
	CurrentCursor uint32 `json:"current_cursor"`
	UptimeSeconds int64  `json:"uptime_seconds"`
	Timestamp     int64  `json:"timestamp"`
}

// StatusResponse provides operational metrics and configuration details.
type StatusResponse struct {
	Status        string `json:"status"`
	ContractID    string `json:"contract_id"`
	RPCURL        string `json:"rpc_url"`
	CurrentCursor uint32 `json:"current_cursor"`
	Uptime        string `json:"uptime"`
	TotalEvents   int    `json:"total_events"`
	Paused        bool   `json:"paused"`
}

// PauseRequest is the optional JSON payload for POST /admin/pause.
type PauseRequest struct {
	Paused *bool `json:"paused,omitempty"`
}

// PauseResponse represents the response from POST /admin/pause.
type PauseResponse struct {
	Status    string `json:"status"`
	Paused    bool   `json:"paused"`
	Timestamp int64  `json:"timestamp"`
}

// EscrowResponse represents detailed escrow state.
type EscrowResponse struct {
	EscrowID        string `json:"escrow_id"`
	ContractID      string `json:"contract_id"`
	Status          string `json:"status"`
	Amount          string `json:"amount"`
	Payer           string `json:"payer"`
	Beneficiary     string `json:"beneficiary"`
	ProfileHash     string `json:"profile_hash"`
	CreatedAtLedger uint32 `json:"created_at_ledger"`
}

// ErrorResponse represents standard error JSON.
type ErrorResponse struct {
	Code      string `json:"code"`
	Error     string `json:"error"`
	Message   string `json:"message"`
	RequestID string `json:"request_id,omitempty"`
}

// NewServer creates a new HTTP API server instance.
// Admin endpoints remain disabled (fail-closed) unless ADMIN_API_KEY or SetAdminKey is configured.
func NewServer(contractID, rpcURL string, st store.IdempotencyStore) *Server {
	adminKey := strings.TrimSpace(os.Getenv("ADMIN_API_KEY"))

	s := &Server{
		contractID: contractID,
		rpcURL:     rpcURL,
		relayStore: st,
		startedAt:  time.Now(),
		adminKey:   adminKey,
		paused:     false,
		escrows:    make(map[string]EscrowResponse),
	}

	// Pre-seed default mock escrow for standard testing and demo
	s.RegisterEscrow(EscrowResponse{
		EscrowID:        "1",
		ContractID:      contractID,
		Status:          "funded",
		Amount:          "100.0000000",
		Payer:           "GBZXN7PIRZGNMHGA728KLMS729DNMC718290",
		Beneficiary:     "GD2C7N6B37L4Y3T5G6D7H8J9K0L1M2N3P4Q5R6S7",
		ProfileHash:     "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
		CreatedAtLedger: 5000,
	})

	return s
}

// SetAdminKey configures the authorization secret for administrative endpoints.
func (s *Server) SetAdminKey(key string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.adminKey = key
}

// SetLogger configures the structured logger used for request and error logs.
func (s *Server) SetLogger(logger *slog.Logger) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.logger = logger
}

func (s *Server) getLogger() *slog.Logger {
	s.mu.RLock()
	l := s.logger
	s.mu.RUnlock()
	if l != nil {
		return l
	}
	return slog.Default()
}

// SetPaused updates the processing pause state.
func (s *Server) SetPaused(paused bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.paused = paused
}

// IsPaused reports whether processing is currently paused.
func (s *Server) IsPaused() bool {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.paused
}

// RegisterEscrow registers an escrow record for query lookup.
func (s *Server) RegisterEscrow(escrow EscrowResponse) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.escrows[escrow.EscrowID] = escrow
}

// Handler returns the HTTP handler with all registered routes wrapped in request ID middleware.
func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("/health", s.handleHealth)
	mux.HandleFunc("/healthz", s.handleHealth)
	mux.HandleFunc("/status", s.handleStatus)
	mux.HandleFunc("/events", s.handleEvents)
	mux.HandleFunc("/admin/pause", s.handleAdminPause)
	mux.HandleFunc("/escrows/", s.handleEscrowByID)
	mux.HandleFunc("/openapi.json", s.handleOpenAPISpec)
	mux.HandleFunc("/swagger.json", s.handleOpenAPISpec)
	mux.HandleFunc("/", s.handleNotFound)
	return s.requestIDMiddleware(mux)
}

type statusRecorder struct {
	http.ResponseWriter
	status      int
	wroteHeader bool
}

func (r *statusRecorder) WriteHeader(statusCode int) {
	if !r.wroteHeader {
		r.status = statusCode
		r.wroteHeader = true
	}
	r.ResponseWriter.WriteHeader(statusCode)
}

func (r *statusRecorder) Write(p []byte) (int, error) {
	if !r.wroteHeader {
		r.wroteHeader = true
	}
	return r.ResponseWriter.Write(p)
}

func (r *statusRecorder) Unwrap() http.ResponseWriter {
	return r.ResponseWriter
}

func (s *Server) requestIDMiddleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		reqID := sanitizeRequestID(r.Header.Get(RequestIDHeader))
		if reqID == "" {
			reqID = generateRequestID()
		}

		w.Header().Set(RequestIDHeader, reqID)
		ctx := WithRequestID(r.Context(), reqID)
		rec := &statusRecorder{ResponseWriter: w, status: http.StatusOK}
		started := time.Now()

		next.ServeHTTP(rec, r.WithContext(ctx))

		s.getLogger().InfoContext(ctx, "HTTP request processed",
			"request_id", reqID,
			"method", r.Method,
			"path", r.URL.Path,
			"status", rec.status,
			"duration_ms", time.Since(started).Milliseconds(),
		)
	})
}

func sanitizeRequestID(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || len(trimmed) > 128 {
		return ""
	}
	for i := 0; i < len(trimmed); i++ {
		b := trimmed[i]
		if b < 0x21 || b > 0x7e {
			return ""
		}
	}
	return trimmed
}

func generateRequestID() string {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		seq := requestIDFallbackCounter.Add(1)
		return fmt.Sprintf("req-%d-%d", time.Now().UnixNano(), seq)
	}
	// Format as UUID v4.
	b[6] = (b[6] & 0x0f) | 0x40
	b[8] = (b[8] & 0x3f) | 0x80
	return fmt.Sprintf("%08x-%04x-%04x-%04x-%012x",
		b[0:4], b[4:6], b[6:8], b[8:10], b[10:16])
}

func (s *Server) writeJSONError(w http.ResponseWriter, r *http.Request, status int, code, errKey, message string) {
	w.Header().Set("Content-Type", "application/json")
	reqID := RequestIDFromContext(r.Context())
	if reqID == "" {
		reqID = w.Header().Get(RequestIDHeader)
	}

	s.getLogger().WarnContext(r.Context(), "HTTP API error response",
		"request_id", reqID,
		"error_code", code,
		"error", errKey,
		"message", message,
		"status", status,
		"method", r.Method,
		"path", r.URL.Path,
	)

	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(ErrorResponse{
		Code:      code,
		Error:     errKey,
		Message:   message,
		RequestID: reqID,
	})
}

func (s *Server) handleNotFound(w http.ResponseWriter, r *http.Request) {
	s.writeJSONError(w, r, http.StatusNotFound, ErrCodeNotFound, "not_found", "endpoint not found")
}

func (s *Server) checkAdminAuth(r *http.Request) bool {
	s.mu.RLock()
	expectedKey := s.adminKey
	s.mu.RUnlock()

	if expectedKey == "" {
		return false
	}

	// Check Authorization header (Bearer <token> or ApiKey <token>)
	authHeader := r.Header.Get("Authorization")
	if authHeader != "" {
		parts := strings.SplitN(authHeader, " ", 2)
		if len(parts) == 2 && (strings.EqualFold(parts[0], "bearer") || strings.EqualFold(parts[0], "apikey")) {
			provided := strings.TrimSpace(parts[1])
			if subtle.ConstantTimeCompare([]byte(provided), []byte(expectedKey)) == 1 {
				return true
			}
		}
	}

	// Check X-API-Key header
	if apiKey := r.Header.Get("X-API-Key"); apiKey != "" {
		provided := strings.TrimSpace(apiKey)
		if subtle.ConstantTimeCompare([]byte(provided), []byte(expectedKey)) == 1 {
			return true
		}
	}

	return false
}

func (s *Server) handleHealth(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		s.writeJSONError(w, r, http.StatusMethodNotAllowed, ErrCodeMethodNotAllowed, "method_not_allowed", "method not allowed")
		return
	}

	cursor := uint32(0)
	if s.relayStore != nil {
		cursor = s.relayStore.GetCursor()
	}

	resp := HealthResponse{
		Status:        "ok",
		ContractID:    s.contractID,
		CurrentCursor: cursor,
		UptimeSeconds: int64(time.Since(s.startedAt).Seconds()),
		Timestamp:     time.Now().Unix(),
	}

	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(resp)
}

func (s *Server) handleStatus(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		s.writeJSONError(w, r, http.StatusMethodNotAllowed, ErrCodeMethodNotAllowed, "method_not_allowed", "method not allowed")
		return
	}

	cursor := uint32(0)
	totalEvents := 0
	if s.relayStore != nil {
		cursor = s.relayStore.GetCursor()
		totalEvents = s.relayStore.Count()
	}

	paused := s.IsPaused()
	statusText := "running"
	if paused {
		statusText = "paused"
	}

	resp := StatusResponse{
		Status:        statusText,
		ContractID:    s.contractID,
		RPCURL:        s.rpcURL,
		CurrentCursor: cursor,
		Uptime:        time.Since(s.startedAt).Round(time.Second).String(),
		TotalEvents:   totalEvents,
		Paused:        paused,
	}

	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(resp)
}

func (s *Server) handleAdminPause(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		s.writeJSONError(w, r, http.StatusMethodNotAllowed, ErrCodeMethodNotAllowed, "method_not_allowed", "method not allowed")
		return
	}

	w.Header().Set("Content-Type", "application/json")

	if !s.checkAdminAuth(r) {
		s.writeJSONError(w, r, http.StatusUnauthorized, ErrCodeUnauthorized, "unauthorized", "missing or invalid admin API key")
		return
	}

	shouldPause := true
	if r.Body != nil && r.ContentLength != 0 {
		var req PauseRequest
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			if !errors.Is(err, io.EOF) {
				s.writeJSONError(w, r, http.StatusBadRequest, ErrCodeBadRequest, "bad_request", "invalid JSON request body")
				return
			}
		} else if req.Paused != nil {
			shouldPause = *req.Paused
		}
	}

	s.SetPaused(shouldPause)

	statusText := "paused"
	if !shouldPause {
		statusText = "running"
	}

	w.WriteHeader(http.StatusOK)
	_ = json.NewEncoder(w).Encode(PauseResponse{
		Status:    statusText,
		Paused:    shouldPause,
		Timestamp: time.Now().Unix(),
	})
}

func (s *Server) handleEscrowByID(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		s.writeJSONError(w, r, http.StatusMethodNotAllowed, ErrCodeMethodNotAllowed, "method_not_allowed", "method not allowed")
		return
	}

	w.Header().Set("Content-Type", "application/json")

	id := strings.TrimPrefix(r.URL.Path, "/escrows/")
	id = strings.TrimSpace(id)

	if id == "" || strings.Contains(id, "/") {
		s.writeJSONError(w, r, http.StatusBadRequest, ErrCodeBadRequest, "bad_request", "invalid escrow ID format")
		return
	}

	s.mu.RLock()
	escrow, exists := s.escrows[id]
	s.mu.RUnlock()

	if !exists {
		s.writeJSONError(w, r, http.StatusNotFound, ErrCodeNotFound, "not_found", "escrow not found")
		return
	}

	w.WriteHeader(http.StatusOK)
	_ = json.NewEncoder(w).Encode(escrow)
}

func (s *Server) handleEvents(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		s.writeJSONError(w, r, http.StatusMethodNotAllowed, ErrCodeMethodNotAllowed, "method_not_allowed", "method not allowed")
		return
	}

	// Parse query parameters with input validation
	status := r.URL.Query().Get("status")
	token := r.URL.Query().Get("token")
	payer := r.URL.Query().Get("payer")
	limitStr := r.URL.Query().Get("limit")
	offsetStr := r.URL.Query().Get("offset")

	var limit uint32 = 50 // default page size
	var offset uint32 = 0

	if limitStr != "" {
		var err error
		limit, err = parseUint32(limitStr, 50)
		if err != nil {
			limit = 50
		}
	}
	if offsetStr != "" {
		var err error
		offset, err = parseUint32(offsetStr, 0)
		if err != nil {
			offset = 0
		}
	}

	var events []store.EventRecord
	var total uint32 = 0
	var filteredState store.ProcessingState

	// Convert status string to ProcessingState enum
	if status != "" {
		switch status {
		case "observed":
			filteredState = store.StateObserved
		case "claimed":
			filteredState = store.StateClaimed
		case "processing":
			filteredState = store.StateProcessing
		case "completed":
			filteredState = store.StateCompleted
		case "failed":
			filteredState = store.StateFailed
		default:
			// Unknown status returns 400
			w.WriteHeader(http.StatusBadRequest)
			_ = json.NewEncoder(w).Encode(ErrorResponse{
				Error:   "bad_request",
				Message: fmt.Sprintf("invalid status %q, must be one of: observed, claimed, processing, completed, failed", status),
			})
			return
		}
	}

	if s.relayStore != nil {
		var err error
		if filteredState != "" {
			events, total = s.relayStore.ListByStatus(filteredState, limit, offset)
		} else if token != "" {
			events, total = s.relayStore.ListByToken(token, limit, offset)
		} else if payer != "" {
			events, total = s.relayStore.ListByPayer(payer, limit, offset)
		} else {
			events = s.relayStore.ListAll()
			total = uint32(len(events))
		}
	}

	w.Header().Set("Content-Type", "application/json")
	response := map[string]interface{}{
		"count":  total,
		"events": events,
	}
	_ = json.NewEncoder(w).Encode(response)
}

// parseUint32 parses a string to uint32 with a default value.
func parseUint32(s string, defaultVal uint32) (uint32, error) {
	var n uint32
	_, err := fmt.Sscanf(s, "%d", &n)
	if err != nil {
		return defaultVal, err
	}
	return n, nil
}

func (s *Server) handleOpenAPISpec(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		s.writeJSONError(w, r, http.StatusMethodNotAllowed, ErrCodeMethodNotAllowed, "method_not_allowed", "method not allowed")
		return
	}

	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(openAPISpec)
}
