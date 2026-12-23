# SorobanAnchor Gate Architecture

## System Overview

The end-to-end escrow lifecycle crosses the web dashboard, the TypeScript contract client, Freighter, Soroban RPC, the escrow contract, and the Go relay daemon.

```mermaid
sequenceDiagram
    autonumber
    actor User as User / Depositor
    participant FE as Web Dashboard (apps/web)
    participant SDK as Contract Client SDK (packages/contract-client)
    participant Wallet as Freighter Extension
    participant RPC as Stellar Soroban RPC
    participant Contract as EscrowGate Contract (Soroban)
    participant Relay as Go Relay Daemon (services/relay)
    participant Store as Durable File Store
    participant Outbox as Transactional Outbox
    participant Worker as Outbox Worker

    User->>FE: Enter beneficiary, amount, & bank routing info
    FE->>SDK: Compute 32-byte SHA-256 profile_hash & parse amount
    SDK-->>FE: Return profile_hash & ScVal invocation parameters
    FE->>RPC: simulateTransaction(builtTx)
    RPC-->>FE: Return simulation results, resource footprint & auth
    FE->>FE: assembleTransaction(builtTx, simResponse)
    FE->>Wallet: Request transaction signature via signTransaction(envelopeXdr)
    Wallet-->>FE: Return signed Transaction Envelope XDR
    FE->>RPC: sendTransaction(signedEnvelopeXdr)
    RPC-->>FE: Return txHash & initial pending status
    loop Authoritative Confirmation Polling
        FE->>RPC: getTransaction(txHash)
        RPC-->>FE: Return status (PENDING / SUCCESS / FAILED)
    end
    RPC->>Contract: Execute create_escrow()
    Contract-->>Contract: Emit "created" Soroban event

    Note over Contract,Relay: Later: release_to_anchor() emits "disbursed"
    loop Event Listener Polling
        Relay->>RPC: getEvents(startLedger, contractId, topic="disbursed")
        RPC-->>Relay: Return contract events
        Relay->>Store: Claim event_id and persist state
        alt Event New & Claimed
            Relay->>Outbox: Insert disbursed event atomically
            Relay->>Store: Set state = completed & advance cursor
        else Duplicate or Already Processed
            Relay->>Store: Skip duplicate event
        end
    end
    Worker->>Outbox: Poll pending events
```

## Component Architecture

The flowchart shows the wired daemon path and the tested relay library packages. Dashed edges connect library components that are not started by `services/relay/cmd/relay/main.go` today; see `docs/relay.md` for the operator runbook.

```mermaid
flowchart TD
    User(["User / Depositor"]) --> FE["Web Dashboard<br/>apps/web"]
    FE -->|compute profile_hash and ScVal builders| SDK["Contract Client SDK<br/>packages/contract-client"]
    SDK -->|ScVal invocation parameters| FE
    FE -->|signTransaction| Wallet["Freighter Extension"]
    Wallet -->|signed envelope XDR| FE
    FE -->|simulate, send, and poll transactions| RPC[("Stellar Soroban RPC")]
    RPC -->|execute contract calls| Contract["EscrowGate Contract<br/>contracts/src"]
    Contract -->|emit created and disbursed events| RPC

    subgraph Relay["Go Relay Daemon: services/relay"]
        Listener["Event Subscriber<br/>internal/listener"]
        Store[("Idempotency Store<br/>DurableFileStore")]
        Outbox[("Transactional Outbox<br/>PostgreSQL or memory")]
        Worker["Outbox Worker<br/>internal/worker"]
        API["HTTP API and Prometheus /metrics<br/>internal/api"]
        Pipeline["pipeline worker pool<br/>internal/pipeline<br/>library component"]
        Keeper["keeper loop<br/>internal/keeper<br/>library component"]
        Quorum["RPCQuorumClient<br/>internal/rpc<br/>library component"]
        WSHub["ws hub<br/>internal/ws<br/>library component"]
    end

    RPC -->|getEvents for disbursed topic| Listener
    Listener -->|claim and persist event| Store
    Listener -->|insert ledger events| Outbox
    Outbox -->|poll pending events| Worker
    Store -->|read event status and cursor| API
    FE -. read status and events .-> API
    Outbox -. optional event dispatch .-> Pipeline
    Keeper -. read expired escrows .-> Store
    Keeper -. submit claim_refund .-> RPC
    Quorum -. primary and secondary failover .-> RPC
    WSHub -. push escrow updates .-> FE
```

## Component Boundaries

1. **Smart Contracts (`contracts/`)**: Soroban escrow contract enforcing token custody, milestone release, refunds, dispute resolution, mutual settlement, token whitelisting, and emergency pause.
2. **Frontend (`apps/web`)**: Client-side Next.js 16 application providing wallet connection, profile hashing, fee calculation, simulation, Freighter signing, and authoritative `getTransaction` confirmation polling.
3. **Contract Client (`packages/contract-client`)**: TypeScript SDK containing integer-safe token math, profile hashing, typed Soroban invocation builders, ScVal encoding, error decoding, event streaming, transaction polling, TTL/sequence helpers, SEP-38 quotes, and wallet adapters.
4. **Go Relay Daemon (`services/relay`)**: Background daemon started by `cmd/relay/main.go` with the following wired components:
   - **Event subscriber (`internal/listener`)**: Polls Soroban RPC `getEvents` for `disbursed` events, decodes XDR payloads, reconnects with backoff, and recovers from RPC ledger retention bounds using the persisted cursor.
   - **Idempotency store (`internal/store`)**: Thread-safe `DurableFileStore` (or in-memory fallback) that records event states and the latest processed ledger cursor across restarts.
   - **Transactional outbox and outbox worker (`internal/store`, `internal/worker`)**: Persists ledger events atomically to PostgreSQL or memory and polls pending outbox rows for downstream handling.
   - **HTTP API (`internal/api`)**: Exposes `/health`, `/status`, `/events`, `/escrows/{id}`, `/openapi.json`, `/swagger.json`, and `/admin/pause`, alongside Prometheus metrics at `/metrics`.
   - **SEP-10 client (`internal/anchor`, `internal/sep10`)**: Optional anchor authentication client initialised when `ANCHOR_DOMAIN` or `ANCHOR_AUTH_ENDPOINT` is configured.
5. **Tested relay library components (not started by `cmd/relay/main.go`)**:
   - **`pipeline` worker pool (`internal/pipeline`)**: Fixed-size pool of workers that routes each event to `hash(escrow_id) % NumWorkers`, keeping events for the same escrow sequential while processing different escrows in parallel.
   - **`keeper` loop (`internal/keeper`)**: Periodic loop that finds expired escrows in the event store and signs/submits `claim_refund` transactions.
   - **`RPCQuorumClient` (`internal/rpc`)**: Dual-RPC client that probes primary and secondary endpoints on `Failover(ctx)` and switches when the active endpoint errors or lags by more than 5 ledgers.
   - **`ws` hub (`internal/ws`)**: Manages connected WebSocket clients, per-escrow and per-payer topic subscriptions, and broadcast delivery of escrow updates.
   - **Anchor clients (`internal/anchor`, `internal/cache`)**: SEP-24 interactive flow, SEP-38 RFQ with quote cache, multi-tenant anchor registry, and webhook/DLQ packages are implemented and tested as libraries.
