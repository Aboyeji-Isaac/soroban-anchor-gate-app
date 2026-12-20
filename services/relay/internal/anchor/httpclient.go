package anchor

import (
	"net"
	"net/http"
	"time"
)

// Default HTTP transport tuning shared by every SEP anchor client. The values
// keep idle connections warm across sequential anchor calls so SEP-10, SEP-24
// and SEP-38 traffic reuses the same connection pool instead of opening a new
// TCP/TLS connection per request.
const (
	DefaultHTTPTimeout           = 15 * time.Second
	DefaultMaxIdleConns          = 100
	DefaultMaxIdleConnsPerHost   = 10
	DefaultIdleConnTimeout       = 90 * time.Second
	DefaultTLSHandshakeTimeout   = 10 * time.Second
	DefaultExpectContinueTimeout = 1 * time.Second
	DefaultDialTimeout           = 30 * time.Second
	DefaultKeepAlive             = 30 * time.Second
)

// sharedAnchorTransport is the single tuned transport reused by all anchor
// clients created through NewHTTPClient.
var sharedAnchorTransport = newAnchorTransport()

func newAnchorTransport() *http.Transport {
	return &http.Transport{
		Proxy: http.ProxyFromEnvironment,
		DialContext: (&net.Dialer{
			Timeout:   DefaultDialTimeout,
			KeepAlive: DefaultKeepAlive,
		}).DialContext,
		ForceAttemptHTTP2:     true,
		MaxIdleConns:          DefaultMaxIdleConns,
		MaxIdleConnsPerHost:   DefaultMaxIdleConnsPerHost,
		IdleConnTimeout:       DefaultIdleConnTimeout,
		TLSHandshakeTimeout:   DefaultTLSHandshakeTimeout,
		ExpectContinueTimeout: DefaultExpectContinueTimeout,
	}
}

// NewHTTPClient returns an *http.Client backed by the shared, tuned anchor
// transport. A non-positive timeout falls back to DefaultHTTPTimeout. Every
// client shares the same transport so SEP-10, SEP-24 and SEP-38 calls reuse a
// single connection pool.
func NewHTTPClient(timeout time.Duration) *http.Client {
	if timeout <= 0 {
		timeout = DefaultHTTPTimeout
	}
	return &http.Client{
		Timeout:   timeout,
		Transport: sharedAnchorTransport,
	}
}
