package sep10

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func makeTestJWT(exp int64) string {
	header := base64.RawURLEncoding.EncodeToString([]byte(`{"alg":"HS256","typ":"JWT"}`))
	payloadJSON, _ := json.Marshal(map[string]interface{}{"sub": "test-account", "exp": exp})
	payload := base64.RawURLEncoding.EncodeToString(payloadJSON)
	return header + "." + payload + ".signature"
}

func TestSEP10_SuccessfulHandshake(t *testing.T) {
	mockChallengeXDR := "AAAAAGNoYWxsZW5nZV94ZHJfc2FtcGxl"
	mockSignedXDR := "AAAAAHNpZ25lZF9jaGFsbGVuZ2VfeGRy"
	expectedJWT := "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.testpayload.signature"

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			account := r.URL.Query().Get("account")
			if account != "GCHIAK3LLDWJ5N4Z4TH6GHCH2LQX5SUL2WEU42I324CFXGDUWXMNNSDZ" {
				http.Error(w, `{"error":"invalid account"}`, http.StatusBadRequest)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			json.NewEncoder(w).Encode(ChallengeResponse{
				Transaction: mockChallengeXDR,
			})
			return
		}

		if r.Method == http.MethodPost {
			var req map[string]string
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				http.Error(w, `{"error":"malformed body"}`, http.StatusBadRequest)
				return
			}
			if req["transaction"] != mockSignedXDR {
				http.Error(w, `{"error":"invalid signature"}`, http.StatusForbidden)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			json.NewEncoder(w).Encode(TokenResponse{
				Token: expectedJWT,
			})
			return
		}

		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
	}))
	defer server.Close()

	signer := func(challengeXDR string) (string, error) {
		if challengeXDR != mockChallengeXDR {
			t.Fatalf("unexpected challenge XDR received by signer: %s", challengeXDR)
		}
		return mockSignedXDR, nil
	}

	client := NewAuthClient(
		server.URL,
		"GCHIAK3LLDWJ5N4Z4TH6GHCH2LQX5SUL2WEU42I324CFXGDUWXMNNSDZ",
		signer,
		server.Client(),
	)

	ctx := context.Background()

	// 1. Initial authentication
	token, err := client.Authenticate(ctx)
	if err != nil {
		t.Fatalf("expected successful authentication, got: %v", err)
	}
	if token != expectedJWT {
		t.Fatalf("expected token %s, got %s", expectedJWT, token)
	}

	// 2. Cached token retrieval
	cachedToken, err := client.GetValidToken(ctx)
	if err != nil {
		t.Fatalf("expected valid cached token, got: %v", err)
	}
	if cachedToken != expectedJWT {
		t.Fatalf("expected cached token %s, got %s", expectedJWT, cachedToken)
	}
}

func TestSEP10_ChallengeRequestError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Error(w, `{"error":"account not found on ledger"}`, http.StatusNotFound)
	}))
	defer server.Close()

	client := NewAuthClient(
		server.URL,
		"GUNKNOWNACCOUNT",
		func(string) (string, error) { return "signed", nil },
		server.Client(),
	)

	_, err := client.Authenticate(context.Background())
	if err == nil {
		t.Fatal("expected error from failed challenge request, got nil")
	}
}

func TestSEP10_TokenExchangeRejected(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			json.NewEncoder(w).Encode(ChallengeResponse{
				Transaction: "mock_challenge",
			})
			return
		}
		http.Error(w, `{"error":"invalid challenge signature"}`, http.StatusForbidden)
	}))
	defer server.Close()

	client := NewAuthClient(
		server.URL,
		"GTESTACCOUNT",
		func(string) (string, error) { return "bad_signature", nil },
		server.Client(),
	)

	_, err := client.Authenticate(context.Background())
	if err == nil {
		t.Fatal("expected error from rejected token exchange, got nil")
	}
}

func TestParseJWTExpiry_SafeParsing(t *testing.T) {
	now := time.Now().Truncate(time.Second)
	expected := now.Add(10 * time.Minute).Unix()
	token := makeTestJWT(expected)

	got, ok := parseJWTExpiry(token)
	if !ok {
		t.Fatal("expected valid exp claim to parse")
	}
	if got.Unix() != expected {
		t.Fatalf("expected exp %d, got %d", expected, got.Unix())
	}

	invalidTokens := []string{
		"",
		"not-a-jwt",
		"only.two",
		"a.b.c.d",
		"header.!!!invalid-base64!!!.sig",
		"header." + base64.RawURLEncoding.EncodeToString([]byte(`{"sub":"x"}`)) + ".sig",
		"header." + base64.RawURLEncoding.EncodeToString([]byte(`{"exp":"not-a-number"}`)) + ".sig",
		"header." + base64.RawURLEncoding.EncodeToString([]byte(`{"exp":-5}`)) + ".sig",
	}
	for _, tok := range invalidTokens {
		if _, ok := parseJWTExpiry(tok); ok {
			t.Fatalf("expected token %q to be rejected", tok)
		}
	}
}

func TestSEP10_SubmitSignedChallengeCachesJWTAutomaticExpiry(t *testing.T) {
	expectedExp := time.Now().Add(15 * time.Minute).Truncate(time.Second).Unix()
	token := makeTestJWT(expectedExp)

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			_ = json.NewEncoder(w).Encode(ChallengeResponse{Transaction: "challenge"})
			return
		}
		_ = json.NewEncoder(w).Encode(TokenResponse{Token: token})
	}))
	defer server.Close()

	client := NewAuthClient(server.URL, "GTESTACCOUNT", func(string) (string, error) { return "signed", nil }, server.Client())
	if _, err := client.Authenticate(context.Background()); err != nil {
		t.Fatalf("unexpected error: %v", err)
	}

	client.mu.RLock()
	gotExpiry := client.expiresAt
	client.mu.RUnlock()
	if gotExpiry.Unix() != expectedExp {
		t.Fatalf("expected cached expiry %d from JWT exp claim, got %d", expectedExp, gotExpiry.Unix())
	}
}

func TestSEP10_CachedTokenReusedWithoutReauth(t *testing.T) {
	token := makeTestJWT(time.Now().Add(10 * time.Minute).Unix())
	var handshakes atomic.Int32

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			handshakes.Add(1)
			_ = json.NewEncoder(w).Encode(ChallengeResponse{Transaction: "challenge"})
			return
		}
		_ = json.NewEncoder(w).Encode(TokenResponse{Token: token})
	}))
	defer server.Close()

	client := NewAuthClient(server.URL, "GTESTACCOUNT", func(string) (string, error) { return "signed", nil }, server.Client())
	ctx := context.Background()

	first, err := client.GetValidToken(ctx)
	if err != nil {
		t.Fatalf("initial GetValidToken failed: %v", err)
	}
	for i := 0; i < 5; i++ {
		got, err := client.GetValidToken(ctx)
		if err != nil {
			t.Fatalf("cached GetValidToken failed: %v", err)
		}
		if got != first {
			t.Fatalf("expected cached token %q, got %q", first, got)
		}
	}
	if got := handshakes.Load(); got != 1 {
		t.Fatalf("expected exactly 1 handshake for cached reuse, got %d", got)
	}
}

func TestSEP10_AutoRefreshWithinSixtySecondMargin(t *testing.T) {
	expiringToken := makeTestJWT(time.Now().Add(30 * time.Second).Unix())
	freshToken := makeTestJWT(time.Now().Add(10 * time.Minute).Unix())
	var handshakes atomic.Int32

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			handshakes.Add(1)
			_ = json.NewEncoder(w).Encode(ChallengeResponse{Transaction: "challenge"})
			return
		}
		if handshakes.Load() == 1 {
			_ = json.NewEncoder(w).Encode(TokenResponse{Token: expiringToken})
			return
		}
		_ = json.NewEncoder(w).Encode(TokenResponse{Token: freshToken})
	}))
	defer server.Close()

	client := NewAuthClient(server.URL, "GTESTACCOUNT", func(string) (string, error) { return "signed", nil }, server.Client())
	ctx := context.Background()

	// First call caches a token that expires inside the 60s proactive margin.
	tok1, err := client.GetValidToken(ctx)
	if err != nil {
		t.Fatalf("first GetValidToken failed: %v", err)
	}
	if tok1 != expiringToken {
		t.Fatalf("expected first token to be the near-expiry token")
	}

	// Next call must proactively refresh instead of returning the near-expiry token.
	tok2, err := client.GetValidToken(ctx)
	if err != nil {
		t.Fatalf("second GetValidToken failed: %v", err)
	}
	if tok2 != freshToken {
		t.Fatalf("expected proactive refresh to return fresh token, got %q", tok2)
	}
	if got := handshakes.Load(); got != 2 {
		t.Fatalf("expected 2 handshakes (initial + refresh), got %d", got)
	}
}

func TestSEP10_ConcurrentRefreshSingleFlight(t *testing.T) {
	var handshakes atomic.Int32
	token := makeTestJWT(time.Now().Add(10 * time.Minute).Unix())

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			handshakes.Add(1)
			// Widen the race window so concurrent callers overlap.
			time.Sleep(25 * time.Millisecond)
			_ = json.NewEncoder(w).Encode(ChallengeResponse{Transaction: "challenge"})
			return
		}
		_ = json.NewEncoder(w).Encode(TokenResponse{Token: token})
	}))
	defer server.Close()

	client := NewAuthClient(server.URL, "GTESTACCOUNT", func(string) (string, error) { return "signed", nil }, server.Client())
	// Simulate an expired cache so every goroutine attempts a refresh.
	client.jwtToken = "expired"
	client.expiresAt = time.Now().Add(-time.Minute)

	const callers = 16
	var wg sync.WaitGroup
	errs := make(chan error, callers)
	tokens := make(chan string, callers)
	for i := 0; i < callers; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			tok, err := client.GetValidToken(context.Background())
			if err != nil {
				errs <- err
				return
			}
			tokens <- tok
		}()
	}
	wg.Wait()
	close(errs)
	close(tokens)

	for err := range errs {
		t.Fatalf("unexpected error from concurrent refresh: %v", err)
	}
	if got := handshakes.Load(); got != 1 {
		t.Fatalf("expected single-flight refresh with 1 handshake, got %d", got)
	}
	for tok := range tokens {
		if tok != token {
			t.Fatalf("expected token %q, got %q", token, tok)
		}
	}
}

func TestSEP10_ExpiredTokenTriggersReauth(t *testing.T) {
	callCount := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		callCount++
		if r.Method == http.MethodGet {
			json.NewEncoder(w).Encode(ChallengeResponse{
				Transaction: "mock_challenge",
			})
			return
		}
		json.NewEncoder(w).Encode(TokenResponse{
			Token: "new_jwt_token",
		})
	}))
	defer server.Close()

	client := NewAuthClient(
		server.URL,
		"GTESTACCOUNT",
		func(string) (string, error) { return "mock_signed", nil },
		server.Client(),
	)

	// Simulate expired token in cache
	client.jwtToken = "old_expired_token"
	client.expiresAt = time.Now().Add(-10 * time.Minute)

	token, err := client.GetValidToken(context.Background())
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if token != "new_jwt_token" {
		t.Fatalf("expected new token, got: %s", token)
	}
	if callCount < 2 {
		t.Fatalf("expected re-authentication HTTP calls, got count %d", callCount)
	}
}
