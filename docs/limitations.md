# Known Limitations & Audit Disclaimers

## Implementation Status Classification

| Boundary / System | Status | Description |
|---|---|---|
| **Soroban Smart Contract Client** | `VERIFIED` | Full TypeScript SDK covering escrow lifecycle, dispute, settlement, SEP-38 quote, sequence, TTL, event streaming, and polling workflows with 256 test cases across 18 test files |
| **Escrow Creation Onchain** | `VERIFIED ONCHAIN` | Live Stellar Testnet transaction (`a32176a0...`) confirmed on ledger `5036360` with real profile hash |
| **Freighter Wallet Extension Boundary** | `VERIFIED ONCHAIN` | Real interactive Freighter connection, network check, signature building, and onchain confirmation in ledger 5069983 (`2392ac9b...`) |
| **Soroban Event Listening & Durable Store** | `TESTED LOCALLY` | Go relay daemon with RPC event poller, real XDR `disbursed` decoder, durable file store, transactional outbox, graceful shutdown, and HTTP monitoring; 348 Go test functions across 21 packages (run with `-race`) |
| **SEP-1 Anchor Discovery** | `UNVERIFIED` | Standard `stellar.toml` discovery endpoints require active anchor hosting |
| **SEP-10 Web Authentication** | `TESTED LOCALLY` | Challenge verification, Ed25519 signing, JWT exchange/cache, and proactive refresh in `internal/anchor/sep10.go` and `internal/sep10/client.go`; 14 Go test functions passing |
| **SEP-24 Interactive Flow** | `TESTED LOCALLY` | Interactive deposit/withdrawal client with transaction status mapping and webhook-driven escrow transitions in `internal/anchor/sep24.go`; 14 Go test functions passing (library package, not wired into `cmd/relay`) |
| **SEP-38 Request for Quote** | `TESTED LOCALLY` | RFQ client with quote ID/expiry validation in `internal/anchor/sep38.go` and quote cache in `internal/cache`; 11 anchor test functions passing (library package, not wired into `cmd/relay`) |
| **Relay Keeper Loop** | `TESTED LOCALLY` | Autonomous expired-escrow scanner that signs and submits `claim_refund` transactions in `internal/keeper`; 14 Go test functions passing (library package, not wired into `cmd/relay`) |
| **Relay Event Pipeline** | `TESTED LOCALLY` | Fixed-size worker pool partitioned by escrow ID so events for one escrow run sequentially in `internal/pipeline`; 8 Go test functions passing (library package, not wired into `cmd/relay`) |
| **Dual-RPC Quorum Client** | `TESTED LOCALLY` | Primary/secondary RPC client with ledger-lag detection and failover probes in `internal/rpc`; 14 Go test functions passing (library package, not wired into `cmd/relay`) |
| **WebSocket Hub** | `TESTED LOCALLY` | Connected-client registry, per-escrow and per-payer topic subscriptions, and broadcast delivery in `internal/ws`; 7 Go test functions passing (library package, not wired into `cmd/relay`) |
| **SEP-12 / SEP-31 Payout Rail** | `KNOWN LIMITATION` | Full live banking payout execution requires integrated anchor partner credentials |

## Audit Status

This codebase is under active open-source development and has not undergone a formal third-party cryptographic security audit. Do not deploy to Stellar Mainnet with real capital without independent verification.
