package anchor

import (
	"net/http"
	"testing"
	"time"
)

func TestNewHTTPClient_CustomTransportSettings(t *testing.T) {
	client := NewHTTPClient(20 * time.Second)
	if client.Timeout != 20*time.Second {
		t.Fatalf("expected timeout 20s, got %s", client.Timeout)
	}

	transport, ok := client.Transport.(*http.Transport)
	if !ok {
		t.Fatalf("expected *http.Transport, got %T", client.Transport)
	}
	if transport.MaxIdleConns != DefaultMaxIdleConns {
		t.Errorf("expected MaxIdleConns %d, got %d", DefaultMaxIdleConns, transport.MaxIdleConns)
	}
	if transport.MaxIdleConnsPerHost != DefaultMaxIdleConnsPerHost {
		t.Errorf("expected MaxIdleConnsPerHost %d, got %d", DefaultMaxIdleConnsPerHost, transport.MaxIdleConnsPerHost)
	}
	if transport.IdleConnTimeout != DefaultIdleConnTimeout {
		t.Errorf("expected IdleConnTimeout %s, got %s", DefaultIdleConnTimeout, transport.IdleConnTimeout)
	}
	if transport.TLSHandshakeTimeout != DefaultTLSHandshakeTimeout {
		t.Errorf("expected TLSHandshakeTimeout %s, got %s", DefaultTLSHandshakeTimeout, transport.TLSHandshakeTimeout)
	}
	if transport.MaxIdleConnsPerHost <= 0 || transport.MaxIdleConns <= 0 {
		t.Errorf("transport connection pool limits must be positive: %+v", transport)
	}
}

func TestNewHTTPClient_SharesTransportAcrossClients(t *testing.T) {
	sep10 := NewHTTPClient(15 * time.Second)
	sep24 := NewHTTPClient(20 * time.Second)
	sep38 := NewHTTPClient(sep38DefaultTimeout)

	if sep10.Transport != sep24.Transport || sep24.Transport != sep38.Transport {
		t.Fatal("expected SEP clients to share a single HTTP transport connection pool")
	}
	if sep10.Timeout <= 0 || sep24.Timeout <= 0 || sep38.Timeout <= 0 {
		t.Fatal("expected positive client timeouts")
	}
}

func TestNewHTTPClient_DefaultTimeout(t *testing.T) {
	for _, timeout := range []time.Duration{0, -time.Second} {
		client := NewHTTPClient(timeout)
		if client.Timeout != DefaultHTTPTimeout {
			t.Errorf("timeout %s: expected default %s, got %s", timeout, DefaultHTTPTimeout, client.Timeout)
		}
	}
}

func TestAnchorClientsUseSharedTransport(t *testing.T) {
	sep10 := NewSEP10Client("https://anchor.test/auth", "GKEY", "GCLIENT", nil, nil)
	if sep10.httpClient.Transport != sharedAnchorTransport {
		t.Error("SEP-10 client does not use the shared HTTP transport")
	}

	sep24, err := NewSEP24Client(SEP24Config{TransferServer: "https://anchor.test"})
	if err != nil {
		t.Fatalf("NewSEP24Client error: %v", err)
	}
	if sep24.httpClient.Transport != sharedAnchorTransport {
		t.Error("SEP-24 client does not use the shared HTTP transport")
	}

	sep38, err := NewSEP38Client(SEP38Config{QuoteServer: "https://anchor.test"})
	if err != nil {
		t.Fatalf("NewSEP38Client error: %v", err)
	}
	if sep38.httpClient.Transport != sharedAnchorTransport {
		t.Error("SEP-38 client does not use the shared HTTP transport")
	}

	if sep10.httpClient.Transport != sep24.httpClient.Transport || sep24.httpClient.Transport != sep38.httpClient.Transport {
		t.Fatal("expected all SEP clients to share the same transport")
	}
}

func BenchmarkNewHTTPClient(b *testing.B) {
	for i := 0; i < b.N; i++ {
		client := NewHTTPClient(15 * time.Second)
		if client.Transport == nil {
			b.Fatal("missing transport")
		}
	}
}
