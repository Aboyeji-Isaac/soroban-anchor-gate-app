# Smart Contract Parity Specification

This document details the function, argument, type, event, and state parity between the authoritative Soroban contract natively maintained in [`contracts/`](../contracts/) and this application repository's layers (`apps/web`, `packages/contract-client`, `services/relay`).

Function names, parameter types, authorization, and return values below are cross-checked against every public `EscrowGate` method in [`contracts/src/lib.rs`](../contracts/src/lib.rs) (`#[contractimpl]` block). The `env: Env` argument present on every entrypoint is omitted from the tables. Where the TypeScript SDK (`packages/contract-client`) has no builder for a method, the SDK column says `—`; that is a client-coverage gap, not a contract absence.

**Authorization shorthand**

- **Admin** — `caller.require_auth()` and `caller` must be the primary admin or a registered multi-admin (`AdminRegistry`); otherwise `Unauthorized`.
- **Payer / Beneficiary / Anchor / User** — that party's `require_auth()` (and identity check against the stored record where noted).
- **None** — no `require_auth()`; the call is permissionless or gated by a cryptographic proof / stored state instead. Read-only getters are permissionless.
- Most state-changing methods also revert `NotInitialized` before `init`, and many are wrapped in the reentrancy guard (`ReentrancyDetected`).

---

## 1. Core Escrow Lifecycle

| Function | Parameters | Auth | Returns | SDK Method | Description |
|---|---|---|---|---|---|
| `init` | `admin: Address`, `treasury: Address`, `fee_bps: u32` (≤ 1000) | Admin (the new `admin`) | `Result<(), EscrowError>` | `buildInitTx` | One-time initialization of admin, treasury, fee, counters |
| `create_escrow` | `payer: Address`, `beneficiary: Address`, `token: Address`, `amount: i128`, `profile_hash: BytesN<32>`, `lock_duration: u64` | Payer | `Result<u64, EscrowError>` (escrow ID) | `buildCreateEscrowTx` | Locks deposit; enforces pause (#46), per-token minimum floor (#266), whitelist, clawback, Merkle corridor, volume governor |
| `create_escrow_with_proof` | `create_escrow` params + `merkle_proof: Vec<BytesN<32>>` | Payer | `Result<u64, EscrowError>` | — | `create_escrow` with Merkle inclusion proof for a restricted corridor |
| `create_escrow_with_params` | `params: EscrowInitParams` (payer, beneficiary, token, amount, profile_hash, lock_duration, cancellation_penalty_bps, referrer, committed_rate, hashlock, secondary_beneficiary) | Payer (via `create_escrow`) | `Result<u64, EscrowError>` | `buildCreateEscrowWithParamsTx` | Full-terms creation; same pause/minimum-floor guards |
| `batch_create_escrows` | `items: Vec<EscrowInitParams>` (1..=20) | Each distinct payer | `Result<Vec<u64>, EscrowError>` | — | Atomic batch creation, aggregated transfers; pause + per-item minimum floor enforced |
| `update_beneficiary` | `escrow_id: u64`, `caller: Address`, `new_beneficiary: Address` | Payer (`caller == record.payer`) | `Result<(), EscrowError>` | — | Reassign beneficiary of a `Funded` escrow |
| `extend_lock_duration` | `escrow_id: u64`, `caller: Address`, `extra_seconds: u64` | Payer | `Result<(), EscrowError>` | — | Push `unlock_timestamp` later before it passes |
| `cancel_escrow` | `escrow_id: u64`, `payer: Address` | Payer | `Result<(), EscrowError>` | — | Early cancellation before unlock with time-weighted penalty split |
| `release_to_anchor` | `escrow_id: u64`, `caller: Address`, `anchor_disbursement_address: Address` | Caller auth; payer or Admin | `Result<(), EscrowError>` | `buildReleaseToAnchorTx` | Release to anchor, net of protocol/referral fees |
| `release_to_anchor_with_proof` | `release_to_anchor` params + `merkle_proof: Vec<BytesN<32>>` | Caller auth; payer or Admin | `Result<(), EscrowError>` | — | Release with corridor Merkle proof |
| `release_split` | `escrow_id: u64`, `caller: Address`, `commitments: Vec<DisbursementCommitment>` (≤ 20) | Caller auth; payer or Admin | `Result<(), EscrowError>` | `buildReleaseSplitTx` | Split payout across commitment legs summing to distributable balance |
| `batch_release` | `escrow_ids: Vec<u64>` (1..=20) | Primary admin (resolved internally, auth required) | `Result<(), EscrowError>` | — | Batch release to beneficiaries |
| `batch_release_to_anchor` | `caller: Address`, `anchor_disbursement_address: Address`, `escrow_ids: Vec<u64>` | Caller auth; Admin or payer of every escrow | `Result<(), EscrowError>` | — | Batch release to one anchor address |
| `claim_refund` | `escrow_id: u64`, `caller: Address` | Caller (anyone after unlock; keeper bounty if not payer) | `Result<(), EscrowError>` | — | Refund payer after `unlock_timestamp`; operational while paused |
| `refund` | `escrow_id: u64` | Payer (delegates to `claim_refund`) | `Result<(), EscrowError>` | `buildRefundTx` | Backward-compatible payer refund |
| `resolve_dispute` | `escrow_id: u64`, `caller: Address`, `payer_bps: u32`, `beneficiary_bps: u32` (sum 10,000) | Admin | `Result<(), EscrowError>` | `buildResolveDisputeTx` | Arbiter split of a disputed escrow |
| `attach_dispute_evidence` | `escrow_id: u64`, `caller: Address`, `evidence_hash: BytesN<32>` | Caller auth; payer, beneficiary, or Admin | `Result<(), EscrowError>` | — | Attach evidence hash (bounded list) |
| `get_dispute_evidence` | `escrow_id: u64` | None | `Vec<BytesN<32>>` | — | Evidence hashes for an escrow |
| `handle_clawback` | `escrow_id: u64`, `amount: i128` | None | `Result<(), EscrowError>` | — | Record issuer clawback against a funded escrow |
| `sync_clawback` | `escrow_id: u64` | None | `Result<i128, EscrowError>` (deficit) | — | Reconcile record amount with actual contract balance |

## 2. Streams

| Function | Parameters | Auth | Returns | SDK Method | Description |
|---|---|---|---|---|---|
| `create_stream` | `payer: Address`, `beneficiary: Address`, `token: Address`, `rate_per_second: i128`, `duration: u64` | Payer | `Result<u64, EscrowError>` (stream ID) | `buildCreateStreamTx` | Fund a linear stream of `rate_per_second * duration`; whitelist/clawback/volume checks apply |
| `stream_withdraw` | `stream_id: u64` | Beneficiary | `Result<i128, EscrowError>` (amount withdrawn) | `buildStreamWithdrawTx` | Withdraw vested amount accrued since `last_withdrawn` |
| `terminate_stream` | `stream_id: u64`, `payer: Address` | Payer (`payer == stream.payer`) | `Result<i128, EscrowError>` (unvested refund) | `buildTerminateStreamTx` | Stop stream, refund unvested remainder to payer |

Note: the SDK's `buildGetStreamTx` targets a `get_stream` entrypoint that does **not** exist in `contracts/src/lib.rs` — a known parity gap; stream state must currently be read from contract storage.

Stream state is `EscrowStream { payer, beneficiary, token, rate_per_second, last_withdrawn, end_time, terminated }` under `DataKey::Stream(id)` with `DataKey::StreamCounter`.

## 3. Mutual Settlement

| Function | Parameters | Auth | Returns | SDK Method | Description |
|---|---|---|---|---|---|
| `propose_settlement` | `escrow_id: u64`, `payer_bps: u32` | Payer (delegates to `propose_settlement_by`) | `Result<(), EscrowError>` | — | Payer proposes a mutual split |
| `propose_settlement_by` | `escrow_id: u64`, `caller: Address`, `payer_bps: u32` | Caller auth; payer or beneficiary | `Result<(), EscrowError>` | `buildProposeSettlementByTx` | Either party proposes `payer_bps` (beneficiary receives `10_000 - payer_bps`) |
| `accept_settlement` | `escrow_id: u64` | Counterparty of proposer | `Result<(), EscrowError>` | — | Accept the stored proposal and execute the split |
| `accept_settlement_by` | `escrow_id: u64`, `caller: Address` | Caller auth; must be the counterparty | `Result<(), EscrowError>` | `buildAcceptSettlementByTx` | Explicit-caller form of `accept_settlement` |
| `get_settlement_proposal` | `escrow_id: u64` | None | `Result<SettlementProposal, EscrowError>` | — | Stored `SettlementProposal { escrow_id, proposer, payer_bps }` |

## 4. Hashlock HTLC & Secondary Beneficiary

| Function | Parameters | Auth | Returns | SDK Method | Description |
|---|---|---|---|---|---|
| `set_hashlock` | `escrow_id: u64`, `caller: Address`, `hashlock: BytesN<32>` | Caller auth; payer or Admin | `Result<(), EscrowError>` | `buildSetHashlockTx` | Commit SHA-256 hashlock for HTLC release |
| `get_hashlock` | `escrow_id: u64` | None | `Result<BytesN<32>, EscrowError>` (`HashlockNotSet` if absent) | — | Stored hashlock |
| `release_with_preimage` | `escrow_id: u64`, `preimage: Bytes` | None (preimage is the proof; `InvalidPreimage` on mismatch) | `Result<(), EscrowError>` | `buildReleaseWithPreimageTx` | Release to beneficiary by revealing the preimage |
| `set_secondary_beneficiary` | `escrow_id: u64`, `caller: Address`, `secondary_beneficiary: Address` | Caller auth; payer or Admin | `Result<(), EscrowError>` | — | Register fallback payout address |
| `get_secondary_beneficiary` | `escrow_id: u64` | None | `Result<Address, EscrowError>` | — | Registered fallback address |
| `redirect_disbursement` | `escrow_id: u64`, `caller: Address` | Caller auth; payer or Admin | `Result<(), EscrowError>` | — | Pay out to the secondary beneficiary |
| `release_fallback` | `escrow_id: u64`, `caller: Address` | Caller auth; payer or Admin (delegates to `redirect_disbursement`) | `Result<(), EscrowError>` | — | Alias entrypoint for fallback release |

## 5. KYC Oracle Attestation

| Function | Parameters | Auth | Returns | SDK Method | Description |
|---|---|---|---|---|---|
| `register_kyc_oracle` | `caller: Address`, `oracle_pubkey: BytesN<32>`, `trusted: bool` | Admin | `Result<(), EscrowError>` | — | Trust/revoke an Ed25519 KYC oracle key (`DataKey::TrustedKycOracle`) |
| `verify_kyc_attestation` | `user: Address`, `profile_hash: BytesN<32>`, `attested_at: u64`, `signature: BytesN<64>`, `oracle_pubkey: BytesN<32>` | User auth + trusted-oracle Ed25519 signature over `profile_hash \|\| attested_at` (LE u64), max age 86,400s, strictly newer than stored | `Result<(), EscrowError>` | `buildVerifyKycAttestationTx` | Store `KycAttestation { profile_hash, oracle_pubkey, attested_at }` |
| `get_kyc_attestation` | `user: Address` | None | `Result<KycAttestation, EscrowError>` | `buildGetKycAttestationTx` | Stored attestation for a user |

## 6. Swap Route

| Function | Parameters | Auth | Returns | SDK Method | Description |
|---|---|---|---|---|---|
| `declare_swap_route` | `caller: Address`, `escrow_id: u64`, `route: SwapRoute` | Caller auth; payer or Admin | `Result<(), EscrowError>` | `buildDeclareSwapRouteTx` | Declare cross-currency route for an escrow |
| `get_swap_route` | `escrow_id: u64` | None | `Result<SwapRoute, EscrowError>` | `buildGetSwapRouteTx` | Stored route |

`SwapRoute { router: Address, token_path: Vec<Address>, min_return_amount: i128 }` under `DataKey::SwapRoute(escrow_id)`.

## 7. Anchor Stake

| Function | Parameters | Auth | Returns | SDK Method | Description |
|---|---|---|---|---|---|
| `anchor_stake` | `anchor: Address`, `token: Address`, `amount: i128` | Anchor | `Result<(), EscrowError>` | `buildAnchorStakeTx` | Stake/top-up collateral (single token per anchor; whitelisted tokens only) |
| `slash_anchor_stake` | `caller: Address`, `anchor: Address`, `slash_amount: i128`, `token: Address`, `slash_recipient: Address` | Admin | `Result<(), EscrowError>` | `buildSlashAnchorStakeTx` | Slash stake to a recipient |
| `anchor_unstake` | `anchor: Address`, `token: Address` | Anchor | `Result<i128, EscrowError>` (amount returned) | `buildAnchorUnstakeTx` | Withdraw full stake after 14-day cooldown from `staked_at` |
| `get_anchor_stake` | `anchor: Address` | None | `Result<AnchorStake, EscrowError>` (`NoStakeFound` if absent) | `buildGetAnchorStakeTx` | `AnchorStake { token, amount, staked_at }` |

## 8. Emergency Pause & Minimum Amount Floor

| Function | Parameters | Auth | Returns | SDK Method | Description |
|---|---|---|---|---|---|
| `pause_contract` | `caller: Address`, `duration_seconds: u64` (1..=259,200) | Admin (multi-admin) | `Result<u64, EscrowError>` (expiration timestamp) | — | Engage circuit breaker (#46): halts new escrow creation only; refunds/releases stay operational; auto-expires |
| `unpause_contract` | `caller: Address` | Admin (multi-admin) | `Result<(), EscrowError>` | — | Lift the pause early; record retained for audit |
| `get_emergency_pause_state` | — | None | `EmergencyPauseState { paused: bool, initiator: Option<Address>, expiration_timestamp: u64 }` | — | Pause state normalized for auto-expiry |
| `is_paused` | — | None | `bool` | — | Whether creation is currently halted |
| `set_min_token_amount` | `caller: Address`, `token: Address`, `min_amount: i128` (≥ 0; 0 disables) | Admin (multi-admin) | `Result<(), EscrowError>` | — | Set per-token dust floor (#266) under `DataKey::MinTokenAmount(token)` |
| `get_min_token_amount` | `token: Address` | None | `i128` (0 = no floor) | — | Current floor for a token |

Creation paths revert `ContractPaused` (#48) while paused and `BelowMinimumAmount` (#49) below the floor; invalid pause durations revert `InvalidPauseDuration` (#50) and negative floors `InvalidVolumeLimit` (#26).

## 9. Admin, Governance & Configuration

| Function | Parameters | Auth | Returns | SDK Method |
|---|---|---|---|---|
| `is_admin` | `account: Address` | None | `bool` | — |
| `add_admin` / `remove_admin` | `caller: Address`, `new_admin`/`admin_to_remove: Address` | Admin | `Result<(), EscrowError>` | — |
| `get_admin_count` | — | None | `u32` | — |
| `propose_token_whitelist` | `caller: Address`, `token: Address`, `whitelisted: bool` | Admin | `Result<u64, EscrowError>` (proposal ID) | — |
| `confirm_token_whitelist` | `caller: Address`, `proposal_id: u64` | Admin (not the proposer) | `Result<(), EscrowError>` | — |
| `get_proposal` | `proposal_id: u64` | None | `Result<WhitelistProposal, EscrowError>` | — |
| `set_token_whitelist` / `is_token_whitelisted` | `caller, token, whitelisted` / `token` | Admin / None | `Result<(), EscrowError>` / `bool` | `buildSetTokenWhitelistTx` / `buildIsTokenWhitelistedTx` |
| `set_token_clawback_flag` / `is_token_clawback_enabled` | `caller, token, clawback_enabled: bool` / `token` | Admin / None | `Result<(), EscrowError>` / `bool` | — |
| `set_allow_clawback_tokens` / `is_allow_clawback_tokens` | `caller, allowed: bool` / — | Admin / None | `Result<(), EscrowError>` / `bool` | — |
| `set_keeper_bounty_bps` / `get_keeper_bounty_bps` | `caller, bounty_bps: u32` / — | Admin / None | `Result<(), EscrowError>` / `u32` | — |
| `configure_rate_oracle` | `caller: Address`, `oracle: Address`, `max_deviation_bps: u32` | Admin | `Result<(), EscrowError>` | — |
| `upgrade` | `caller: Address`, `new_wasm_hash: BytesN<32>` | Admin | `Result<(), EscrowError>` | — |
| `migrate` / `get_version` | `caller, target_version: u32` / — | Admin / None | `Result<(), EscrowError>` / `u32` | — |
| `set_token_volume_limit` / `set_volume_limit` | `caller, token, limit: i128` | Admin | `Result<(), EscrowError>` | — |
| `get_token_volume_limit` / `get_volume_limit` / `get_token_hourly_volume` / `get_hourly_volume` | `token: Address` | None | `i128` | — |
| `get_token_volume_tracker` | `token: Address` | None | `VolumeTracker { window_start: u64, volume: i128 }` | — |
| `set_institutional_anchor` / `set_anchor_bypass` | `caller, anchor, verified`/`bypass: bool` | Admin | `Result<(), EscrowError>` | — |
| `is_institutional_anchor` / `is_anchor_bypass` | `anchor: Address` | None | `bool` | — |
| `reset_token_volume_tracker` | `caller: Address`, `token: Address` | Admin | `Result<(), EscrowError>` | — |
| `set_merkle_root` / `clear_merkle_root` / `get_merkle_root` | `caller, root: BytesN<32>` / `caller` / — | Admin / Admin / None | `Result<(), EscrowError>` / `Result<(), EscrowError>` / `Option<BytesN<32>>` | — |
| `set_corridor_merkle_root` / `clear_corridor_merkle_root` | `caller, token, root` / `caller, token` | Admin | `Result<(), EscrowError>` | — |
| `get_corridor_merkle_root` / `is_corridor_restricted` | `token: Address` | None | `Option<BytesN<32>>` / `bool` | — |
| `compute_beneficiary_leaf` | `beneficiary: Address` | None | `BytesN<32>` | — |
| `verify_merkle_proof` | `leaf: BytesN<32>`, `proof: Vec<BytesN<32>>`, `root: BytesN<32>` | None | `bool` | — |
| `verify_beneficiary_membership` | `token: Address`, `beneficiary: Address`, `proof: Vec<BytesN<32>>` | None | `bool` | — |

## 10. Read-Only Queries

| Function | Parameters | Returns | SDK Method |
|---|---|---|---|
| `get_escrow` | `escrow_id: u64` | `Result<EscrowRecord, EscrowError>` | `buildGetEscrowTx` |
| `get_escrow_checkpoint` | `escrow_id: u64` | `Result<u32, EscrowError>` (last ledger sequence) | — |
| `get_escrows_by_payer` / `get_escrows_by_beneficiary` | `payer`/`beneficiary: Address`, `start: u64`, `limit: u32` | `Vec<u64>` | — |
| `get_escrows_paginated` | `start_id: u64`, `limit: u32` (clamped to 50) | `Vec<EscrowEntry>` | `buildGetEscrowsPaginatedTx` |
| `get_escrow_count` / `get_counter` | — | `u64` | — |
| `get_contract_summary` | — | `ContractSummary` (total/funded/disbursed/refunded/disputed counts) | — |
| `get_admin` / `get_treasury` | — | `Result<Address, EscrowError>` | — |
| `get_fee_bps` | — | `u32` | — |
| `preview_payout` | `amount: i128`, `has_referrer: bool` | `(i128, i128, i128)` (fee, referral fee, payout) | — |

`EscrowRecord { payer, beneficiary, token, amount: i128, profile_hash: BytesN<32>, status: EscrowStatus, unlock_timestamp: u64, last_ledger_sequence: u32 }`; `EscrowEntry { escrow_id: u64, record: EscrowRecord }`.

---

## 11. Onchain Escrow State Lifecycle

The smart contract uses four explicit state variants:

```mermaid
stateDiagram-v2
    [*] --> Funded: create_escrow
    Funded --> Disbursed: release_to_anchor
    Funded --> Refunded: refund (after lock_duration)
    Funded --> Disputed: resolve_dispute
```

| State Variant | Description | UI Representation |
|---|---|---|
| `Funded` | Tokens locked in escrow contract | `Funded` |
| `Disbursed` | Escrow released to anchor for off-ramp payout | `Disbursed` |
| `Refunded` | Escrow returned to depositor after timelock | `Refunded` |
| `Disputed` | Escrow split and settled by designated arbiter | `Disputed` |

> ⚠️ **State Correction**: The app previously rendered `Funded → Disbursed → Settled`. The contract contains **no `Settled` variant**. The frontend status display strictly reflects `Funded → Disbursed → Refunded`.

---

## 12. Soroban Event Specification

| Contract Event Topic | Topic XDR Symbol | Payload Type | Relay Listener Topic (`services/relay`) |
|---|---|---|---|
| `disbursed` | `[Symbol("disbursed"), u64(escrow_id)]` | `(profile_hash: BytesN<32>, payout_amount: i128)` | `disbursed` |

> ⚠️ **Event Format**: The contract emits topic `["disbursed", escrow_id]` and tuple payload `(profile_hash, payout_amount)`. The Go relay listener decodes both the topic escrow ID and the payload profile hash and i128 payout amount into `*big.Int`.

Standardized lifecycle events are additionally emitted under the `Escrow` namespace with actions `created`, `released`, `refunded`, and `disputed`; admin actions emit topics such as `contract_paused`, `contract_unpaused`, and `min_token_amount_set`.

---

## 13. Numeric & Data Domain Mapping

| Data Field | Contract Type | SDK / TypeScript Type | Go Relay Type | Boundary Enforcement |
|---|---|---|---|---|
| `amount` | `i128` | `bigint` (native bigint string/int) | `*big.Int` | Integer-safe conversion; no JS floating-point for transaction construction |
| `escrow_id` | `u64` | `bigint` | `uint64` | Native unsigned 64-bit integer |
| `lock_duration` | `u64` | `bigint` | `uint64` | Seconds |
| `profile_hash` | `BytesN<32>` | `string` (64-char hex / 32 bytes) | `[32]byte` | Strictly validated 32-byte SHA-256 digest |
| `fee_bps` | `u32` | `number` | N/A | `init` enforces `fee_bps <= 1000` (10%); splits use `0..=10_000` |

---

## 14. Contract Error Codes

All 42 `EscrowError` variants (`#1` through `#42`) defined in [`contracts/src/errors.rs`](../contracts/src/errors.rs), along with their causes and client-side remediation guidance, are documented in [`docs/contract-errors.md`](./contract-errors.md).
