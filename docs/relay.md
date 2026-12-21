# Go Relay Operator Runbook: Keeper, Dual-RPC Quorum, and DLQ Replay

## Overview

The Go Relay service (`services/relay`) monitors the Soroban blockchain for smart contract events emitted by the `SorobanAnchor Gate` contract and bridges off-chain anchor banking infrastructure. The daemon entry point is `services/relay/cmd/relay/main.go`; it polls Soroban RPC `getEvents` for `disbursed` events, records them in an idempotency store and a transactional outbox, and serves an HTTP monitoring API plus Prometheus metrics.

> **Read this first — wired daemon vs. library components.** Several components named in this runbook exist as tested library packages but are **not started by `cmd/relay/main.go`** today: the dual-RPC quorum client (`internal/rpc`), the keeper (`internal/keeper`), the WebSocket hub (`internal/ws`), the webhook dispatcher with its dead-letter queue (`internal/webhook`), the multi-tenant anchor registry (`internal/anchor`), and the SEP-38 quote cache (`internal/cache`). Setting environment variables for them has no effect on the shipped daemon until code wires them in. Each section below states plainly whether it describes the running daemon or a library component, so operators do not rely on behaviour that is not live.

## Key Features

1. **RPC Event Poller**: Queries `getEvents` on Soroban RPC at regular intervals (4s ticker, hard-coded in `internal/listener/subscriber.go`).
2. **Typed Event Decoder**: Decodes `disbursed` events, extracting `escrow_id`, `payout_amount` (using `math/big.Int` to prevent integer truncation across the full `i128` numeric domain), `profile_hash_hex`, and `contract_id`.
3. **Durable File Store & Idempotency**: Thread-safe durable file store (`DurableFileStore`) persisting event states (`observed` → `claimed` → `processing` → `completed` / `failed`) to disk across daemon restarts and crashes.
4. **Ledger Cursor Persistence**: Tracks the latest processed ledger sequence number on disk, ensuring the daemon resumes without skipping or re-reading ledger windows.
5. **Graceful Shutdown**: Intercepts `os.Interrupt` and `SIGTERM` signals for clean lifecycle termination.
6. **Multi-Tenant Anchor Registry** (library): One daemon can serve several independent anchors, each with its own endpoint set and credentials.
7. **SEP-38 Quote Cache** (library): Active anchor quotes are cached in Redis with TTLs that mirror the quote lifetime.
8. **Chaos-Tested Resilience**: Network partitions, RPC 503 storms, corrupted event streams and anchor outages are covered by an end-to-end fault injection suite.

## Configuration

All variables below are read in `services/relay/cmd/relay/main.go` unless another file is named. Nothing is strictly required to start the daemon: every variable has a fallback, so a bare `go run ./cmd/relay` starts against testnet defaults. Set the contract ID, RPC URL, store path, and (for durable outbox state) `DATABASE_URL` explicitly in any real deployment.

| Variable | Required | Default | Description |
|---|---|---|---|
| `SOROBAN_CONTRACT_ID` | No | `CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT` | Deployed Soroban escrow contract ID |
| `SOROBAN_RPC_URL` | No | `https://soroban-testnet.stellar.org` | Soroban RPC endpoint URL (single endpoint; see dual-RPC section) |
| `PORT` | No | `8080` | HTTP API / metrics listen port |
| `START_LEDGER` | No | `0` | Starting ledger for the event query window. A cursor `<= 1` is initialised from the live network tip on startup (`internal/listener/subscriber.go`). Unparseable values are ignored |
| `STORE_PATH` | No | `data/relay_store.json` | Durable file path for event state and cursor persistence. `:memory:` selects the in-memory store. If the durable store fails to initialise, the daemon logs an error and falls back to memory |
| `DATABASE_URL` | No | `""` | PostgreSQL DSN for the transactional outbox. When set, pending migrations run on boot (30s timeout) and a migration failure exits the process. When unset, the outbox is in-memory and is lost on restart. Required for the `migrate` subcommands |
| `OUTBOX_BATCH_SIZE` | No | `10` | Outbox events fetched per worker poll. Non-positive or unparseable values keep the default |
| `ADMIN_API_KEY` | No | `""` | Bearer/`X-API-Key` secret for `POST /admin/pause`, read in `internal/api/server.go`. Unset means admin endpoints fail closed (always `401`) |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | No | `""` | OTLP/HTTP trace export endpoint. Unset disables trace export; a bad endpoint logs an error and the daemon continues without it |
| `RELAY_VERSION` | No | `""` | Reported as the OpenTelemetry service version |
| `RELAY_ENVIRONMENT` | No | `""` | Reported as the OpenTelemetry environment |
| `ANCHOR_DOMAIN` | No | `""` | Anchor domain for the SEP-10 client. Setting this or `ANCHOR_AUTH_ENDPOINT` initialises the SEP-10 client at startup |
| `ANCHOR_AUTH_ENDPOINT` | No | `""` | SEP-10 web-auth endpoint. When empty but `ANCHOR_DOMAIN` is set, it is discovered from the anchor's `stellar.toml` |
| `RELAY_SIGNER_KEY` | No | `""` | Hex-encoded Ed25519 private key or seed for the SEP-10 client (also the default env var read by `internal/signer`). Only consulted when the SEP-10 client is initialised; missing or unparseable keys fall back to an ephemeral key with an error log |
| `RELAY_CLIENT_ACCOUNT` | No | `GCHIAK3LLDWJ5N4Z4TH6GHCH2LQX5SUL2WEU42I324CFXGDUWXMNNSDZ` | Client account presented to the anchor during SEP-10 auth |
| `ANCHOR_SIGNING_KEY` | No | `""` | Anchor signing key passed to the SEP-10 client for challenge verification |

### Variables that do not exist (do not set them expecting an effect)

These names appear in the issue text, older docs, `docker-compose.yml`, the relay `Dockerfile`, or the root `.env.example`, but no relay code reads them:

| Variable | Where it appears | Reality |
|---|---|---|
| `PRIMARY_RPC_URL` | Issue #342 | Not read anywhere. The quorum client takes URLs as constructor arguments (see below) |
| `SECONDARY_RPC_URL` | Issue #342 | Not read anywhere |
| Keeper interval (any name) | Issue #342 | No env var. The keeper cycle interval is a constructor option, default `30s` |
| `CONTRACT_ID` | `docker-compose.yml`, `services/relay/Dockerfile` | Ignored by the relay; it reads `SOROBAN_CONTRACT_ID`. Overriding `CONTRACT_ID` in compose does **not** change the contract the relay watches |
| `POLL_INTERVAL_SECONDS` | `docker-compose.yml`, `services/relay/Dockerfile` | Ignored. The listener poll interval is hard-coded to `4s` |
| `RELAY_STORE_PATH` | Older revision of this doc | Renamed; the code reads `STORE_PATH` |
| `ANCHOR_REGISTRY_FILE` | Older revision of this doc | Not read. The registry is loaded from a path passed in code |
| `REDIS_ADDRS` | Older revision of this doc | Not read. Redis addresses are passed to the cache constructors in code |
| `RELAY_SIGNER_SECRET`, `TARGET_ANCHOR_DOMAIN` | Root `.env.example` | Not read by the relay. Use `RELAY_SIGNER_KEY` and `ANCHOR_DOMAIN` |

## Startup

Run from source (Go version per `services/relay/go.mod`):

```bash
cd services/relay
SOROBAN_RPC_URL=https://soroban-testnet.stellar.org \
SOROBAN_CONTRACT_ID=CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT \
STORE_PATH=data/relay_store.json \
PORT=8080 \
go run ./cmd/relay
```

Or build the binary the same way the `Dockerfile` does:

```bash
cd services/relay
go build -trimpath -o relay ./cmd/relay/main.go
./relay
```

Docker Compose from the repo root builds `services/relay/Dockerfile` and persists the store in the `relay_data` volume at `/data/events.json`:

```bash
docker compose up -d relay
```

Note that `docker-compose.yml` as shipped does **not** publish the relay's HTTP port, and it passes the ignored `CONTRACT_ID` / `POLL_INTERVAL_SECONDS` variables noted above. To reach `/health` from the host you must publish port `8080` yourself (for example with a compose override); inside the distroless container there is no shell or `curl`, which is why the image healthcheck uses the binary's own subcommand.

### Subcommands

```bash
./relay healthcheck        # GET http://127.0.0.1:$PORT/health (default 8080); exit 1 on failure
./relay migrate up         # apply pending PostgreSQL migrations (requires DATABASE_URL)
./relay migrate down       # roll back the latest migration (requires DATABASE_URL)
./relay migrate version    # log current migration version and dirty flag
```

On `SIGINT`/`SIGTERM` the daemon shuts the HTTP server down with a 5s grace period and flushes the tracer. On startup it logs `rpc_url`, `contract_id`, `start_ledger` (the persisted cursor), `store_path`, and `api_port` as JSON — check that line first when verifying configuration took effect.

## HTTP Endpoints

Routes are registered in `internal/api/server.go`, plus `/metrics` in `cmd/relay/main.go`. All are served on `PORT` (default `8080`). Examples assume the daemon is reachable at `localhost:8080`.

| Method | Path | Description |
|---|---|---|
| `GET` | `/health`, `/healthz` | Liveness: `status`, `contract_id`, `current_cursor`, `uptime_seconds`, `timestamp` |
| `GET` | `/status` | `status` (`running`/`paused`), `contract_id`, `rpc_url`, `current_cursor`, `uptime`, `total_events`, `paused` |
| `GET` | `/escrows/{id}` | One escrow record from the API server's in-memory registry (see caveat below) |
| `GET` | `/events` | `{count, events}` snapshot of idempotency-store event records |
| `GET` | `/metrics` | Prometheus exposition (see Metrics) |
| `GET` | `/openapi.json`, `/swagger.json` | Embedded OpenAPI document |
| `POST` | `/admin/pause` | Pause/resume flag; requires `ADMIN_API_KEY` via `Authorization: Bearer <key>`, `Authorization: ApiKey <key>`, or `X-API-Key: <key>` |

```bash
curl -s http://localhost:8080/health
curl -s http://localhost:8080/status
curl -s http://localhost:8080/escrows/1
curl -s http://localhost:8080/events
curl -s http://localhost:8080/metrics | grep -E '^(escrow_events_total|rpc_errors_total)'
curl -s -X POST http://localhost:8080/admin/pause \
  -H "Authorization: Bearer $ADMIN_API_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"paused": true}'
```

Caveats operators must know:

- **There is no `GET /escrows` list endpoint.** Only `/escrows/{id}` is registered; a bare `/escrows` returns `404` with the standard error body (`code`, `error`, `message`, `request_id`). The sample above therefore queries a single escrow.
- **`/escrows/{id}` is not backed by chain or store state.** It serves an in-memory map that `NewServer` pre-seeds with one demo escrow (`id` `1`, status `funded`); nothing in `main.go` registers real escrows into it. Treat it as a demo/stub surface, not an authoritative escrow lookup. Use `/events` and `/status` for live daemon state.
- Wrong methods return `405`; unknown paths return `404`. Every response carries an `X-Request-ID` header (echoed if the client sent a valid one).
- `/admin/pause` only flips the `paused` flag reported by `/status`; it does not stop the listener or outbox worker in the current wiring.

## Metrics

Prometheus collectors are defined in `internal/telemetry/metrics.go` and exposed at `GET /metrics` on the same port as the API. Go runtime and process collectors are registered alongside the relay metrics.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `escrow_events_total` | Counter | `status` | Escrow events processed by outcome. The daemon records `received`, `completed`, `failed`; the keeper library records `claim_refund_success` |
| `rpc_errors_total` | Counter | `method` | Soroban RPC failures by method (`getEvents`, `getLatestLedger` from the listener; `keeper_cycle_failure`, `keeper_claim_refund_failure` from the keeper library) |
| `anchor_requests_total` | Counter | `anchor`, `operation`, `status` | Anchor HTTP requests; recorded by the SEP-24/SEP-38 clients (`sep24_*`, `sep38_*` operations), which the daemon does not currently drive |
| `ledger_processing_duration_seconds` | Histogram | `result` (`success`/`error`) | Time to process one received event in the daemon's event loop |
| `anchor_payout_latency_seconds` | Histogram | `anchor` | SEP-24 payout latency; recorded by the SEP-24 client library |

Empty label values are normalised to `unknown`. Because counters only appear after their first increment, a freshly started daemon may not list every series until traffic flows.

## Dual-RPC Quorum and Failover (library, not wired into the daemon)

`internal/rpc/rpc_quorum.go` provides `RPCQuorumClient`, constructed in code — there are no `PRIMARY_RPC_URL` / `SECONDARY_RPC_URL` environment variables:

```go
client := rpc.NewRPCQuorumClient(primaryURL, secondaryURL, logger)
active := client.Failover(ctx)          // probe both endpoints, pick the active URL
events, latest, err := client.GetEvents(ctx, startLedger, filters)
latest, err := client.GetLatestLedger(ctx)
url := client.URL()                     // currently active endpoint
```

Behaviour, exactly as implemented (10s HTTP client timeout):

- The client starts on the primary URL. `GetEvents` / `GetLatestLedger` always use the currently active URL; they do **not** fail over on their own — failover only happens when a caller invokes `Failover(ctx)`.
- `Failover` probes `getLatestLedger` on both endpoints and then:
  - primary probe errors → switch to secondary;
  - secondary probe errors (primary OK) → stay/switch to primary;
  - both OK, `diff = primaryLedger - secondaryLedger`:
    - `diff > 5` → switch to **secondary** (the code logs "Secondary RPC lagging behind primary" yet still selects the secondary; this is asserted by `TestRPCQuorumClient_Failover_DiffExceedsThreshold`, so treat the >5 branch as current intended behaviour and verify before relying on it);
    - `0 < diff <= 5` → primary;
    - `diff <= 0` (secondary at or ahead of primary) → secondary.
- HTTP status `>= 400` and JSON-RPC `error` payloads count as probe failures.

The shipped daemon does not use this client: `main.go` passes the single `SOROBAN_RPC_URL` to the listener and API server. The daemon's actual RPC resilience is the listener's reconnect state machine (`internal/listener/reconnect.go`): on a `getEvents` failure it backs off exponentially (initial `1s`, capped at `60s`, with jitter), probes `getLatestLedger`, backfills missed ledgers from the persisted cursor, then resumes polling. If the stored cursor falls outside the RPC node's retention window, it fast-forwards to the oldest retained ledger (or the network tip) and logs a warning — events in the skipped window are not recovered.

## Keeper Loop (library, not wired into the daemon)

`internal/keeper/keeper.go` implements an autonomous keeper that periodically scans the idempotency store for expired, still-`observed` funded escrows and submits `claim_refund` transactions. `cmd/relay/main.go` never constructs it, and there is no keeper interval environment variable. Embedding code configures it via options:

```go
k := keeper.NewKeeper(rpcURL, contractID, eventStore, signer,
    keeper.WithCycleInterval(30*time.Second), // default 30s
    keeper.WithMaxSubmissionsPerCycle(5),     // default 5
)
k.Start(ctx) // ticker loop; first cycle runs after one interval, not immediately
```

- **Interval**: `cycleInterval`, default `30s`, set only via `WithCycleInterval`. There is no flag or env var.
- **Cycle**: list store events → keep `observed` events whose decoded payload is a funded escrow with `unlock_time` in the past → submit up to `maxSubmissionsPerCycle` (default `5`) `claim_refund` transactions (10s RPC timeout), claiming each event for processing after submission.
- **Payloads**: the keeper decodes escrow metadata from the event ID itself, either JSON (`escrow_id`, `unlock_time`, `profile_hash_hex`, `payout_amount`, `status`) or the delimited form `funded:<escrow_id>:<unlock_time>:<profile_hash_hex>:<payout_amount>`. Events that do not parse as funded escrows are skipped at debug level. Note the daemon's listener stores plain Soroban event IDs, so a keeper sharing the daemon's store would skip those records; use `keeper.StoreObservedEscrow` to seed keeper-readable records.
- **Observability**: cycle failures increment `rpc_errors_total{method="keeper_cycle_failure"}`, failed refunds `rpc_errors_total{method="keeper_claim_refund_failure"}`, successes `escrow_events_total{status="claim_refund_success"}`; each cycle logs found/success/failure counts.

## WebSocket Endpoints (library, not wired into the daemon)

`internal/ws` provides a `Hub` whose `ServeHTTP` upgrades requests to WebSocket connections, but `main.go` does not mount it on any path — the running daemon exposes **no WebSocket endpoint**. Embedding code mounts the hub itself, for example `mux.Handle("/ws", hub)` with `go hub.Run(ctx)`; the path is whatever the embedder chooses, so there is no canonical `ws://` URL to document for the shipped binary.

Protocol once mounted (`internal/ws/hub.go`, `internal/ws/client.go`):

- Subscribe per escrow by sending JSON `{"action":"subscribe","channel":"subscribe:escrow:<id>"}` or the raw string `subscribe:escrow:<id>`; unsubscribe with the matching `unsubscribe` forms.
- Updates are JSON `EscrowUpdate` objects (`escrow_id`, `event_id`, `status`, `payout_amount`, `profile_hash_hex`, `timestamp`) broadcast to the `subscribe:escrow:<id>` channel via `Hub.BroadcastEscrowUpdate`.
- Server pings every 54s and drops connections that do not pong within 60s; inbound messages are capped at 512 bytes; slow consumers whose 64-message buffer fills are disconnected. Origin checking currently allows all origins.

## Dead-Letter Handling and Replay

There are two distinct failure sinks. Neither has a built-in replay command, endpoint, or CLI verb today; the procedures below are the honest operator paths.

### Webhook DLQ (library)

`internal/webhook/webhook.go`'s `Dispatcher` delivers HMAC-SHA256-signed payloads (`X-Soroban-Signature: sha256=<hex>`) to registered subscribers with exponential backoff: `DefaultMaxAttempts = 6` (1 try + 5 retries), base delay `1m`, capped at `16m`. After the final failure the delivery is appended to an **in-memory** dead-letter slice as a `DeadLetterEntry{Record, Payload, FailedAt}` with status `dead_lettered`, and an optional `OnDeadLetter` handler is invoked.

- Inspect: `dispatcher.DeadLetter()` returns a snapshot; there is no HTTP or CLI view.
- Replay: no replay API exists. The embedding process must read the entry, fix the subscriber, and re-deliver by calling `Deliver(ctx, event)` again with a reconstructed `webhook.Event` (the stored `Payload` is the exact JSON that was signed). Register an `OnDeadLetter` handler that persists entries if you need them to survive a restart — the slice itself is lost when the process exits.
- The daemon does not construct a `Dispatcher`, so no webhook DLQ accumulates in the shipped binary.

### Outbox failures (daemon)

The daemon's outbox worker (`internal/worker/outbox_worker.go`) polls every `500ms` (hard-coded), takes a PostgreSQL advisory lock (`737475`) so replicas do not collide, and processes batches of `OUTBOX_BATCH_SIZE` (default `10`). A handler error increments `retry_count` and returns the event to `pending`; when `retry_count` reaches `max_retries` (default `5` at insert time) the event is parked as `failed` with `last_error` recorded (`internal/store/outbox.go`). `FetchPendingBatch` only returns `pending`/`failed` rows with `retry_count < max_retries`, so a parked `failed` event is never retried automatically. Note the worker's configured `MaxRetries` is not consulted during processing — the per-row `max_retries` governs — and the daemon's current handler only logs and returns success, so parked failures indicate a future/embedded handler rather than the stock binary.

Manual replay against PostgreSQL (only when `DATABASE_URL` is set; the in-memory outbox cannot be replayed and does not survive restart):

```sql
-- 1. Inspect parked events first.
SELECT event_id, event_type, retry_count, max_retries, last_error, updated_at
FROM outbox_events
WHERE status = 'failed'
ORDER BY updated_at;

-- 2. After fixing the root cause and confirming the downstream handler is
--    idempotent for this event_id, requeue one event at a time.
UPDATE outbox_events
SET status = 'pending', retry_count = 0, last_error = NULL, updated_at = NOW()
WHERE event_id = '<event-id>' AND status = 'failed';
```

The worker picks the requeued row up on its next poll (within ~500ms, subject to the advisory lock). Requeueing is a manual database intervention, not a supported relay command: do it one event at a time, keep the `last_error` text for the incident record before clearing it, and never reset `completed` rows.

## Troubleshooting

| Symptom | Likely cause and check |
|---|---|
| Relay watches the wrong contract under Compose | Compose passes `CONTRACT_ID`, which the relay ignores. Set `SOROBAN_CONTRACT_ID` and confirm `contract_id` in the startup log line and `/status` |
| Changing `POLL_INTERVAL_SECONDS`, `PRIMARY_RPC_URL`, or `SECONDARY_RPC_URL` does nothing | None of these are read. Poll interval is hard-coded `4s`; the daemon uses the single `SOROBAN_RPC_URL` |
| `curl localhost:8080/health` refused under Compose | `docker-compose.yml` does not publish the relay port. Publish `8080` via an override, or use `./relay healthcheck` inside the container |
| `GET /escrows` returns `404` | Expected: only `/escrows/{id}` exists, and it serves a seeded in-memory demo record, not live state |
| `POST /admin/pause` always `401` | `ADMIN_API_KEY` is unset (fail-closed) or the header does not match. Use `Authorization: Bearer <key>` or `X-API-Key: <key>` |
| Cursor jumps forward after downtime | The stored cursor fell outside the RPC retention window and was fast-forwarded; check for the "outside RPC node retention window" warning. Skipped-window events are not backfilled |
| Repeated reconnect/backoff logs | RPC endpoint failing `getEvents`/`getLatestLedger`. Backoff caps at `60s`; verify `SOROBAN_RPC_URL` reachability and watch `rpc_errors_total` |
| Daemon exits during boot with a migration error | `DATABASE_URL` is set but migrations failed. Run `./relay migrate version` and `./relay migrate up` manually to see the error; unset `DATABASE_URL` only if losing outbox durability is acceptable |
| Events reprocessed after restart | `STORE_PATH=:memory:` or the durable store failed to initialise and fell back to memory. Check the startup log for the fallback error and confirm `store_path` |
| Outbox rows stuck in `failed` | Retries exhausted (`retry_count >= max_retries`). Follow the manual replay procedure above after fixing the cause |
| Keeper / WebSocket / webhook DLQ never fire | Those packages are not started by `cmd/relay/main.go`. They require embedding code; no env var enables them |

## Multi-Tenant Anchor Registry (library)

> Library component: `cmd/relay/main.go` does not load a registry file, and there is no `ANCHOR_REGISTRY_FILE` variable. The daemon initialises a single SEP-10 client from `ANCHOR_DOMAIN` / `ANCHOR_AUTH_ENDPOINT` when either is set.

`internal/anchor/registry.go` replaces the single-anchor environment model with an `anchors` map. Each entry declares its own domain and credentials:

```json
{
  "anchors": {
    "anclap": {
      "domain": "anclap.com",
      "home_domain": "anclap.com",
      "web_auth_endpoint": "https://anclap.com/auth",
      "transfer_server": "https://anclap.com/sep24",
      "quote_server": "https://anclap.com/sep38",
      "signing_key": "GANCLAPSIGNINGKEY...",
      "auth_key": "tenant-a-bearer-token",
      "client_account": "GCHIAK3LLDWJ5N4Z4TH6GHCH2LQX5SUL2WEU42I324CFXGDUWXMNNSDZ",
      "network_passphrase": "Test SDF Network ; September 2015",
      "rate_limit": { "rps": 8, "burst": 16 }
    },
    "moneygram": {
      "domain": "moneygram.com",
      "quote_server": "https://moneygram.com/sep38",
      "auth_key": "tenant-b-bearer-token"
    }
  }
}
```

Load and validate it with `anchor.LoadRegistryConfig(path)` followed by `anchor.NewRegistry(cfg)`.

### Routing

Operations are routed by the escrow's target anchor domain (`EscrowTarget{ EscrowID, AnchorDomain }`), never by a daemon-wide default:

* `Registry.Route(target)` → the `Anchor` tenant bundle.
* `Registry.QuoteClientFor(target)` → that tenant's SEP-38 client.
* `Registry.InteractiveClientFor(target)` → that tenant's SEP-24 client.
* `Registry.Resolve(domain)` → normalization-aware lookup (`HTTPS://Anclap.com/sep38?x=1`, `anclap.com:443` and `anclap.com` are equivalent).

An unknown domain returns `ErrAnchorNotRegistered`; a disabled entry returns `ErrAnchorDisabled`. Neither falls back to another tenant.

### Credential isolation guarantees

* Every `Anchor` builds its own SEP-10/SEP-24/SEP-38 clients, each closing over that anchor's own token provider. A JWT minted for anchor A is never attached to a request sent to anchor B.
* Bearer credentials are resolved per request from that anchor's `auth_key` (or its SEP-10 token cache).
* `RegistryConfig` rejects duplicate domains after normalization, so two configuration entries can never compete for the same route.
* `Anchor.Config()` and `Registry.Anchors()` return redacted copies (`auth_key` / `signing_key` removed) so diagnostics cannot leak secrets.
* `auth_key` and `signing_key` values containing whitespace or control characters are rejected, preventing header injection.

## SEP-38 Quote Cache (library)

> Library component: not constructed by `cmd/relay/main.go`, and there is no `REDIS_ADDRS` variable; Redis addresses are passed to the cache constructors in code.

`internal/cache/` provides a cache-aside layer for anchor quote lookups, which sit on the hot path of every escrow release.

* **Key scheme**: `anchor:quote:<id>`.
* **Backends**: `cache.RedisStore` (RESP over TCP, connection pooling, MOVED/ASK redirection, optional AUTH/SELECT/TLS) and `cache.MemoryStore` (single-process and tests).
* **TTL**: derived from the quote's own `expires_at`, capped by `MaxTTL` (default 5 minutes) and floored by `MinTTL` (default 1 second). Quotes already inside `MinTTL` of expiry are invalidated instead of cached, so an expired rate can never authorize a release.
* **Invalidation**: expired or unparseable entries are deleted on read (self-healing); `QuoteCache.Invalidate(id)` removes a quote explicitly.
* **Stampede protection**: `QuoteCache.GetOrLoad` collapses concurrent misses for the same quote ID into one anchor request.
* **Failure policy**: anchor errors are never cached; cache errors surface to the caller so the relay can fall back to the anchor.

Latency comparison (run locally; numbers depend on your anchor and network):

```bash
cd services/relay
go test ./internal/cache -run '^$' -bench 'BenchmarkQuoteLookup' -benchmem
```

`BenchmarkQuoteLookupCacheHit` measures the cached path and `BenchmarkQuoteLookupAnchorRoundTrip` models a 250µs anchor round trip, so the `ns/op` ratio of the two benchmarks is the latency improvement for repeated lookups of the same quote.

## Chaos Engineering & Recovery Time Objectives (RTO)

`internal/chaos_test.go` drives the real listener, idempotency store, transactional outbox and outbox worker against fault-injecting fakes.

### Fault matrix

| Fault | Injection | Expected relay behaviour |
|---|---|---|
| RPC network latency | 500ms delay on every third RPC call | Cursor does not advance until a response is accepted; no event is skipped |
| RPC 503 storm | Seeded 35% of RPC calls return HTTP 503 with a JSON-RPC error | Exponential backoff reconnects, then backfills from the persisted cursor |
| Corrupted event stream | Truncated ScVal `value.xdr` payloads interleaved with valid events | Decoder skips the bad event, logs at debug level, and keeps ingesting |
| Anchor outage | Seeded 25% of payout submissions return HTTP 503 | Outbox retries with a stable idempotency key; anchor settles exactly once |
| Duplicate delivery | Overlapping pages after reconnect | Idempotency store claims each event once; each event is emitted exactly once |

### Durability contract asserted by the suite

1. **No dropped events** — every disbursed event reaches a `completed` outbox state, even when RPC calls fail mid-stream.
2. **No double disbursement** — every payout settles exactly once; retries reuse the Soroban event ID as the idempotency key, and the fake anchor records zero duplicate settlements.
3. **Recovery** — after faults stop, the listener returns to `CONNECTED` and the pipeline drains.

### Recovery Time Objectives

| Scenario | RTO | Notes |
|---|---|---|
| Transient RPC 503 / network delay | ≤ 30s from the last injected fault to the last settled payout | Backoff starts at 10ms in tests (1s in production) and is capped at 80ms (60s in production) |
| Corrupted event stream | ≤ 30s | A bad event is skipped in the same poll cycle as its neighbours |
| Anchor payout outage | ≤ 30s after the anchor recovers | Outbox retries every poll interval (500ms in production, `MaxRetries` = 5) |
| Daemon restart | Resume from the persisted ledger cursor; no re-scan of already-processed ledgers | `DurableFileStore` + `processed_ledgers` |

The suite fails if the observed recovery exceeds `chaosRTOObjective` (30s), if any event is emitted more than once, or if any payout settles more than once.

Run it with:

```bash
cd services/relay
go test -race -run 'TestChaos' -v ./internal
```

The chaos tests are skipped under `go test -short` because the injected 500ms latency dominates the runtime.

## Testing

```bash
cd services/relay
go vet ./...
go test -v -race ./...
```
