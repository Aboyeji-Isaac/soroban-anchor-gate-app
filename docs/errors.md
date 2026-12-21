# Contract Error Code Mapping

Numeric codes emitted by the escrow contract (`contracts/src/errors.rs`, `EscrowError`).
Soroban surfaces them as `HostError: Error(Contract, #<code>)`. Codes are stable: existing values are never renumbered, and new codes are only appended.

Remediation guidance for each code lives in [`contract-errors.md`](./contract-errors.md). The SDK (`packages/contract-client/src/errors.ts`) and web (`apps/web/src/components/SimulationModal.tsx`) catalogues mirror this table; a test in `apps/web` fails if they drift.

| Code | Variant | Meaning |
|---:|---|---|
| `1` | `NotInitialized` | The escrow contract has not been initialized with an admin, treasury, and fee configuration. |
| `2` | `AlreadyInitialized` | `init` was invoked on a contract instance that has already been initialized. |
| `3` | `Unauthorized` | The caller address is not authorized to perform the requested action (e.g., non-admin calling admin methods, or wrong party calling release/refund). |
| `4` | `EscrowNotFound` | No escrow record exists in persistent storage for the supplied `escrow_id`. |
| `5` | `InvalidStatus` | The escrow's current state does not allow this operation (for example, it is already `Disbursed`, `Refunded`, or `Disputed`). |
| `6` | `UnlockTimeNotReached` | A payer attempted to claim a `refund` before the escrow's `unlock_timestamp` has elapsed. |
| `7` | `UnlockTimePassed` | An operation that requires the escrow to still be within its lock window was called after `unlock_timestamp` passed. |
| `8` | `ZeroAmount` | The supplied escrow deposit or transfer amount is zero or negative. |
| `9` | `InvalidBps` | A basis-point parameter is outside its permitted bounds (e.g., protocol fee or split outside `0..=10_000`). |
| `10` | `ArithmeticOverflow` | An internal `i128` or `u64` calculation (amount, fee, or timestamp) overflowed its numeric bounds. |
| `11` | `TokenNotWhitelisted` | The requested SAC token contract address is not approved on the escrow contract's token whitelist. |
| `12` | `InvalidDisputeSplit` | The arbiter's `payer_bps` and `beneficiary_bps` split is invalid or does not sum to `10_000` (100%). |
| `13` | `EmptyDisbursement` | A batch or multi-recipient disbursement call was submitted with an empty recipient list. |
| `14` | `TooManyDisbursements` | The disbursement list exceeds the maximum number of recipients permitted in a single transaction. |
| `15` | `InvalidDisbursementAmount` | One or more individual disbursement entries specifies a zero or negative amount. |
| `16` | `DisbursementMismatch` | The sum of individual disbursement amounts does not equal the escrowed total. |
| `17` | `ClawbackNotAllowed` | The asset or escrow configuration disallows clawback for this operation. |
| `18` | `ProposalNotFound` | The referenced multi-sig admin governance proposal ID does not exist. |
| `19` | `ProposalAlreadyExecuted` | An admin attempted to confirm or execute a governance proposal that has already been executed. |
| `20` | `CannotConfirmOwnProposal` | The admin who created a governance proposal attempted to confirm their own proposal. |
| `21` | `AdminAlreadyExists` | An attempt was made to register an address that is already in the contract's admin set. |
| `22` | `CannotRemoveLastAdmin` | An attempt was made to remove the sole remaining contract administrator. |
| `23` | `AdminNotFound` | The specified address is not registered as a contract administrator. |
| `24` | `MigrationFailed` | Contract storage migration encountered an invalid version transition or incompatible state payload. |
| `25` | `HourlyVolumeLimitExceeded` | The cumulative escrow volume for the current hourly window would exceed the configured governor cap. |
| `26` | `InvalidVolumeLimit` | An admin attempted to configure a negative or otherwise invalid hourly volume limit. |
| `27` | `ReentrancyDetected` | The contract's reentrancy guard detected a nested invocation while an outer state-mutating call was still active. |
| `28` | `InvalidPreimage` | The preimage supplied to a hashlocked release does not hash to the escrow's committed hashlock digest. |
| `29` | `HashlockNotSet` | A hashlock release was attempted on an escrow that was created without a hashlock commitment. |
| `30` | `SecondaryBeneficiaryNotFound` | Fallback routing was requested for an escrow that has no registered secondary beneficiary. |
| `31` | `InvalidKycSignature` | The off-chain KYC oracle signature or attestation timestamp failed on-chain cryptographic verification. |
| `32` | `KycAttestationExpired` | The account's on-chain KYC attestation timestamp is past its validity window. |
| `33` | `KycNotVerified` | No valid on-chain KYC verification record was found for the required account. |
| `34` | `SwapFailed` | The cross-currency atomic swap route is missing, misconfigured, or failed during execution. |
| `35` | `SlippageExceeded` | The swap output fell below the caller's `min_amount_out` bound or the slippage threshold was invalid. |
| `36` | `InsufficientStake` | The anchor does not have enough staked collateral locked in the contract to cover the requested settlement or withdrawal. |
| `37` | `StakeCooldownNotMet` | The anchor attempted to withdraw unstaked collateral before the mandatory 14-day cooldown period elapsed. |
| `38` | `NoStakeFound` | No active collateral stake record exists for the specified anchor address. |
| `39` | `DuplicateEscrowId` | The same escrow ID appears more than once in a batch request. |
| `40` | `InvalidOracleRate` | The rate oracle returned a zero or negative execution rate. |
| `41` | `InvalidCommittedRate` | A committed FX rate was supplied but is zero or negative. |
| `42` | `ZeroAddress` | A required address argument is the all-zero placeholder address. |
| `43` | `BeneficiaryUnchanged` | The new beneficiary is identical to the current beneficiary. |
| `44` | `InvalidStreamParams` | A payment stream was created with a non-positive rate or zero duration. |
| `45` | `StreamTerminated` | The payment stream has already been terminated. |
| `46` | `InvalidExtension` | An unlock-time extension of zero seconds was requested. |
| `47` | `StorageCorrupted` | An internal storage collection was read out of bounds, indicating corrupted state. |
