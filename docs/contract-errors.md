# Escrow Contract Error Reference (`EscrowError`)

This document is the canonical reference for all 50 error variants defined in [`contracts/src/errors.rs`](../contracts/src/errors.rs) (`#[contracterror] #[repr(u32)] pub enum EscrowError`).

Soroban RPC surfaces contract reverts as numeric host error diagnostics in the form:

```text
HostError: Error(Contract, #<code>)
```

Client layers translate these codes into structured errors and plain-language remediation guidance:

- **Web Frontend (`apps/web`)**: [`ESCROW_CONTRACT_ERRORS`](../apps/web/src/components/SimulationModal.tsx) and `explainSimulationError()` translate codes `#1` through `#50` during pre-flight simulation before Freighter prompts the user to sign.
- **TypeScript SDK (`packages/contract-client`)**: [`ContractErrorCode` / `parseContractError()`](../packages/contract-client/src/errors.ts) maps numeric contract codes into typed `ContractError` subclasses carrying `code`, `errorName`, `message`, and `remediation`.

---

## Error Code Reference (1-50)

### Core Initialization, Authorization & Lifecycle (1-12)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `1` | `NotInitialized` | The escrow contract has not been initialized with an admin, treasury, and fee configuration. | Deploy and initialize the contract via `init` before invoking escrow methods, or verify `NEXT_PUBLIC_ESCROW_CONTRACT_ID` points to an initialized deployment. |
| `2` | `AlreadyInitialized` | `init` was invoked on a contract instance that has already been initialized. | Reuse the existing initialized contract deployment; initialization is a one-time operation per contract instance. |
| `3` | `Unauthorized` | The caller address is not authorized to perform the requested action (e.g., non-admin calling admin methods, or wrong party calling release/refund). | Connect and sign with the expected payer, beneficiary, or admin wallet address, and confirm the caller argument matches the signing account. |
| `4` | `EscrowNotFound` | No escrow record exists in persistent storage for the supplied `escrow_id`. | Double-check the escrow ID and confirm the escrow was created on the active contract and Stellar network. |
| `5` | `InvalidStatus` | The escrow's current state does not allow this operation (for example, it is already `Disbursed`, `Refunded`, or `Disputed`). | Query the escrow via `get_escrow` before acting. Release, refund, and dispute resolution require an active `Funded` escrow. |
| `6` | `UnlockTimeNotReached` | A payer attempted to claim a `refund` before the escrow's `unlock_timestamp` has elapsed. | Wait until the lock duration expires to claim a refund, or ask the payer/beneficiary to release funds through `release_to_anchor`. |
| `7` | `UnlockTimePassed` | An operation that requires the escrow to still be within its lock window was called after `unlock_timestamp` passed. | Use `refund` to reclaim funds from an expired escrow, or create a new escrow with a future lock duration. |
| `8` | `ZeroAmount` | The supplied escrow deposit or transfer amount is zero or negative. | Enter a positive amount greater than zero, scaled to the token's smallest unit (e.g., `10_000_000` stroops for 1 XLM). |
| `9` | `InvalidBps` | A basis-point parameter is outside its permitted bounds (e.g., protocol fee or split outside `0..=10_000`). | Provide integer basis points within the valid range (`0..=10_000` for splits and within the contract's protocol fee cap). |
| `10` | `ArithmeticOverflow` | An internal `i128` or `u64` calculation (amount, fee, or timestamp) overflowed its numeric bounds. | Reduce the transfer amount or lock duration so intermediate fee and total calculations remain within `i128`/`u64` limits, and verify token decimal scaling. |
| `11` | `TokenNotWhitelisted` | The requested SAC token contract address is not approved on the escrow contract's token whitelist. | Choose a supported whitelisted token (such as Native XLM SAC or approved USDC SAC), or ask an admin to whitelist the token via `set_token_whitelist`. |
| `12` | `InvalidDisputeSplit` | The arbiter's `payer_bps` and `beneficiary_bps` split is invalid or does not sum to `10_000` (100%). | Adjust the dispute split slider so payer and beneficiary basis points are non-negative and sum to exactly `10,000` BPS. |

### Multi-Recipient Disbursements (13-16)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `13` | `EmptyDisbursement` | A batch or multi-recipient disbursement call was submitted with an empty recipient list. | Supply at least one disbursement recipient entry, or use the standard single-anchor `release_to_anchor` path. |
| `14` | `TooManyDisbursements` | The disbursement list exceeds the maximum number of recipients permitted in a single transaction. | Split the payout across multiple smaller escrows so each disbursement list stays within the contract limit. |
| `15` | `InvalidDisbursementAmount` | One or more individual disbursement entries specifies a zero or negative amount. | Ensure every disbursement entry specifies a strictly positive amount in the token's smallest unit. |
| `16` | `DisbursementMismatch` | The sum of individual disbursement amounts does not equal the escrowed total. | Reconcile the recipient breakdown so the disbursement amounts sum exactly to the escrow principal before submitting. |

### Token Policy, Governance, Multi-Admin & Migration (17-24)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `17` | `ClawbackNotAllowed` | The asset or escrow configuration disallows clawback for this operation. | Use a token without disallowed clawback flags, or consult the protocol admin regarding the token policy for this escrow. |
| `18` | `ProposalNotFound` | The referenced multi-sig admin governance proposal ID does not exist. | Query pending governance proposals to verify the proposal ID on the active contract deployment. |
| `19` | `ProposalAlreadyExecuted` | An admin attempted to confirm or execute a governance proposal that has already been executed. | Do not resubmit the proposal; query contract state (such as the token whitelist or admin set) to verify the change is already active. |
| `20` | `CannotConfirmOwnProposal` | The admin who created a governance proposal attempted to confirm their own proposal. | Request confirmation from a second, distinct registered admin so the multi-signature threshold is satisfied independently. |
| `21` | `AdminAlreadyExists` | An attempt was made to register an address that is already in the contract's admin set. | Skip the duplicate addition and inspect the current admin list before modifying governance membership. |
| `22` | `CannotRemoveLastAdmin` | An attempt was made to remove the sole remaining contract administrator. | Add a replacement administrator first, confirm they are active, and then remove the previous admin address. |
| `23` | `AdminNotFound` | The specified address is not registered as a contract administrator. | Verify the admin public key and network before retrying the admin management call. |
| `24` | `MigrationFailed` | Contract storage migration encountered an invalid version transition or incompatible state payload. | Inspect the stored contract version and migration parameters, fix any inconsistent state entry, and retry the upgrade. |

### Rate-Limiting Governor & Reentrancy Protection (25-27)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `25` | `HourlyVolumeLimitExceeded` | The cumulative escrow volume for the current hourly window would exceed the configured governor cap. | Wait for the current hourly rate-limit window to roll over, or split the transfer into smaller amounts within the remaining allowance. |
| `26` | `InvalidVolumeLimit` | An admin attempted to configure a negative or otherwise invalid hourly volume limit. | Supply a valid non-negative integer volume limit expressed in the token's smallest unit. |
| `27` | `ReentrancyDetected` | The contract's reentrancy guard detected a nested invocation while an outer state-mutating call was still active. | Retry the transaction as a standalone call without nesting callbacks back into the escrow contract. |

### Hashlock HTLC & Fallback Beneficiary Routing (28-30)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `28` | `InvalidPreimage` | The preimage supplied to a hashlocked release does not hash to the escrow's committed hashlock digest. | Verify the exact preimage bytes against the committed SHA-256 hashlock and retry the release. |
| `29` | `HashlockNotSet` | A hashlock release was attempted on an escrow that was created without a hashlock commitment. | Use the standard authorization/time-based release path, or configure a hashlock when creating the escrow. |
| `30` | `SecondaryBeneficiaryNotFound` | Fallback routing was requested for an escrow that has no registered secondary beneficiary. | Register a secondary beneficiary on the escrow before invoking fallback payout routing. |

### Cryptographic KYC Attestation (31-33)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `31` | `InvalidKycSignature` | The off-chain KYC oracle signature or attestation timestamp failed on-chain cryptographic verification. | Request a fresh signed KYC attestation from the authorized KYC oracle and verify the payload has not been altered. |
| `32` | `KycAttestationExpired` | The account's on-chain KYC attestation timestamp is past its validity window. | Complete KYC re-verification with the anchor/oracle to obtain and submit an updated attestation before retrying. |
| `33` | `KycNotVerified` | No valid on-chain KYC verification record was found for the required account. | Complete KYC onboarding and submit the verified attestation for the account before creating or settling the escrow. |

### Cross-Currency Atomic Swap Bridge (34-35)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `34` | `SwapFailed` | The cross-currency atomic swap route is missing, misconfigured, or failed during execution. | Verify the source/destination token pair and swap router configuration, or retry with a direct single-asset escrow. |
| `35` | `SlippageExceeded` | The swap output fell below the caller's `min_amount_out` bound or the slippage threshold was invalid. | Refresh the SEP-38 / DEX quote, adjust your slippage tolerance if acceptable, and re-simulate before signing. |

### Dynamic Anchor Collateralization (36-38)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `36` | `InsufficientStake` | The anchor does not have enough staked collateral locked in the contract to cover the requested settlement or withdrawal. | Deposit additional anchor collateral stake before processing higher-volume settlements, or lower the withdrawal amount. |
| `37` | `StakeCooldownNotMet` | The anchor attempted to withdraw unstaked collateral before the mandatory 14-day cooldown period elapsed. | Wait until the 14-day unbonding cooldown timestamp has passed before finalizing the collateral withdrawal. |
| `38` | `NoStakeFound` | No active collateral stake record exists for the specified anchor address. | Register and stake collateral for the anchor account before attempting stake queries, settlements requiring stake, or withdrawals. |

### Emergency Pause & Minimum Amount Floor (48-50, plus mapped codes)

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `48` | `ContractPaused` | New escrow creation was attempted while the emergency circuit breaker (`pause_contract`, Issue 46) is engaged and unexpired. Refunds and releases are unaffected. | Wait for the pause to auto-expire (maximum 72 hours; query `get_emergency_pause_state` / `is_paused`) or ask an admin to lift it via `unpause_contract`, then retry creation. |
| `50` | `InvalidPauseDuration` | `pause_contract` was called with a zero duration or one longer than the 72-hour maximum (`MAX_PAUSE_DURATION_SECONDS`). | Supply a duration in `1..=259200` seconds; re-pause if remediation needs longer than one window. |
| `49` | `BelowMinimumAmount` | The escrow amount is below the per-token minimum floor configured via `set_min_token_amount` (Issue 266). | Increase the amount to at least the floor returned by `get_min_token_amount(token)`, or ask an admin to lower the floor. |
| `26` | `InvalidVolumeLimit` (also used for a negative minimum amount) | `set_min_token_amount` was called with a negative minimum amount. The Soroban spec caps error enums at 50 cases, so this reuses the existing invalid-limit code instead of a dedicated `InvalidMinAmount` variant. | Supply a non-negative floor in the token's smallest unit; `0` disables the floor. |

Likewise, invalid lock-duration bounds reuse `InvalidExtension` (`46`), and pausing an already-paused stream or resuming a stream that is not paused reuses `InvalidStatus` (`5`), because no error-enum cases remain for dedicated variants.

---

## Client Decoding Example

```ts
import { explainSimulationError } from "@/components/SimulationModal";

const detail = explainSimulationError("HostError: Error(Contract, #11)");
// detail.code        -> "Contract #11"
// detail.title       -> "Contract rejected the transaction: TokenNotWhitelisted"
// detail.explanation -> "This token is not on the contract's allow-list. Choose a supported asset."
```

See also [`docs/contract-parity.md`](./contract-parity.md) for contract function signatures, state transitions, and event schemas.

### Error Telemetry Refinements (39-47)

These codes replace previously overloaded generic codes (`InvalidStatus`, `ZeroAmount`) so clients can tell failure paths apart.

| Code | Variant | Cause | Client / User-Facing Remediation |
|---:|---|---|---|
| `39` | `DuplicateEscrowId` | The same escrow ID appears more than once in a batch request. | Remove duplicate escrow IDs from the batch so each escrow is listed once. |
| `40` | `InvalidOracleRate` | The rate oracle returned a zero or negative execution rate. | Check the rate oracle feed for the escrow token and retry once it reports a positive rate. |
| `41` | `InvalidCommittedRate` | A committed FX rate was supplied but is zero or negative. | Provide a strictly positive committed rate, or omit it to disable rate locking. |
| `42` | `ZeroAddress` | A required address argument is the all-zero placeholder address. | Supply a real Stellar account or contract address instead of the zero address. |
| `43` | `BeneficiaryUnchanged` | The new beneficiary is identical to the current beneficiary. | Provide a different beneficiary address, or skip the update. |
| `44` | `InvalidStreamParams` | A payment stream was created with a non-positive rate or zero duration. | Use a positive per-second rate and a non-zero stream duration. |
| `45` | `StreamTerminated` | The payment stream has already been terminated. | Query the stream state; terminated streams cannot be withdrawn from or cancelled again. |
| `46` | `InvalidExtension` | An unlock-time extension of zero seconds was requested. | Request a positive number of seconds when extending the escrow lock. |
| `47` | `StorageCorrupted` | An internal storage collection was read out of bounds, indicating corrupted state. | Report the transaction hash to the protocol maintainers; this indicates an internal invariant violation. |
