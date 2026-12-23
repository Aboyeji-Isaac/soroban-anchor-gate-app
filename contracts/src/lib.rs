#![no_std]

mod errors;
mod types;

#[cfg(test)]
mod test;

use crate::errors::EscrowError;
use crate::types::{
    AnchorStake, ContractSummary, DataKey, DisbursementCommitment, EmergencyPauseState,
    EscrowEntry, EscrowInitParams, EscrowRecord, EscrowStatus, EscrowStream, EscrowTerms,
    FeeConfig, KycAttestation, Milestone, MilestoneStatus, SettlementProposal, SwapRoute,
    VolumeTracker, WhitelistProposal,
};
use soroban_sdk::{
    contract, contractclient, contractimpl, panic_with_error, symbol_short, token, xdr::ToXdr,
    Address, Bytes, BytesN, Env, IntoVal, Symbol, Val, Vec,
};

const BPS_DIVISOR: i128 = 10_000;
const PERSISTENT_EXTEND_TTL_THRESHOLD: u32 = 100_000;
const PERSISTENT_EXTEND_TTL_AMOUNT: u32 = 200_000;
const INSTANCE_EXTEND_TTL_THRESHOLD: u32 = 100_000;
const INSTANCE_EXTEND_TTL_AMOUNT: u32 = 200_000;

/// Reentrancy guard backed by contract transient (temporary) storage (Issue 67).
struct ReentrancyGuard<'a> {
    env: &'a Env,
}

impl<'a> ReentrancyGuard<'a> {
    fn enter(env: &'a Env) -> Result<Self, EscrowError> {
        let key = DataKey::ReentrancyLock;
        if env.storage().temporary().has(&key) {
            return Err(EscrowError::ReentrancyDetected);
        }
        env.storage().temporary().set(&key, &true);
        Ok(ReentrancyGuard { env })
    }
}

impl<'a> Drop for ReentrancyGuard<'a> {
    fn drop(&mut self) {
        self.env
            .storage()
            .temporary()
            .remove(&DataKey::ReentrancyLock);
    }
}

/// Rolling 1-hour window duration in seconds (3600s).
pub const ROLLING_WINDOW_SECONDS: u64 = 3600;

/// Upper bound on the number of legs accepted by `release_split`. Each leg costs
/// one token transfer plus one event, so the cap keeps the worst-case
/// invocation far below the per-transaction CPU/memory/event limits.
pub const MAX_DISBURSEMENT_COMMITMENTS: u32 = 20;

/// Hard ceiling on the page size served by `get_escrows_paginated`. Requests
/// for larger pages are clamped, protecting the read path from gas exhaustion.
pub const MAX_PAGE_SIZE: u32 = 50;

/// Upper bound on Merkle proof depth accepted by `verify_merkle_proof`.
/// A depth-32 binary Merkle tree accommodates up to 2^32 whitelisted
/// beneficiaries while keeping SHA-256 verification bounded within Soroban
/// CPU resource budgets.
pub const MAX_MERKLE_PROOF_DEPTH: u32 = 32;

/// Upper bound on the number of escrows processed in a single `batch_create_escrows`
/// or `batch_release` / `batch_release_to_anchor` invocation, keeping ledger
/// footprint and CPU/memory costs well within Soroban transaction limits.
pub const MAX_BATCH_SIZE: u32 = 20;

pub const MAX_DISPUTE_EVIDENCE_HASHES: u32 = 10;

/// Maximum emergency-pause duration in seconds (72 hours, Issue 46). The cap
/// guarantees the circuit breaker auto-expires and can never lock the
/// platform indefinitely; admins may re-pause if remediation takes longer.
pub const MAX_PAUSE_DURATION_SECONDS: u64 = 72 * 3600;

/// Hard ceiling on the platform fee rate: 250 bps (2.5%, Issue 44).
pub const MAX_FEE_BPS: u32 = 250;

/// Minimum timelock before a proposed fee change can be applied: 7 days (Issue 44).
pub const FEE_TIMELOCK_SECONDS: u64 = 7 * 24 * 3600;

/// Canonical namespace topic for standardized indexed escrow lifecycle events (Issue 56).
pub const EVENT_NAMESPACE_ESCROW: &str = "Escrow";
/// Standardized action topic for escrow creation events.
pub const EVENT_ACTION_CREATED: &str = "created";
/// Standardized action topic for escrow release/disbursement events.
pub const EVENT_ACTION_RELEASED: &str = "released";
/// Standardized action topic for escrow refund/cancellation events.
pub const EVENT_ACTION_REFUNDED: &str = "refunded";
/// Standardized action topic for escrow dispute and resolution events.
pub const EVENT_ACTION_DISPUTED: &str = "disputed";

#[contractclient(name = "RateOracleClient")]
pub trait RateOracle {
    fn get_rate(env: Env, token: Address) -> i128;
}

#[contract]
pub struct EscrowGate;

impl EscrowGate {
    fn validate_lock_duration(env: &Env, lock_duration: u64) -> Result<(), EscrowError> {
        let min_secs: u64 = env
            .storage()
            .instance()
            .get(&DataKey::MinLockDuration)
            .unwrap_or(0);
        let max_secs: u64 = env
            .storage()
            .instance()
            .get(&DataKey::MaxLockDuration)
            .unwrap_or(0);
        if min_secs > 0 && lock_duration < min_secs {
            return Err(EscrowError::LockDurationOutOfBounds);
        }
        if max_secs > 0 && lock_duration > max_secs {
            return Err(EscrowError::LockDurationOutOfBounds);
        }
        Ok(())
    }

    /// Loads the effective platform fee configuration, falling back to the
    /// legacy Treasury/FeeBps instance entries when no FeeConfig was stored.
    fn load_fee_config(env: &Env) -> Result<FeeConfig, EscrowError> {
        if let Some(config) = env
            .storage()
            .instance()
            .get::<DataKey, FeeConfig>(&DataKey::FeeConfig)
        {
            return Ok(config);
        }
        let fee_recipient: Address = env
            .storage()
            .instance()
            .get(&DataKey::Treasury)
            .ok_or(EscrowError::NotInitialized)?;
        let fee_bps: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0);
        Ok(FeeConfig {
            fee_recipient,
            fee_bps,
            pending_fee_change: None,
        })
    }

    /// Appends an escrow ID to a bounded payer or beneficiary index page.
    fn append_escrow_index(
        env: &Env,
        address: &Address,
        escrow_id: u64,
        is_payer: bool,
    ) -> Result<(), EscrowError> {
        let count_key = if is_payer {
            DataKey::EscrowPayerIndexCount(address.clone())
        } else {
            DataKey::EscrowBeneficiaryIndexCount(address.clone())
        };

        let count: u64 = env.storage().persistent().get(&count_key).unwrap_or(0);
        let next_count = count
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        let page_number = count / u64::from(MAX_PAGE_SIZE);
        let page_key = if is_payer {
            DataKey::EscrowPayerIndex(address.clone(), page_number)
        } else {
            DataKey::EscrowBeneficiaryIndex(address.clone(), page_number)
        };

        let mut ids: Vec<u64> = env
            .storage()
            .persistent()
            .get(&page_key)
            .unwrap_or(Vec::new(env));

        ids.push_back(escrow_id);

        env.storage().persistent().set(&page_key, &ids);
        env.storage().persistent().set(&count_key, &next_count);

        env.storage().persistent().extend_ttl(
            &page_key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.storage().persistent().extend_ttl(
            &count_key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        Ok(())
    }

    /// Enforces admin-configured minimum/maximum escrow lock duration bounds.
    /// A bound of zero disables that side of the check.
    fn validate_lock_duration(env: &Env, lock_duration: u64) -> Result<(), EscrowError> {
        let min_secs: u64 = env
            .storage()
            .instance()
            .get(&DataKey::MinLockDuration)
            .unwrap_or(0);
        let max_secs: u64 = env
            .storage()
            .instance()
            .get(&DataKey::MaxLockDuration)
            .unwrap_or(0);

        if min_secs > 0 && lock_duration < min_secs {
            return Err(EscrowError::InvalidLockDurationBounds);
        }
        if max_secs > 0 && lock_duration > max_secs {
            return Err(EscrowError::InvalidLockDurationBounds);
        }
        Ok(())
    }

    fn check_is_admin(env: &Env, account: &Address) -> bool {
        if let Some(primary_admin) = env
            .storage()
            .instance()
            .get::<DataKey, Address>(&DataKey::Admin)
        {
            if *account == primary_admin {
                return true;
            }
        }

        env.storage()
            .instance()
            .get::<DataKey, bool>(&DataKey::AdminRegistry(account.clone()))
            .unwrap_or(false)
    }

    /// Stored emergency-pause record, normalized for auto-expiry (Issue 46):
    /// once the expiration timestamp has passed the contract is active again
    /// (`paused == false`) even though the record is retained for audit.
    fn emergency_pause_state(env: &Env) -> EmergencyPauseState {
        let mut state: EmergencyPauseState = env
            .storage()
            .instance()
            .get(&DataKey::EmergencyPauseState)
            .unwrap_or(EmergencyPauseState {
                paused: false,
                initiator: None,
                expiration_timestamp: 0,
            });
        if state.paused && env.ledger().timestamp() >= state.expiration_timestamp {
            state.paused = false;
        }
        state
    }

    /// Circuit-breaker guard for new escrow creation (Issue 46). Refunds,
    /// releases, and other exits deliberately do not call this so emergency
    /// refunds remain operational while paused.
    /// Lock-duration bounds guard: rejects durations outside the
    /// admin-configured minimum/maximum (a stored bound of 0 disables that
    /// side), matching `set_lock_duration_bounds`.
    fn validate_lock_duration(env: &Env, lock_duration: u64) -> Result<(), EscrowError> {
        let min_secs: u64 = env
            .storage()
            .instance()
            .get(&DataKey::MinLockDuration)
            .unwrap_or(0);
        let max_secs: u64 = env
            .storage()
            .instance()
            .get(&DataKey::MaxLockDuration)
            .unwrap_or(0);
        if (min_secs > 0 && lock_duration < min_secs) || (max_secs > 0 && lock_duration > max_secs)
        {
            return Err(EscrowError::InvalidExtension);
        }
        Ok(())
    }

    fn ensure_not_paused(env: &Env) -> Result<(), EscrowError> {
        if Self::emergency_pause_state(env).paused {
            return Err(EscrowError::ContractPaused);
        }
        Ok(())
    }

    /// Minimum-amount floor guard (Issue 266). A stored floor of 0 (or no
    /// floor configured) disables the check, preserving prior behaviour.
    fn ensure_min_token_amount(
        env: &Env,
        token: &Address,
        amount: i128,
    ) -> Result<(), EscrowError> {
        let min_amount: i128 = env
            .storage()
            .instance()
            .get(&DataKey::MinTokenAmount(token.clone()))
            .unwrap_or(0);
        if amount < min_amount {
            return Err(EscrowError::BelowMinimumAmount);
        }
        Ok(())
    }

    fn is_rate_within_limit(
        env: &Env,
        escrow_id: u64,
        record: &EscrowRecord,
    ) -> Result<bool, EscrowError> {
        let terms: Option<EscrowTerms> = env
            .storage()
            .persistent()
            .get(&DataKey::EscrowTerms(escrow_id));
        let Some(committed_rate) = terms.and_then(|terms| terms.committed_rate) else {
            return Ok(true);
        };
        let oracle: Address = env
            .storage()
            .instance()
            .get(&DataKey::RateOracle)
            .ok_or(EscrowError::NotInitialized)?;
        let max_deviation_bps: u32 = env
            .storage()
            .instance()
            .get(&DataKey::MaxRateDeviationBps)
            .ok_or(EscrowError::NotInitialized)?;
        let execution_rate = RateOracleClient::new(env, &oracle).get_rate(&record.token);
        if execution_rate <= 0 {
            return Err(EscrowError::InvalidOracleRate);
        }
        let difference = if execution_rate >= committed_rate {
            execution_rate
                .checked_sub(committed_rate)
                .ok_or(EscrowError::ArithmeticOverflow)?
        } else {
            committed_rate
                .checked_sub(execution_rate)
                .ok_or(EscrowError::ArithmeticOverflow)?
        };
        let deviation = difference
            .checked_mul(BPS_DIVISOR)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let allowed = committed_rate
            .checked_mul(i128::from(max_deviation_bps))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        Ok(deviation <= allowed)
    }

    /// Commutatively hashes two 32-byte Merkle nodes using SHA-256 by ordering
    /// the pair lexicographically (`min(left, right) || max(left, right)`).
    fn hash_merkle_pair(env: &Env, left: &BytesN<32>, right: &BytesN<32>) -> BytesN<32> {
        let left_arr = left.to_array();
        let right_arr = right.to_array();
        let mut combined = [0u8; 64];
        if left_arr <= right_arr {
            combined[..32].copy_from_slice(&left_arr);
            combined[32..].copy_from_slice(&right_arr);
        } else {
            combined[..32].copy_from_slice(&right_arr);
            combined[32..].copy_from_slice(&left_arr);
        }
        env.crypto()
            .sha256(&Bytes::from_array(env, &combined))
            .into()
    }

    /// Resolves the active beneficiary whitelist Merkle root for `token`.
    /// A corridor-specific root (`CorridorMerkleRoot(token)`) takes precedence
    /// over the contract-wide default (`BeneficiaryMerkleRoot`).
    fn get_active_merkle_root(env: &Env, token: &Address) -> Option<BytesN<32>> {
        if let Some(corridor_root) = env
            .storage()
            .instance()
            .get::<DataKey, BytesN<32>>(&DataKey::CorridorMerkleRoot(token.clone()))
        {
            return Some(corridor_root);
        }
        env.storage()
            .instance()
            .get::<DataKey, BytesN<32>>(&DataKey::BeneficiaryMerkleRoot)
    }

    /// Enforces Merkle-proof beneficiary membership whenever the target corridor
    /// has an active Merkle root configured.
    fn validate_corridor_beneficiary(
        env: &Env,
        token: &Address,
        beneficiary: &Address,
        merkle_proof: Option<&Vec<BytesN<32>>>,
    ) -> Result<(), EscrowError> {
        if let Some(root) = Self::get_active_merkle_root(env, token) {
            let proof = merkle_proof.ok_or(EscrowError::Unauthorized)?;
            let leaf = Self::compute_beneficiary_leaf(env.clone(), beneficiary.clone());
            if !Self::verify_merkle_proof(env.clone(), leaf, proof.clone(), root) {
                return Err(EscrowError::Unauthorized);
            }
        }
        Ok(())
    }

    fn is_zero_address(env: &Env, address: &Address) -> bool {
        let zero_account = Address::from_str(
            env,
            "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
        );
        let zero_contract = Address::from_str(
            env,
            "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABSC4",
        );
        address == &zero_account || address == &zero_contract
    }

    /// Persists an `EscrowRecord` after stamping `last_ledger_sequence` with the
    /// current Soroban ledger sequence number (Issue 68).
    fn increment_escrow_status_count(
        env: &Env,
        status: EscrowStatus,
        amount: u64,
    ) -> Result<(), EscrowError> {
        let key = DataKey::EscrowStatusCount(status);
        let current: u64 = env.storage().instance().get(&key).unwrap_or(0);
        let updated = current
            .checked_add(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().instance().set(&key, &updated);
        Ok(())
    }

    fn transition_escrow_status(
        env: &Env,
        record: &mut EscrowRecord,
        next_status: EscrowStatus,
    ) -> Result<(), EscrowError> {
        if record.status == next_status {
            return Ok(());
        }

        let previous_key = DataKey::EscrowStatusCount(record.status.clone());
        let previous_count: u64 = env.storage().instance().get(&previous_key).unwrap_or(0);
        // A zero count can occur when upgrading a deployment created before
        // status counters existed. Preserve transition availability in that case.
        if previous_count > 0 {
            env.storage()
                .instance()
                .set(&previous_key, &(previous_count - 1));
        }

        Self::increment_escrow_status_count(env, next_status.clone(), 1)?;
        record.status = next_status;
        Ok(())
    }

    /// Extends a persistent entry's TTL using the shared threshold/amount.
    ///
    /// Every persistent write must be paired with this so auxiliary escrow
    /// entries (terms, hashlock, secondary beneficiary, settlement
    /// proposal, rate-dispute flag) cannot expire while the escrow they
    /// belong to is still live.
    fn extend_persistent_ttl(env: &Env, key: &DataKey) {
        env.storage().persistent().extend_ttl(
            key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
    }

    fn save_escrow_record(env: &Env, escrow_id: u64, record: &mut EscrowRecord) {
        record.last_ledger_sequence = env.ledger().sequence();
        let key = DataKey::Escrow(escrow_id);
        env.storage().persistent().set(&key, record);
        Self::extend_persistent_ttl(env, &key);
    }

    /// Marks an escrow as rate-disputed and extends the flag's TTL so it
    /// outlives the escrow record it annotates.
    fn mark_rate_dispute(env: &Env, escrow_id: u64) {
        let key = DataKey::RateDispute(escrow_id);
        env.storage().persistent().set(&key, &true);
        Self::extend_persistent_ttl(env, &key);
    }

    /// Clears temporary dispute and hashlock auxiliary keys once an escrow reaches `Refunded`.
    fn clear_refund_auxiliary_keys(env: &Env, escrow_id: u64) {
        let persistent = env.storage().persistent();
        let rate_dispute_key = DataKey::RateDispute(escrow_id);
        if persistent.has(&rate_dispute_key) {
            persistent.remove(&rate_dispute_key);
        }
        let hashlock_key = DataKey::Hashlock(escrow_id);
        if persistent.has(&hashlock_key) {
            persistent.remove(&hashlock_key);
        }
    }

    /// Emits a standardized Soroban SDK v22 indexed contract event for escrow
    /// lifecycle transitions to support uniform downstream ingestion.
    ///
    /// Topic array: `[Symbol("Escrow"), Symbol(action), escrow_id: u64, token: Address, amount: i128]`
    /// Data payload: `(payer: Address, counterparty: Address, profile_hash: BytesN<32>)`
    #[allow(clippy::too_many_arguments)]
    fn emit_escrow_event(
        env: &Env,
        action: &str,
        escrow_id: u64,
        token: &Address,
        amount: i128,
        payer: &Address,
        counterparty: &Address,
        profile_hash: &BytesN<32>,
    ) {
        let mut topics: Vec<Val> = Vec::new(env);
        topics.push_back(Symbol::new(env, EVENT_NAMESPACE_ESCROW).into_val(env));
        topics.push_back(Symbol::new(env, action).into_val(env));
        topics.push_back(escrow_id.into_val(env));
        topics.push_back(token.clone().into_val(env));
        topics.push_back(amount.into_val(env));

        env.events().publish(
            topics,
            (payer.clone(), counterparty.clone(), profile_hash.clone()),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn create_escrow_internal(
        env: Env,
        payer: Address,
        beneficiary: Address,
        token: Address,
        amount: i128,
        profile_hash: BytesN<32>,
        lock_duration: u64,
        merkle_proof: Option<Vec<BytesN<32>>>,
    ) -> Result<u64, EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        payer.require_auth();

        Self::validate_lock_duration(&env, lock_duration)?;

        if amount <= 0 {
            return Err(EscrowError::ZeroAmount);
        }

        // Emergency circuit breaker (Issue 46) and per-token minimum
        // escrow floor (Issue 266). This internal path backs
        // `create_escrow`, `create_escrow_with_proof`, and
        // `create_escrow_with_params`.
        Self::ensure_not_paused(&env)?;
        Self::ensure_min_token_amount(&env, &token, amount)?;

        if !Self::is_token_whitelisted(env.clone(), token.clone()) {
            return Err(EscrowError::TokenNotWhitelisted);
        }

        if !Self::is_allow_clawback_tokens(env.clone())
            && Self::is_token_clawback_enabled(env.clone(), token.clone())
        {
            return Err(EscrowError::ClawbackNotAllowed);
        }

        // --- Merkle-Proof Beneficiary Whitelist Check (Issue 54) ---
        Self::validate_corridor_beneficiary(&env, &token, &beneficiary, merkle_proof.as_ref())?;

        // --- Rate-Limiting Volume Governor Check (Issue 57) ---
        let current_time = env.ledger().timestamp();
        let mut tracker: VolumeTracker = env
            .storage()
            .instance()
            .get(&DataKey::TokenVolumeTracker(token.clone()))
            .unwrap_or(VolumeTracker {
                window_start: current_time,
                volume: 0,
            });

        if current_time >= tracker.window_start.saturating_add(ROLLING_WINDOW_SECONDS) {
            tracker.window_start = current_time;
            tracker.volume = 0;
        }

        let volume_limit = Self::get_token_volume_limit(env.clone(), token.clone());
        if volume_limit > 0 {
            let is_exempt = Self::check_is_admin(&env, &payer)
                || Self::is_institutional_anchor(env.clone(), payer.clone());
            if !is_exempt {
                let projected_volume = tracker
                    .volume
                    .checked_add(amount)
                    .ok_or(EscrowError::ArithmeticOverflow)?;
                if projected_volume > volume_limit {
                    return Err(EscrowError::HourlyVolumeLimitExceeded);
                }
            }
        }

        tracker.volume = tracker
            .volume
            .checked_add(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        env.storage()
            .instance()
            .set(&DataKey::TokenVolumeTracker(token.clone()), &tracker);

        let mut counter: u64 = env
            .storage()
            .instance()
            .get(&DataKey::EscrowCounter)
            .ok_or(EscrowError::NotInitialized)?;

        counter = counter
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        let token_client = token::Client::new(&env, &token);
        token_client.transfer(&payer, &env.current_contract_address(), &amount);

        let current_time = env.ledger().timestamp();
        let unlock_timestamp = current_time
            .checked_add(lock_duration)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        let mut record = EscrowRecord {
            payer: payer.clone(),
            beneficiary: beneficiary.clone(),
            token: token.clone(),
            amount,
            profile_hash: profile_hash.clone(),
            status: EscrowStatus::Funded,
            unlock_timestamp,
            last_ledger_sequence: env.ledger().sequence(),
        };

        Self::increment_escrow_status_count(&env, EscrowStatus::Funded, 1)?;
        Self::save_escrow_record(&env, counter, &mut record);

        Self::append_escrow_index(&env, &payer, counter, true)?;
        Self::append_escrow_index(&env, &beneficiary, counter, false)?;

        let terms_key = DataKey::EscrowTerms(counter);
        env.storage().persistent().set(
            &terms_key,
            &EscrowTerms {
                created_at: current_time,
                cancellation_penalty_bps: 0,
                referrer: None,
                committed_rate: None,
                hashlock: None,
                secondary_beneficiary: None,
            },
        );
        Self::bump_escrow_ttl(
            env.clone(),
            counter,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;

        env.storage()
            .instance()
            .set(&DataKey::EscrowCounter, &counter);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (symbol_short!("created"), counter),
            (payer.clone(), amount, profile_hash.clone()),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_CREATED,
            counter,
            &token,
            amount,
            &payer,
            &beneficiary,
            &profile_hash,
        );

        Ok(counter)
    }

    fn accumulate_transfer(
        transfers: &mut Vec<(Address, Address, i128)>,
        first: &Address,
        second: &Address,
        delta: i128,
    ) -> Result<(), EscrowError> {
        if delta == 0 {
            return Ok(());
        }
        let len = transfers.len();
        for idx in 0..len {
            let (k1, k2, existing) = transfers.get(idx).ok_or(EscrowError::StorageCorrupted)?;
            if k1 == *first && k2 == *second {
                let updated = existing
                    .checked_add(delta)
                    .ok_or(EscrowError::ArithmeticOverflow)?;
                transfers.set(idx, (k1, k2, updated));
                return Ok(());
            }
        }
        transfers.push_back((first.clone(), second.clone(), delta));
        Ok(())
    }

    fn consume_token_balance(
        env: &Env,
        balances: &mut Vec<(Address, i128)>,
        token: &Address,
        requested: i128,
    ) -> (i128, i128) {
        let len = balances.len();
        for idx in 0..len {
            let (tok, remaining) = balances
                .get(idx)
                .unwrap_or_else(|| panic_with_error!(env, EscrowError::StorageCorrupted));
            if tok == *token {
                return if remaining < requested {
                    let deficit = requested - remaining;
                    balances.set(idx, (tok, 0));
                    (remaining, deficit)
                } else {
                    balances.set(idx, (tok, remaining - requested));
                    (requested, 0)
                };
            }
        }
        let current = token::Client::new(env, token).balance(&env.current_contract_address());
        if current < requested {
            let deficit = requested - current;
            balances.push_back((token.clone(), 0));
            (current, deficit)
        } else {
            balances.push_back((token.clone(), current - requested));
            (requested, 0)
        }
    }

    /// Computes the protocol fee and referral share for a release amount.
    ///
    /// Both divisions truncate toward zero, matching the original inline
    /// calculations: `fee = amount * fee_bps / 10_000`, and the referrer
    /// receives 20% of that fee when one is configured. Returns
    /// `(fee_amount, referral_fee)`.
    #[inline]
    fn compute_fee_and_referrer(
        amount: i128,
        fee_bps: u32,
        has_referrer: bool,
    ) -> Result<(i128, i128), EscrowError> {
        Self::compute_fee_and_referrer_core(amount, fee_bps, has_referrer)
    }

    /// Out-of-line body shared by every release entrypoint so the fee math is
    /// emitted once in the WASM binary instead of duplicated at each call site.
    #[inline(never)]
    fn compute_fee_and_referrer_core(
        amount: i128,
        fee_bps: u32,
        has_referrer: bool,
    ) -> Result<(i128, i128), EscrowError> {
        let fee_amount = amount
            .checked_mul(fee_bps as i128)
            .ok_or(EscrowError::ArithmeticOverflow)?
            / BPS_DIVISOR;
        let referral_fee = if has_referrer {
            fee_amount
                .checked_mul(20)
                .ok_or(EscrowError::ArithmeticOverflow)?
                / 100
        } else {
            0
        };
        Ok((fee_amount, referral_fee))
    }

    fn batch_release_internal(
        env: Env,
        caller: Address,
        anchor_override: Option<Address>,
        escrow_ids: Vec<u64>,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();

        let count = escrow_ids.len();
        if count == 0 {
            return Err(EscrowError::EmptyDisbursement);
        }
        if count > MAX_BATCH_SIZE {
            return Err(EscrowError::TooManyDisbursements);
        }

        let caller_is_admin = Self::check_is_admin(&env, &caller);

        // Pre-validation pass: reject duplicates, missing escrows, unauthorized
        // callers, or non-funded states before mutating state or moving funds.
        let mut records: Vec<(u64, EscrowRecord)> = Vec::new(&env);
        for i in 0..count {
            let escrow_id = escrow_ids.get(i).ok_or(EscrowError::StorageCorrupted)?;
            for j in 0..i {
                if escrow_ids.get(j).ok_or(EscrowError::StorageCorrupted)? == escrow_id {
                    return Err(EscrowError::DuplicateEscrowId);
                }
            }

            let record: EscrowRecord = env
                .storage()
                .persistent()
                .get(&DataKey::Escrow(escrow_id))
                .ok_or(EscrowError::EscrowNotFound)?;

            if caller != record.payer && !caller_is_admin {
                return Err(EscrowError::Unauthorized);
            }

            if record.status != EscrowStatus::Funded {
                return Err(EscrowError::InvalidStatus);
            }

            records.push_back((escrow_id, record));
        }

        let fee_bps: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0);
        let treasury: Address = env
            .storage()
            .instance()
            .get(&DataKey::Treasury)
            .ok_or(EscrowError::NotInitialized)?;

        let mut remaining_balances: Vec<(Address, i128)> = Vec::new(&env);
        let mut transfers: Vec<(Address, Address, i128)> = Vec::new(&env);
        let mut released_count: u32 = 0;

        let clawback_topic = Symbol::new(&env, "ClawbackHandled");
        let rate_dispute_topic = Symbol::new(&env, "rate_dispute");
        let disbursed_topic = Symbol::new(&env, "disbursed");

        // Effects pass: compute fees/payouts and finalize escrow records before
        // executing any external token transfers.
        for item in records.iter() {
            let (escrow_id, mut record) = item;

            if !Self::is_rate_within_limit(&env, escrow_id, &record)? {
                Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disputed)?;
                Self::save_escrow_record(&env, escrow_id, &mut record);
                Self::mark_rate_dispute(&env, escrow_id);
                env.events().publish(
                    (rate_dispute_topic.clone(), escrow_id),
                    record.profile_hash.clone(),
                );
                Self::bump_escrow_ttl(
                    env.clone(),
                    escrow_id,
                    PERSISTENT_EXTEND_TTL_THRESHOLD,
                    PERSISTENT_EXTEND_TTL_AMOUNT,
                )?;
                Self::emit_escrow_event(
                    &env,
                    EVENT_ACTION_DISPUTED,
                    escrow_id,
                    &record.token,
                    record.amount,
                    &record.payer,
                    &record.beneficiary,
                    &record.profile_hash,
                );
                continue;
            }

            let (distributable_amount, deficit) = Self::consume_token_balance(
                &env,
                &mut remaining_balances,
                &record.token,
                record.amount,
            );
            if deficit > 0 {
                env.events().publish(
                    (clawback_topic.clone(), record.token.clone()),
                    (escrow_id, deficit),
                );
            }

            let terms: Option<EscrowTerms> = env
                .storage()
                .persistent()
                .get(&DataKey::EscrowTerms(escrow_id));
            let referrer = terms.and_then(|t| t.referrer);
            let (fee_amount, referral_fee) =
                Self::compute_fee_and_referrer(distributable_amount, fee_bps, referrer.is_some())?;
            let treasury_fee = fee_amount
                .checked_sub(referral_fee)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            let payout_amount = distributable_amount
                .checked_sub(fee_amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;

            if treasury_fee > 0 {
                Self::accumulate_transfer(&mut transfers, &record.token, &treasury, treasury_fee)?;
            }
            if referral_fee > 0 {
                if let Some(ref_addr) = referrer {
                    Self::accumulate_transfer(
                        &mut transfers,
                        &record.token,
                        &ref_addr,
                        referral_fee,
                    )?;
                }
            }
            let recipient = anchor_override
                .clone()
                .unwrap_or_else(|| record.beneficiary.clone());
            if payout_amount > 0 {
                Self::accumulate_transfer(
                    &mut transfers,
                    &record.token,
                    &recipient,
                    payout_amount,
                )?;
            }

            Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disbursed)?;
            Self::save_escrow_record(&env, escrow_id, &mut record);
            Self::bump_escrow_ttl(
                env.clone(),
                escrow_id,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            )?;

            env.events().publish(
                (disbursed_topic.clone(), escrow_id),
                (record.profile_hash.clone(), payout_amount),
            );
            Self::emit_escrow_event(
                &env,
                EVENT_ACTION_RELEASED,
                escrow_id,
                &record.token,
                payout_amount,
                &record.payer,
                &recipient,
                &record.profile_hash,
            );
            released_count += 1;
        }

        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        // Interactions pass: execute aggregated transfers per (token, recipient).
        let contract_address = env.current_contract_address();
        for transfer in transfers.iter() {
            let (token_addr, recipient, amount) = transfer;
            if amount > 0 {
                token::Client::new(&env, &token_addr).transfer(
                    &contract_address,
                    &recipient,
                    &amount,
                );
            }
        }

        env.events().publish(
            (Symbol::new(&env, "batch_released"), released_count),
            caller,
        );

        Ok(())
    }
}

#[contractimpl]
impl EscrowGate {
    pub fn init(
        env: Env,
        admin: Address,
        treasury: Address,
        fee_bps: u32,
    ) -> Result<(), EscrowError> {
        if env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::AlreadyInitialized);
        }
        if fee_bps > MAX_FEE_BPS {
            return Err(EscrowError::InvalidBps);
        }

        admin.require_auth();

        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage()
            .instance()
            .set(&DataKey::AdminRegistry(admin.clone()), &true);
        env.storage().instance().set(&DataKey::AdminCount, &1u32);
        env.storage().instance().set(&DataKey::Treasury, &treasury);
        env.storage().instance().set(&DataKey::FeeBps, &fee_bps);
        env.storage().instance().set(
            &DataKey::FeeConfig,
            &FeeConfig {
                fee_recipient: treasury.clone(),
                fee_bps,
                pending_fee_change: None,
            },
        );
        env.storage().instance().set(&DataKey::EscrowCounter, &0u64);
        env.storage()
            .instance()
            .set(&DataKey::EscrowStatusCount(EscrowStatus::Funded), &0u64);
        env.storage()
            .instance()
            .set(&DataKey::EscrowStatusCount(EscrowStatus::Disbursed), &0u64);
        env.storage()
            .instance()
            .set(&DataKey::EscrowStatusCount(EscrowStatus::Refunded), &0u64);
        env.storage()
            .instance()
            .set(&DataKey::EscrowStatusCount(EscrowStatus::Disputed), &0u64);
        env.storage().instance().set(&DataKey::StreamCounter, &0u64);
        env.storage()
            .instance()
            .set(&DataKey::ContractVersion, &1u32);
        env.storage()
            .instance()
            .set(&DataKey::AllowClawbackTokens, &true);
        env.storage()
            .instance()
            .set(&DataKey::KeeperBountyBps, &0u32);
        env.storage()
            .instance()
            .set(&DataKey::ProposalCounter, &0u64);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        Ok(())
    }

    /// Proactively renews the TTL of every persistent storage entry owned by an
    /// escrow so long-running escrows are not evicted by Soroban archival.
    ///
    /// Entries are only extended when they exist, and `extend_to` must be at
    /// least `threshold`. Returns `EscrowNotFound` for unknown escrow IDs.
    pub fn bump_escrow_ttl(
        env: Env,
        escrow_id: u64,
        threshold: u32,
        extend_to: u32,
    ) -> Result<(), EscrowError> {
        if extend_to == 0 || extend_to < threshold {
            return Err(EscrowError::InvalidExtension);
        }

        let escrow_key = DataKey::Escrow(escrow_id);
        if !env.storage().persistent().has(&escrow_key) {
            return Err(EscrowError::EscrowNotFound);
        }
        env.storage()
            .persistent()
            .extend_ttl(&escrow_key, threshold, extend_to);

        let terms_key = DataKey::EscrowTerms(escrow_id);
        if env.storage().persistent().has(&terms_key) {
            env.storage()
                .persistent()
                .extend_ttl(&terms_key, threshold, extend_to);
        }

        let hashlock_key = DataKey::Hashlock(escrow_id);
        if env.storage().persistent().has(&hashlock_key) {
            env.storage()
                .persistent()
                .extend_ttl(&hashlock_key, threshold, extend_to);
        }

        let secondary_key = DataKey::SecondaryBeneficiary(escrow_id);
        if env.storage().persistent().has(&secondary_key) {
            env.storage()
                .persistent()
                .extend_ttl(&secondary_key, threshold, extend_to);
        }

        Ok(())
    }

    /// Permissionless maintenance entrypoint that renews the contract instance
    /// TTL. Any keeper may call it; the keeper must authorize its own address.
    pub fn extend_contract_instance(env: Env, keeper: Address) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        keeper.require_auth();

        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "instance_extended"), keeper),
            INSTANCE_EXTEND_TTL_AMOUNT,
        );

        Ok(())
    }

    /// Sets admin-configurable minimum and maximum escrow lock duration bounds.
    /// A bound of `0` disables that side of the validation.
    pub fn set_lock_duration_bounds(
        env: Env,
        caller: Address,
        min_secs: u64,
        max_secs: u64,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        if min_secs > 0 && max_secs > 0 && min_secs > max_secs {
            return Err(EscrowError::InvalidExtension);
        }

        env.storage()
            .instance()
            .set(&DataKey::MinLockDuration, &min_secs);
        env.storage()
            .instance()
            .set(&DataKey::MaxLockDuration, &max_secs);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "lock_bounds_set"), caller),
            (min_secs, max_secs),
        );

        Ok(())
    }

    pub fn create_escrow(
        env: Env,
        payer: Address,
        beneficiary: Address,
        token: Address,
        amount: i128,
        profile_hash: BytesN<32>,
        lock_duration: u64,
    ) -> Result<u64, EscrowError> {
        Self::create_escrow_internal(
            env,
            payer,
            beneficiary,
            token,
            amount,
            profile_hash,
            lock_duration,
            None,
        )
    }

    /// Creates an escrow while supplying a SHA-256 Merkle inclusion proof for
    /// `beneficiary` against the corridor's restricted whitelist root.
    #[allow(clippy::too_many_arguments)]
    pub fn create_escrow_with_proof(
        env: Env,
        payer: Address,
        beneficiary: Address,
        token: Address,
        amount: i128,
        profile_hash: BytesN<32>,
        lock_duration: u64,
        merkle_proof: Vec<BytesN<32>>,
    ) -> Result<u64, EscrowError> {
        Self::create_escrow_internal(
            env,
            payer,
            beneficiary,
            token,
            amount,
            profile_hash,
            lock_duration,
            Some(merkle_proof),
        )
    }

    pub fn configure_rate_oracle(
        env: Env,
        caller: Address,
        oracle: Address,
        max_deviation_bps: u32,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if max_deviation_bps > 10_000 {
            return Err(EscrowError::InvalidBps);
        }
        env.storage().instance().set(&DataKey::RateOracle, &oracle);
        env.storage()
            .instance()
            .set(&DataKey::MaxRateDeviationBps, &max_deviation_bps);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);
        env.events().publish(
            (Symbol::new(&env, "rate_oracle_set"), caller),
            (oracle, max_deviation_bps),
        );
        Ok(())
    }

    /// Rejects a secondary beneficiary that would create a circular fallback
    /// payout: the contract itself, the payer, or the primary beneficiary.
    fn validate_secondary_beneficiary(
        env: &Env,
        payer: &Address,
        primary_beneficiary: &Address,
        secondary_beneficiary: &Address,
    ) -> Result<(), EscrowError> {
        if *secondary_beneficiary == env.current_contract_address()
            || *secondary_beneficiary == *payer
            || *secondary_beneficiary == *primary_beneficiary
        {
            return Err(EscrowError::InvalidDisbursementAmount);
        }
        Ok(())
    }

    pub fn create_escrow_with_params(
        env: Env,
        params: EscrowInitParams,
    ) -> Result<u64, EscrowError> {
        if params.cancellation_penalty_bps > 10_000 {
            return Err(EscrowError::InvalidBps);
        }
        if params.committed_rate.is_some_and(|rate| rate <= 0) {
            return Err(EscrowError::InvalidCommittedRate);
        }
        if let Some(secondary) = params.secondary_beneficiary.as_ref() {
            Self::validate_secondary_beneficiary(
                &env,
                &params.payer,
                &params.beneficiary,
                secondary,
            )?;
        }

        let escrow_id = Self::create_escrow(
            env.clone(),
            params.payer,
            params.beneficiary,
            params.token,
            params.amount,
            params.profile_hash,
            params.lock_duration,
        )?;
        let key = DataKey::EscrowTerms(escrow_id);
        let mut terms: EscrowTerms = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;
        terms.cancellation_penalty_bps = params.cancellation_penalty_bps;
        terms.referrer = params.referrer;
        terms.committed_rate = params.committed_rate;
        terms.hashlock = params.hashlock.clone();
        terms.secondary_beneficiary = params.secondary_beneficiary.clone();
        env.storage().persistent().set(&key, &terms);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        if let Some(hashlock) = params.hashlock {
            let h_key = DataKey::Hashlock(escrow_id);
            env.storage().persistent().set(&h_key, &hashlock);
            env.storage().persistent().extend_ttl(
                &h_key,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            );
        }

        if let Some(secondary) = params.secondary_beneficiary {
            let s_key = DataKey::SecondaryBeneficiary(escrow_id);
            env.storage().persistent().set(&s_key, &secondary);
            env.storage().persistent().extend_ttl(
                &s_key,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            );
        }

        Self::bump_escrow_ttl(
            env.clone(),
            escrow_id,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;

        Ok(escrow_id)
    }

    pub fn update_beneficiary(
        env: Env,
        escrow_id: u64,
        caller: Address,
        new_beneficiary: Address,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if caller != record.payer {
            return Err(EscrowError::Unauthorized);
        }

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        if Self::is_zero_address(&env, &new_beneficiary) {
            return Err(EscrowError::ZeroAddress);
        }

        if new_beneficiary == record.beneficiary {
            return Err(EscrowError::BeneficiaryUnchanged);
        }

        let old_beneficiary = record.beneficiary.clone();
        record.beneficiary = new_beneficiary.clone();
        Self::save_escrow_record(&env, escrow_id, &mut record);

        Self::append_escrow_index(&env, &new_beneficiary, escrow_id, false)?;

        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "beneficiary_updated"), escrow_id),
            (old_beneficiary, new_beneficiary),
        );

        Ok(())
    }

    pub fn cancel_escrow(env: Env, escrow_id: u64, payer: Address) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;
        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }
        if payer != record.payer {
            return Err(EscrowError::Unauthorized);
        }
        payer.require_auth();

        let now = env.ledger().timestamp();
        if now >= record.unlock_timestamp {
            return Err(EscrowError::UnlockTimePassed);
        }
        let terms: EscrowTerms = env
            .storage()
            .persistent()
            .get(&DataKey::EscrowTerms(escrow_id))
            .unwrap_or(EscrowTerms {
                created_at: now,
                cancellation_penalty_bps: 0,
                referrer: None,
                committed_rate: None,
                hashlock: None,
                secondary_beneficiary: None,
            });
        let duration = record
            .unlock_timestamp
            .checked_sub(terms.created_at)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let elapsed = now
            .checked_sub(terms.created_at)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let denominator = BPS_DIVISOR
            .checked_mul(i128::from(duration))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let penalty = record
            .amount
            .checked_mul(i128::from(terms.cancellation_penalty_bps))
            .and_then(|value| value.checked_mul(i128::from(elapsed)))
            .ok_or(EscrowError::ArithmeticOverflow)?
            / denominator;
        let refund = record
            .amount
            .checked_sub(penalty)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Refunded)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        Self::clear_refund_auxiliary_keys(&env, escrow_id);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        let token_client = token::Client::new(&env, &record.token);
        if penalty > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.beneficiary,
                &penalty,
            );
        }
        if refund > 0 {
            token_client.transfer(&env.current_contract_address(), &record.payer, &refund);
        }
        env.events().publish(
            (Symbol::new(&env, "cancelled"), escrow_id),
            (penalty, refund),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_REFUNDED,
            escrow_id,
            &record.token,
            refund,
            &record.payer,
            &record.beneficiary,
            &record.profile_hash,
        );
        Ok(())
    }

    pub fn create_stream(
        env: Env,
        payer: Address,
        beneficiary: Address,
        token: Address,
        rate_per_second: i128,
        duration: u64,
    ) -> Result<u64, EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        payer.require_auth();
        if rate_per_second <= 0 || duration == 0 {
            return Err(EscrowError::InvalidStreamParams);
        }
        if !Self::is_token_whitelisted(env.clone(), token.clone()) {
            return Err(EscrowError::TokenNotWhitelisted);
        }
        if !Self::is_allow_clawback_tokens(env.clone())
            && Self::is_token_clawback_enabled(env.clone(), token.clone())
        {
            return Err(EscrowError::ClawbackNotAllowed);
        }
        let amount = rate_per_second
            .checked_mul(i128::from(duration))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let current_time = env.ledger().timestamp();
        let mut tracker: VolumeTracker = env
            .storage()
            .instance()
            .get(&DataKey::TokenVolumeTracker(token.clone()))
            .unwrap_or(VolumeTracker {
                window_start: current_time,
                volume: 0,
            });
        if current_time >= tracker.window_start.saturating_add(ROLLING_WINDOW_SECONDS) {
            tracker.window_start = current_time;
            tracker.volume = 0;
        }
        let volume_limit = Self::get_token_volume_limit(env.clone(), token.clone());
        if volume_limit > 0
            && !Self::check_is_admin(&env, &payer)
            && !Self::is_institutional_anchor(env.clone(), payer.clone())
        {
            let projected_volume = tracker
                .volume
                .checked_add(amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            if projected_volume > volume_limit {
                return Err(EscrowError::HourlyVolumeLimitExceeded);
            }
        }
        tracker.volume = tracker
            .volume
            .checked_add(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage()
            .instance()
            .set(&DataKey::TokenVolumeTracker(token.clone()), &tracker);
        let start = env.ledger().timestamp();
        let end_time = start
            .checked_add(duration)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let stream_id = env
            .storage()
            .instance()
            .get::<DataKey, u64>(&DataKey::StreamCounter)
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let key = DataKey::Stream(stream_id);
        env.storage().persistent().set(
            &key,
            &EscrowStream {
                payer: payer.clone(),
                beneficiary: beneficiary.clone(),
                token: token.clone(),
                rate_per_second,
                last_withdrawn: start,
                end_time,
                terminated: false,
                withdraw_delegate: None,
                paused_at: None,
                total_paused_secs: 0,
            },
        );
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.storage()
            .instance()
            .set(&DataKey::StreamCounter, &stream_id);
        token::Client::new(&env, &token).transfer(&payer, &env.current_contract_address(), &amount);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);
        env.events().publish(
            (Symbol::new(&env, "stream_created"), stream_id),
            (payer, beneficiary, amount, end_time),
        );
        Ok(stream_id)
    }

    /// Allows the stream beneficiary to authorize or revoke a delegate that may
    /// trigger `stream_withdraw`. Funds always remain payable to the beneficiary.
    pub fn set_stream_delegate(
        env: Env,
        stream_id: u64,
        recipient: Address,
        delegate: Option<Address>,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        let key = DataKey::Stream(stream_id);
        let mut stream: EscrowStream = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;
        if recipient != stream.beneficiary {
            return Err(EscrowError::Unauthorized);
        }
        recipient.require_auth();
        if stream.terminated {
            return Err(EscrowError::InvalidStatus);
        }
        stream.withdraw_delegate = delegate.clone();
        env.storage().persistent().set(&key, &stream);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.events().publish(
            (Symbol::new(&env, "stream_delegate_set"), stream_id),
            (recipient, delegate),
        );
        Ok(())
    }

    /// Pauses a stream's accrual. Only the stream payer may pause it.
    pub fn pause_stream(env: Env, stream_id: u64, caller: Address) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        let key = DataKey::Stream(stream_id);
        let mut stream: EscrowStream = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;
        if caller != stream.payer {
            return Err(EscrowError::Unauthorized);
        }
        caller.require_auth();
        if stream.terminated {
            return Err(EscrowError::InvalidStatus);
        }
        if stream.paused_at.is_some() {
            return Err(EscrowError::InvalidStatus);
        }
        let now = env.ledger().timestamp();
        if now >= stream.end_time {
            return Err(EscrowError::UnlockTimePassed);
        }
        stream.paused_at = Some(now);
        env.storage().persistent().set(&key, &stream);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.events()
            .publish((Symbol::new(&env, "stream_paused"), stream_id), now);
        Ok(())
    }

    /// Resumes a paused stream and extends its end time by the paused interval.
    /// Only the stream payer may resume it.
    pub fn resume_stream(env: Env, stream_id: u64, caller: Address) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        let key = DataKey::Stream(stream_id);
        let mut stream: EscrowStream = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;
        if caller != stream.payer {
            return Err(EscrowError::Unauthorized);
        }
        caller.require_auth();
        if stream.terminated {
            return Err(EscrowError::InvalidStatus);
        }
        let paused_at = stream.paused_at.ok_or(EscrowError::InvalidStatus)?;
        let now = env.ledger().timestamp();
        let paused_duration = now
            .checked_sub(paused_at)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        stream.total_paused_secs = stream
            .total_paused_secs
            .checked_add(paused_duration)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        stream.end_time = stream
            .end_time
            .checked_add(paused_duration)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        stream.last_withdrawn = stream
            .last_withdrawn
            .checked_add(paused_duration)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        stream.paused_at = None;
        env.storage().persistent().set(&key, &stream);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.events().publish(
            (Symbol::new(&env, "stream_resumed"), stream_id),
            (paused_duration, stream.end_time),
        );
        Ok(())
    }

    pub fn stream_withdraw(env: Env, stream_id: u64, caller: Address) -> Result<i128, EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        let key = DataKey::Stream(stream_id);
        let mut stream: EscrowStream = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;
        caller.require_auth();
        let is_beneficiary = caller == stream.beneficiary;
        let is_delegate = stream
            .withdraw_delegate
            .as_ref()
            .is_some_and(|delegate| delegate == &caller);
        if !is_beneficiary && !is_delegate {
            return Err(EscrowError::Unauthorized);
        }
        let now = env.ledger().timestamp();
        let accrual_cutoff = match stream.paused_at {
            Some(paused_at) if paused_at < now => paused_at,
            _ => now,
        };
        let withdraw_until = accrual_cutoff.min(stream.end_time);
        let elapsed = withdraw_until
            .checked_sub(stream.last_withdrawn)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let amount = stream
            .rate_per_second
            .checked_mul(i128::from(elapsed))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if amount == 0 {
            return Ok(0);
        }
        stream.last_withdrawn = withdraw_until;
        env.storage().persistent().set(&key, &stream);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        token::Client::new(&env, &stream.token).transfer(
            &env.current_contract_address(),
            &stream.beneficiary,
            &amount,
        );
        env.events()
            .publish((Symbol::new(&env, "stream_withdrawn"), stream_id), amount);
        Ok(amount)
    }

    pub fn terminate_stream(env: Env, stream_id: u64, payer: Address) -> Result<i128, EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        let key = DataKey::Stream(stream_id);
        let mut stream: EscrowStream = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;
        if stream.terminated {
            return Err(EscrowError::StreamTerminated);
        }
        if payer != stream.payer {
            return Err(EscrowError::Unauthorized);
        }
        payer.require_auth();
        let now = env.ledger().timestamp();
        let effective_now = match stream.paused_at {
            Some(paused_at) if paused_at < now => paused_at,
            _ => now,
        };
        if effective_now >= stream.end_time {
            return Err(EscrowError::UnlockTimePassed);
        }
        let refund = stream
            .rate_per_second
            .checked_mul(i128::from(stream.end_time - effective_now))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        stream.end_time = effective_now;
        stream.terminated = true;
        stream.paused_at = None;
        env.storage().persistent().set(&key, &stream);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        if refund > 0 {
            token::Client::new(&env, &stream.token).transfer(
                &env.current_contract_address(),
                &stream.payer,
                &refund,
            );
        }
        env.events()
            .publish((Symbol::new(&env, "stream_terminated"), stream_id), refund);
        Ok(refund)
    }

    pub fn release_to_anchor(
        env: Env,
        escrow_id: u64,
        caller: Address,
        anchor_disbursement_address: Address,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if caller != record.payer && !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        // Milestone escrows settle only through `release_milestone`.
        if env
            .storage()
            .persistent()
            .has(&DataKey::EscrowMilestones(escrow_id))
        {
            return Err(EscrowError::InvalidStatus);
        }

        if !Self::is_rate_within_limit(&env, escrow_id, &record)? {
            Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disputed)?;
            Self::save_escrow_record(&env, escrow_id, &mut record);
            Self::mark_rate_dispute(&env, escrow_id);
            env.events().publish(
                (Symbol::new(&env, "rate_dispute"), escrow_id),
                record.profile_hash.clone(),
            );
            Self::bump_escrow_ttl(
                env.clone(),
                escrow_id,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            )?;
            Self::emit_escrow_event(
                &env,
                EVENT_ACTION_DISPUTED,
                escrow_id,
                &record.token,
                record.amount,
                &record.payer,
                &record.beneficiary,
                &record.profile_hash,
            );
            return Ok(());
        }

        let token_client = token::Client::new(&env, &record.token);
        let contract_balance = token_client.balance(&env.current_contract_address());
        let mut distributable_amount = record.amount;
        if contract_balance < record.amount {
            let deficit = record.amount - contract_balance;
            distributable_amount = contract_balance;
            env.events().publish(
                (Symbol::new(&env, "ClawbackHandled"), record.token.clone()),
                (escrow_id, deficit),
            );
        }

        let fee_config = Self::load_fee_config(&env)?;
        let fee_bps = fee_config.fee_bps;
        let treasury = fee_config.fee_recipient;

        let terms: Option<EscrowTerms> = env
            .storage()
            .persistent()
            .get(&DataKey::EscrowTerms(escrow_id));
        let has_referrer = terms
            .as_ref()
            .and_then(|terms| terms.referrer.as_ref())
            .is_some();
        let (fee_amount, referral_fee) =
            Self::compute_fee_and_referrer(distributable_amount, fee_bps, has_referrer)?;
        let treasury_fee = fee_amount
            .checked_sub(referral_fee)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let payout_amount = distributable_amount
            .checked_sub(fee_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        if treasury_fee > 0 {
            token_client.transfer(&env.current_contract_address(), &treasury, &treasury_fee);
        }
        if referral_fee > 0 {
            if let Some(referrer) = terms.and_then(|terms| terms.referrer) {
                token_client.transfer(&env.current_contract_address(), &referrer, &referral_fee);
            }
        }

        if payout_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &anchor_disbursement_address,
                &payout_amount,
            );
        }

        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disbursed)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        Self::bump_escrow_ttl(
            env.clone(),
            escrow_id,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "disbursed"), escrow_id),
            (record.profile_hash.clone(), payout_amount),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_RELEASED,
            escrow_id,
            &record.token,
            payout_amount,
            &record.payer,
            &anchor_disbursement_address,
            &record.profile_hash,
        );

        Ok(())
    }

    /// Disburses a funded escrow across multiple bank-account commitments.
    pub fn release_split(
        env: Env,
        escrow_id: u64,
        caller: Address,
        commitments: Vec<DisbursementCommitment>,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if caller != record.payer && !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let leg_count = commitments.len();
        if leg_count == 0 {
            return Err(EscrowError::EmptyDisbursement);
        }
        if leg_count > MAX_DISBURSEMENT_COMMITMENTS {
            return Err(EscrowError::TooManyDisbursements);
        }

        let token_client = token::Client::new(&env, &record.token);
        let contract_address = env.current_contract_address();
        let contract_balance = token_client.balance(&contract_address);
        let mut distributable_base = record.amount;
        if contract_balance < record.amount {
            let deficit = record.amount - contract_balance;
            distributable_base = contract_balance;
            env.events().publish(
                (Symbol::new(&env, "ClawbackHandled"), record.token.clone()),
                (escrow_id, deficit),
            );
        }

        let fee_bps: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0);
        let treasury: Address = env
            .storage()
            .instance()
            .get(&DataKey::Treasury)
            .ok_or(EscrowError::NotInitialized)?;

        let terms: Option<EscrowTerms> = env
            .storage()
            .persistent()
            .get(&DataKey::EscrowTerms(escrow_id));
        let has_referrer = terms
            .as_ref()
            .and_then(|terms| terms.referrer.as_ref())
            .is_some();
        let (fee_amount, referral_fee) =
            Self::compute_fee_and_referrer(distributable_base, fee_bps, has_referrer)?;
        let distributable = distributable_base
            .checked_sub(fee_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        // Validate every leg and the aggregate before moving any funds.
        let mut total: i128 = 0;
        for commitment in commitments.iter() {
            if commitment.amount <= 0 {
                return Err(EscrowError::InvalidDisbursementAmount);
            }
            total = total
                .checked_add(commitment.amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }
        if total != distributable {
            return Err(EscrowError::DisbursementMismatch);
        }

        if !Self::is_rate_within_limit(&env, escrow_id, &record)? {
            Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disputed)?;
            Self::save_escrow_record(&env, escrow_id, &mut record);
            Self::mark_rate_dispute(&env, escrow_id);
            env.events().publish(
                (Symbol::new(&env, "rate_dispute"), escrow_id),
                record.profile_hash.clone(),
            );
            Self::bump_escrow_ttl(
                env.clone(),
                escrow_id,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            )?;
            Self::emit_escrow_event(
                &env,
                EVENT_ACTION_DISPUTED,
                escrow_id,
                &record.token,
                record.amount,
                &record.payer,
                &record.beneficiary,
                &record.profile_hash,
            );
            return Ok(());
        }

        // Effects before interactions: mark the escrow terminal first.
        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disbursed)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        Self::bump_escrow_ttl(
            env.clone(),
            escrow_id,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        let treasury_fee = fee_amount
            .checked_sub(referral_fee)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if treasury_fee > 0 {
            token_client.transfer(&contract_address, &treasury, &treasury_fee);
        }
        if referral_fee > 0 {
            if let Some(referrer) = terms.and_then(|terms| terms.referrer) {
                token_client.transfer(&contract_address, &referrer, &referral_fee);
            }
        }

        let split_topic = Symbol::new(&env, "split_disb");
        for (index, commitment) in commitments.iter().enumerate() {
            token_client.transfer(&contract_address, &commitment.recipient, &commitment.amount);
            env.events().publish(
                (split_topic.clone(), escrow_id, index as u32),
                (
                    commitment.recipient,
                    commitment.amount,
                    commitment.commitment_hash,
                ),
            );
        }

        env.events().publish(
            (Symbol::new(&env, "disbursed"), escrow_id),
            (record.profile_hash.clone(), distributable),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_RELEASED,
            escrow_id,
            &record.token,
            distributable,
            &record.payer,
            &record.beneficiary,
            &record.profile_hash,
        );

        Ok(())
    }

    /// Decentralized refund claiming mechanism with keeper incentive support.
    /// If caller != payer, allocates keeper bounty (bps) to the caller and remainder to payer.
    /// If caller == payer, returns the entire refundable amount to payer.
    pub fn claim_refund(env: Env, escrow_id: u64, caller: Address) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        if env.ledger().timestamp() < record.unlock_timestamp {
            return Err(EscrowError::UnlockTimeNotReached);
        }

        caller.require_auth();

        let token_client = token::Client::new(&env, &record.token);
        let contract_balance = token_client.balance(&env.current_contract_address());
        let mut available_amount = record.amount;
        if contract_balance < record.amount {
            let deficit = record.amount - contract_balance;
            available_amount = contract_balance;
            env.events().publish(
                (Symbol::new(&env, "ClawbackHandled"), record.token.clone()),
                (escrow_id, deficit),
            );
        }

        if caller != record.payer {
            let bounty_bps = Self::get_keeper_bounty_bps(env.clone());
            let bounty = available_amount
                .checked_mul(bounty_bps as i128)
                .ok_or(EscrowError::ArithmeticOverflow)?
                / BPS_DIVISOR;
            let refund_amount = available_amount
                .checked_sub(bounty)
                .ok_or(EscrowError::ArithmeticOverflow)?;

            if bounty > 0 {
                token_client.transfer(&env.current_contract_address(), &caller, &bounty);
            }
            if refund_amount > 0 {
                token_client.transfer(
                    &env.current_contract_address(),
                    &record.payer,
                    &refund_amount,
                );
            }

            env.events().publish(
                (Symbol::new(&env, "keeper_refund"), escrow_id),
                (caller, bounty, record.payer.clone(), refund_amount),
            );
        } else if available_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.payer,
                &available_amount,
            );
        }

        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Refunded)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        Self::clear_refund_auxiliary_keys(&env, escrow_id);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "refunded"), escrow_id), available_amount);
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_REFUNDED,
            escrow_id,
            &record.token,
            available_amount,
            &record.payer,
            &record.beneficiary,
            &record.profile_hash,
        );

        Ok(())
    }

    /// Payer-initiated refund backward compatibility endpoint.
    pub fn refund(env: Env, escrow_id: u64) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let key = DataKey::Escrow(escrow_id);
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        Self::claim_refund(env, escrow_id, record.payer)
    }

    /// Single admin or direct token whitelist setter.
    pub fn set_token_whitelist(
        env: Env,
        caller: Address,
        token: Address,
        whitelisted: bool,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();

        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.storage()
            .instance()
            .set(&DataKey::TokenWhitelisted(token.clone()), &whitelisted);
        env.storage()
            .instance()
            .set(&DataKey::WhitelistActive, &true);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "whitelist"), token), whitelisted);

        Ok(())
    }

    pub fn is_token_whitelisted(env: Env, token: Address) -> bool {
        let is_active: bool = env
            .storage()
            .instance()
            .get(&DataKey::WhitelistActive)
            .unwrap_or(false);

        if !is_active {
            return true;
        }

        env.storage()
            .instance()
            .get(&DataKey::TokenWhitelisted(token))
            .unwrap_or(false)
    }

    // --- Clawback Compatibility Layer (Issue 51) ---

    pub fn set_token_clawback_flag(
        env: Env,
        caller: Address,
        token: Address,
        clawback_enabled: bool,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.storage().instance().set(
            &DataKey::TokenClawbackFlag(token.clone()),
            &clawback_enabled,
        );
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "clawback_flag_set"), token),
            clawback_enabled,
        );

        Ok(())
    }

    pub fn is_token_clawback_enabled(env: Env, token: Address) -> bool {
        env.storage()
            .instance()
            .get(&DataKey::TokenClawbackFlag(token))
            .unwrap_or(false)
    }

    pub fn set_allow_clawback_tokens(
        env: Env,
        caller: Address,
        allowed: bool,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.storage()
            .instance()
            .set(&DataKey::AllowClawbackTokens, &allowed);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "allow_clawback_set"), caller), allowed);

        Ok(())
    }

    pub fn is_allow_clawback_tokens(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&DataKey::AllowClawbackTokens)
            .unwrap_or(true)
    }

    /// Handles an external clawback deduction on an escrow record to keep internal balance aligned.
    pub fn handle_clawback(env: Env, escrow_id: u64, amount: i128) -> Result<(), EscrowError> {
        if amount <= 0 {
            return Err(EscrowError::ZeroAmount);
        }

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let handled_amount = if amount >= record.amount {
            let fully_clawed = record.amount;
            record.amount = 0;
            Self::transition_escrow_status(&env, &mut record, EscrowStatus::Refunded)?;
            fully_clawed
        } else {
            record.amount = record
                .amount
                .checked_sub(amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            amount
        };

        Self::save_escrow_record(&env, escrow_id, &mut record);
        if record.status == EscrowStatus::Refunded {
            Self::clear_refund_auxiliary_keys(&env, escrow_id);
        }
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        env.events().publish(
            (Symbol::new(&env, "ClawbackHandled"), record.token),
            (escrow_id, handled_amount),
        );

        Ok(())
    }

    /// Audits on-chain contract token balance against escrow state and handles any discrepancy.
    pub fn sync_clawback(env: Env, escrow_id: u64) -> Result<i128, EscrowError> {
        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let token_client = token::Client::new(&env, &record.token);
        let balance = token_client.balance(&env.current_contract_address());

        if balance < record.amount {
            let deficit = record.amount - balance;
            record.amount = balance;
            if balance == 0 {
                Self::transition_escrow_status(&env, &mut record, EscrowStatus::Refunded)?;
            }
            Self::save_escrow_record(&env, escrow_id, &mut record);
            if balance == 0 {
                Self::clear_refund_auxiliary_keys(&env, escrow_id);
            }
            env.storage().persistent().extend_ttl(
                &key,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            );

            env.events().publish(
                (Symbol::new(&env, "ClawbackHandled"), record.token),
                (escrow_id, deficit),
            );

            Ok(deficit)
        } else {
            Ok(0)
        }
    }

    // --- Keeper Bounty Settings (Issue 52) ---

    pub fn set_keeper_bounty_bps(
        env: Env,
        caller: Address,
        bounty_bps: u32,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if bounty_bps > 1000 {
            return Err(EscrowError::InvalidBps);
        }

        env.storage()
            .instance()
            .set(&DataKey::KeeperBountyBps, &bounty_bps);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "bounty_bps_set"), caller), bounty_bps);

        Ok(())
    }

    pub fn get_keeper_bounty_bps(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&DataKey::KeeperBountyBps)
            .unwrap_or(0)
    }

    // --- Multi-Admin Registry & Two-Step Whitelist Voting (Issue 59) ---

    pub fn is_admin(env: Env, account: Address) -> bool {
        Self::check_is_admin(&env, &account)
    }

    pub fn add_admin(env: Env, caller: Address, new_admin: Address) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if Self::check_is_admin(&env, &new_admin) {
            return Err(EscrowError::AdminAlreadyExists);
        }

        let count: u32 = env
            .storage()
            .instance()
            .get(&DataKey::AdminCount)
            .unwrap_or(1);

        env.storage()
            .instance()
            .set(&DataKey::AdminRegistry(new_admin.clone()), &true);
        env.storage()
            .instance()
            .set(&DataKey::AdminCount, &(count + 1));
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "admin_added"), new_admin), caller);

        Ok(())
    }

    pub fn remove_admin(
        env: Env,
        caller: Address,
        admin_to_remove: Address,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if !Self::check_is_admin(&env, &admin_to_remove) {
            return Err(EscrowError::AdminNotFound);
        }

        let count: u32 = env
            .storage()
            .instance()
            .get(&DataKey::AdminCount)
            .unwrap_or(1);

        if count <= 1 {
            return Err(EscrowError::CannotRemoveLastAdmin);
        }

        env.storage()
            .instance()
            .remove(&DataKey::AdminRegistry(admin_to_remove.clone()));

        if let Some(primary_admin) = env
            .storage()
            .instance()
            .get::<DataKey, Address>(&DataKey::Admin)
        {
            if primary_admin == admin_to_remove {
                // If primary admin removed, point to caller
                env.storage().instance().set(&DataKey::Admin, &caller);
            }
        }

        env.storage()
            .instance()
            .set(&DataKey::AdminCount, &(count - 1));
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "admin_removed"), admin_to_remove),
            caller,
        );

        Ok(())
    }

    pub fn get_admin_count(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&DataKey::AdminCount)
            .unwrap_or(1)
    }

    /// Step 1: Propose adding or removing a token from the whitelist.
    pub fn propose_token_whitelist(
        env: Env,
        caller: Address,
        token: Address,
        whitelisted: bool,
    ) -> Result<u64, EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        let mut counter: u64 = env
            .storage()
            .instance()
            .get(&DataKey::ProposalCounter)
            .unwrap_or(0);

        counter = counter
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        let proposal = WhitelistProposal {
            proposal_id: counter,
            token: token.clone(),
            whitelisted,
            proposer: caller.clone(),
            executed: false,
        };

        env.storage()
            .instance()
            .set(&DataKey::WhitelistProposal(counter), &proposal);
        env.storage()
            .instance()
            .set(&DataKey::ProposalCounter, &counter);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "whitelist_proposed"), counter),
            (token, whitelisted, caller),
        );

        Ok(counter)
    }

    /// Step 2: Confirm a whitelist proposal. Must be confirmed by a distinct admin.
    pub fn confirm_token_whitelist(
        env: Env,
        caller: Address,
        proposal_id: u64,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        let mut proposal: WhitelistProposal = env
            .storage()
            .instance()
            .get(&DataKey::WhitelistProposal(proposal_id))
            .ok_or(EscrowError::ProposalNotFound)?;

        if proposal.executed {
            return Err(EscrowError::ProposalAlreadyExecuted);
        }

        if caller == proposal.proposer {
            return Err(EscrowError::CannotConfirmOwnProposal);
        }

        proposal.executed = true;
        env.storage()
            .instance()
            .set(&DataKey::WhitelistProposal(proposal_id), &proposal);

        env.storage().instance().set(
            &DataKey::TokenWhitelisted(proposal.token.clone()),
            &proposal.whitelisted,
        );
        env.storage()
            .instance()
            .set(&DataKey::WhitelistActive, &true);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "whitelist"), proposal.token.clone()),
            proposal.whitelisted,
        );
        env.events().publish(
            (Symbol::new(&env, "whitelist_confirmed"), proposal_id),
            (proposal.token, proposal.whitelisted),
        );

        Ok(())
    }

    pub fn get_proposal(env: Env, proposal_id: u64) -> Result<WhitelistProposal, EscrowError> {
        env.storage()
            .instance()
            .get(&DataKey::WhitelistProposal(proposal_id))
            .ok_or(EscrowError::ProposalNotFound)
    }

    // --- Contract Upgrade & Migration Hooks (Issue 53) ---

    /// Upgrades the contract WASM bytecode with strict administrator authorization.
    pub fn upgrade(
        env: Env,
        caller: Address,
        new_wasm_hash: BytesN<32>,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.deployer()
            .update_current_contract_wasm(new_wasm_hash.clone());

        env.events().publish(
            (Symbol::new(&env, "contract_upgraded"), new_wasm_hash),
            caller,
        );

        Ok(())
    }

    /// Post-upgrade storage schema migration hook.
    pub fn migrate(env: Env, caller: Address, target_version: u32) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        let current_version: u32 = env
            .storage()
            .instance()
            .get(&DataKey::ContractVersion)
            .unwrap_or(1);

        if target_version <= current_version {
            return Err(EscrowError::MigrationFailed);
        }

        env.storage()
            .instance()
            .set(&DataKey::ContractVersion, &target_version);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "state_migrated"), target_version),
            caller,
        );

        Ok(())
    }

    pub fn get_version(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&DataKey::ContractVersion)
            .unwrap_or(1)
    }

    pub fn resolve_dispute(
        env: Env,
        escrow_id: u64,
        caller: Address,
        payer_bps: u32,
        beneficiary_bps: u32,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();

        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        if (payer_bps as u64) + (beneficiary_bps as u64) != (BPS_DIVISOR as u64) {
            return Err(EscrowError::InvalidDisputeSplit);
        }

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        let is_rate_dispute: bool = env
            .storage()
            .persistent()
            .get(&DataKey::RateDispute(escrow_id))
            .unwrap_or(false);
        if record.status != EscrowStatus::Funded
            && !(record.status == EscrowStatus::Disputed && is_rate_dispute)
        {
            return Err(EscrowError::InvalidStatus);
        }

        let payer_amount = record
            .amount
            .checked_mul(payer_bps as i128)
            .ok_or(EscrowError::ArithmeticOverflow)?
            / BPS_DIVISOR;

        let beneficiary_amount = record
            .amount
            .checked_sub(payer_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        let token_client = token::Client::new(&env, &record.token);

        if payer_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.payer,
                &payer_amount,
            );
        }

        if beneficiary_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.beneficiary,
                &beneficiary_amount,
            );
        }

        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disputed)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        if is_rate_dispute {
            env.storage()
                .persistent()
                .remove(&DataKey::RateDispute(escrow_id));
        }
        Self::bump_escrow_ttl(
            env.clone(),
            escrow_id,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;
        env.storage()
            .persistent()
            .remove(&DataKey::SettlementProposal(escrow_id));
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "dispute_resolved"), escrow_id),
            (payer_amount, beneficiary_amount),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_DISPUTED,
            escrow_id,
            &record.token,
            record.amount,
            &record.payer,
            &record.beneficiary,
            &record.profile_hash,
        );

        Ok(())
    }

    pub fn attach_dispute_evidence(
        env: Env,
        escrow_id: u64,
        caller: Address,
        evidence_hash: BytesN<32>,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();

        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&DataKey::Escrow(escrow_id))
            .ok_or(EscrowError::EscrowNotFound)?;

        if caller != record.payer
            && caller != record.beneficiary
            && !Self::check_is_admin(&env, &caller)
        {
            return Err(EscrowError::Unauthorized);
        }

        if record.status != EscrowStatus::Disputed {
            return Err(EscrowError::InvalidStatus);
        }

        let key = DataKey::DisputeEvidence(escrow_id);
        let mut evidence: Vec<BytesN<32>> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| Vec::new(&env));

        if evidence.len() >= MAX_DISPUTE_EVIDENCE_HASHES {
            return Err(EscrowError::TooManyDisbursements);
        }

        evidence.push_back(evidence_hash.clone());
        env.storage().persistent().set(&key, &evidence);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        Self::bump_escrow_ttl(
            env.clone(),
            escrow_id,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "dispute_evidence_attached"), escrow_id),
            (caller, evidence_hash),
        );

        Ok(())
    }

    pub fn get_dispute_evidence(env: Env, escrow_id: u64) -> Vec<BytesN<32>> {
        env.storage()
            .persistent()
            .get(&DataKey::DisputeEvidence(escrow_id))
            .unwrap_or_else(|| Vec::new(&env))
    }

    /// Propose a mutual settlement split between payer and beneficiary.
    ///
    /// The payer proposes `payer_bps` (0..=10_000) basis points of the escrow amount
    /// to be returned to the payer, with the remainder going to the beneficiary.
    /// Requires payer authorization.
    pub fn propose_settlement(env: Env, escrow_id: u64, payer_bps: u32) -> Result<(), EscrowError> {
        let key = DataKey::Escrow(escrow_id);
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        Self::propose_settlement_by(env, escrow_id, record.payer, payer_bps)
    }

    /// Propose a mutual settlement split initiated by either payer or beneficiary.
    ///
    /// Requires `caller` authorization, and `caller` must be either payer or beneficiary.
    pub fn propose_settlement_by(
        env: Env,
        escrow_id: u64,
        caller: Address,
        payer_bps: u32,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        if payer_bps > (BPS_DIVISOR as u32) {
            return Err(EscrowError::InvalidBps);
        }

        let key = DataKey::Escrow(escrow_id);
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        caller.require_auth();

        if caller != record.payer && caller != record.beneficiary {
            return Err(EscrowError::Unauthorized);
        }

        let proposal = SettlementProposal {
            escrow_id,
            proposer: caller.clone(),
            payer_bps,
        };

        let proposal_key = DataKey::SettlementProposal(escrow_id);
        env.storage().persistent().set(&proposal_key, &proposal);
        Self::extend_persistent_ttl(&env, &proposal_key);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "settlement_proposed"), escrow_id),
            (caller, payer_bps),
        );

        Ok(())
    }

    /// Accept a pending mutual settlement proposal requiring counterparty signature.
    ///
    /// Upon mutual acceptance, funds are disbursed immediately according to the agreed split,
    /// and the escrow status is updated to Disbursed.
    pub fn accept_settlement(env: Env, escrow_id: u64) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let key = DataKey::Escrow(escrow_id);
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let proposal_key = DataKey::SettlementProposal(escrow_id);
        let proposal: SettlementProposal = env
            .storage()
            .persistent()
            .get(&proposal_key)
            .ok_or(EscrowError::ProposalNotFound)?;

        let counterparty = if proposal.proposer == record.payer {
            record.beneficiary
        } else if proposal.proposer == record.beneficiary {
            record.payer
        } else {
            return Err(EscrowError::Unauthorized);
        };

        Self::accept_settlement_by(env, escrow_id, counterparty)
    }

    /// Accept a pending mutual settlement proposal by an explicit caller.
    ///
    /// The caller must authenticate and must be the counterparty to the proposer.
    pub fn accept_settlement_by(
        env: Env,
        escrow_id: u64,
        caller: Address,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let proposal_key = DataKey::SettlementProposal(escrow_id);
        let proposal: SettlementProposal = env
            .storage()
            .persistent()
            .get(&proposal_key)
            .ok_or(EscrowError::ProposalNotFound)?;

        let counterparty = if proposal.proposer == record.payer {
            &record.beneficiary
        } else if proposal.proposer == record.beneficiary {
            &record.payer
        } else {
            return Err(EscrowError::Unauthorized);
        };

        if &caller != counterparty {
            return Err(EscrowError::Unauthorized);
        }

        caller.require_auth();

        let token_client = token::Client::new(&env, &record.token);
        let contract_balance = token_client.balance(&env.current_contract_address());
        let mut distributable = record.amount;
        if contract_balance < record.amount {
            let deficit = record.amount - contract_balance;
            distributable = contract_balance;
            env.events().publish(
                (Symbol::new(&env, "ClawbackHandled"), record.token.clone()),
                (escrow_id, deficit),
            );
        }

        let payer_amount = distributable
            .checked_mul(proposal.payer_bps as i128)
            .ok_or(EscrowError::ArithmeticOverflow)?
            / BPS_DIVISOR;

        let beneficiary_amount = distributable
            .checked_sub(payer_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        // Checks-Effects-Interactions: finalize state before external token transfers.
        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disbursed)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        Self::bump_escrow_ttl(
            env.clone(),
            escrow_id,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;
        env.storage().persistent().remove(&proposal_key);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        if payer_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.payer,
                &payer_amount,
            );
        }

        if beneficiary_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.beneficiary,
                &beneficiary_amount,
            );
        }

        env.events().publish(
            (Symbol::new(&env, "settlement_accepted"), escrow_id),
            (payer_amount, beneficiary_amount),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_RELEASED,
            escrow_id,
            &record.token,
            distributable,
            &record.payer,
            &record.beneficiary,
            &record.profile_hash,
        );

        Ok(())
    }

    /// Read any pending settlement proposal for an escrow.
    pub fn get_settlement_proposal(
        env: Env,
        escrow_id: u64,
    ) -> Result<SettlementProposal, EscrowError> {
        let key = DataKey::SettlementProposal(escrow_id);
        env.storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::ProposalNotFound)
    }

    // --- Cryptographic Hashlock HTLC Conditional Release (Issue 65) ---

    pub fn set_hashlock(
        env: Env,
        escrow_id: u64,
        caller: Address,
        hashlock: BytesN<32>,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();

        let key = DataKey::Escrow(escrow_id);
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if caller != record.payer && !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let h_key = DataKey::Hashlock(escrow_id);
        env.storage().persistent().set(&h_key, &hashlock);
        env.storage().persistent().extend_ttl(
            &h_key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        let terms_key = DataKey::EscrowTerms(escrow_id);
        if let Some(mut terms) = env
            .storage()
            .persistent()
            .get::<DataKey, EscrowTerms>(&terms_key)
        {
            terms.hashlock = Some(hashlock.clone());
            env.storage().persistent().set(&terms_key, &terms);
            Self::extend_persistent_ttl(&env, &terms_key);
        }

        env.events().publish(
            (Symbol::new(&env, "hashlock_set"), escrow_id),
            (caller, hashlock),
        );
        Ok(())
    }

    pub fn get_hashlock(env: Env, escrow_id: u64) -> Result<BytesN<32>, EscrowError> {
        env.storage()
            .persistent()
            .get(&DataKey::Hashlock(escrow_id))
            .ok_or(EscrowError::HashlockNotSet)
    }

    pub fn release_with_preimage(
        env: Env,
        escrow_id: u64,
        preimage: Bytes,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        if env.ledger().timestamp() >= record.unlock_timestamp {
            return Err(EscrowError::UnlockTimePassed);
        }

        let hashlock = env
            .storage()
            .persistent()
            .get::<DataKey, BytesN<32>>(&DataKey::Hashlock(escrow_id))
            .ok_or(EscrowError::HashlockNotSet)?;

        let computed_hash: BytesN<32> = env.crypto().sha256(&preimage).into();
        if computed_hash != hashlock {
            return Err(EscrowError::InvalidPreimage);
        }

        if !Self::is_rate_within_limit(&env, escrow_id, &record)? {
            Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disputed)?;
            Self::save_escrow_record(&env, escrow_id, &mut record);
            Self::mark_rate_dispute(&env, escrow_id);
            env.events().publish(
                (Symbol::new(&env, "rate_dispute"), escrow_id),
                record.profile_hash.clone(),
            );
            Self::bump_escrow_ttl(
                env.clone(),
                escrow_id,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            )?;
            Self::emit_escrow_event(
                &env,
                EVENT_ACTION_DISPUTED,
                escrow_id,
                &record.token,
                record.amount,
                &record.payer,
                &record.beneficiary,
                &record.profile_hash,
            );
            return Ok(());
        }

        let token_client = token::Client::new(&env, &record.token);
        let contract_balance = token_client.balance(&env.current_contract_address());
        let mut distributable_amount = record.amount;
        if contract_balance < record.amount {
            let deficit = record.amount - contract_balance;
            distributable_amount = contract_balance;
            env.events().publish(
                (Symbol::new(&env, "ClawbackHandled"), record.token.clone()),
                (escrow_id, deficit),
            );
        }

        let fee_bps: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0);
        let treasury: Address = env
            .storage()
            .instance()
            .get(&DataKey::Treasury)
            .ok_or(EscrowError::NotInitialized)?;

        let terms: Option<EscrowTerms> = env
            .storage()
            .persistent()
            .get(&DataKey::EscrowTerms(escrow_id));
        let has_referrer = terms
            .as_ref()
            .and_then(|terms| terms.referrer.as_ref())
            .is_some();
        let (fee_amount, referral_fee) =
            Self::compute_fee_and_referrer(distributable_amount, fee_bps, has_referrer)?;
        let treasury_fee = fee_amount
            .checked_sub(referral_fee)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let payout_amount = distributable_amount
            .checked_sub(fee_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        if treasury_fee > 0 {
            token_client.transfer(&env.current_contract_address(), &treasury, &treasury_fee);
        }
        if referral_fee > 0 {
            if let Some(referrer) = terms.and_then(|terms| terms.referrer) {
                token_client.transfer(&env.current_contract_address(), &referrer, &referral_fee);
            }
        }

        if payout_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.beneficiary,
                &payout_amount,
            );
        }

        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disbursed)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        Self::bump_escrow_ttl(
            env.clone(),
            escrow_id,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "preimage_released"), escrow_id),
            (record.beneficiary.clone(), payout_amount),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_RELEASED,
            escrow_id,
            &record.token,
            payout_amount,
            &record.payer,
            &record.beneficiary,
            &record.profile_hash,
        );

        Ok(())
    }

    // --- Secondary Beneficiary Fallback Routing (Issue 64) ---

    pub fn set_secondary_beneficiary(
        env: Env,
        escrow_id: u64,
        caller: Address,
        secondary_beneficiary: Address,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();

        let key = DataKey::Escrow(escrow_id);
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if caller != record.payer && !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        Self::validate_secondary_beneficiary(
            &env,
            &record.payer,
            &record.beneficiary,
            &secondary_beneficiary,
        )?;

        let sec_key = DataKey::SecondaryBeneficiary(escrow_id);
        env.storage()
            .persistent()
            .set(&sec_key, &secondary_beneficiary);
        env.storage().persistent().extend_ttl(
            &sec_key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        let terms_key = DataKey::EscrowTerms(escrow_id);
        if let Some(mut terms) = env
            .storage()
            .persistent()
            .get::<DataKey, EscrowTerms>(&terms_key)
        {
            terms.secondary_beneficiary = Some(secondary_beneficiary.clone());
            env.storage().persistent().set(&terms_key, &terms);
            Self::extend_persistent_ttl(&env, &terms_key);
        }

        env.events().publish(
            (Symbol::new(&env, "secondary_beneficiary_set"), escrow_id),
            (caller, secondary_beneficiary),
        );
        Ok(())
    }

    pub fn get_secondary_beneficiary(env: Env, escrow_id: u64) -> Result<Address, EscrowError> {
        env.storage()
            .persistent()
            .get(&DataKey::SecondaryBeneficiary(escrow_id))
            .ok_or(EscrowError::SecondaryBeneficiaryNotFound)
    }

    pub fn redirect_disbursement(
        env: Env,
        escrow_id: u64,
        caller: Address,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if caller != record.payer && !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let fallback: Address = env
            .storage()
            .persistent()
            .get(&DataKey::SecondaryBeneficiary(escrow_id))
            .ok_or(EscrowError::SecondaryBeneficiaryNotFound)?;

        if !Self::is_rate_within_limit(&env, escrow_id, &record)? {
            Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disputed)?;
            Self::save_escrow_record(&env, escrow_id, &mut record);
            Self::mark_rate_dispute(&env, escrow_id);
            env.events().publish(
                (Symbol::new(&env, "rate_dispute"), escrow_id),
                record.profile_hash.clone(),
            );
            Self::bump_escrow_ttl(
                env.clone(),
                escrow_id,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            )?;
            Self::emit_escrow_event(
                &env,
                EVENT_ACTION_DISPUTED,
                escrow_id,
                &record.token,
                record.amount,
                &record.payer,
                &record.beneficiary,
                &record.profile_hash,
            );
            return Ok(());
        }

        let token_client = token::Client::new(&env, &record.token);
        let contract_balance = token_client.balance(&env.current_contract_address());
        let mut distributable_amount = record.amount;
        if contract_balance < record.amount {
            let deficit = record.amount - contract_balance;
            distributable_amount = contract_balance;
            env.events().publish(
                (Symbol::new(&env, "ClawbackHandled"), record.token.clone()),
                (escrow_id, deficit),
            );
        }

        let fee_bps: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0);
        let treasury: Address = env
            .storage()
            .instance()
            .get(&DataKey::Treasury)
            .ok_or(EscrowError::NotInitialized)?;

        let terms: Option<EscrowTerms> = env
            .storage()
            .persistent()
            .get(&DataKey::EscrowTerms(escrow_id));
        let has_referrer = terms
            .as_ref()
            .and_then(|terms| terms.referrer.as_ref())
            .is_some();
        let (fee_amount, referral_fee) =
            Self::compute_fee_and_referrer(distributable_amount, fee_bps, has_referrer)?;
        let treasury_fee = fee_amount
            .checked_sub(referral_fee)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let payout_amount = distributable_amount
            .checked_sub(fee_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        if treasury_fee > 0 {
            token_client.transfer(&env.current_contract_address(), &treasury, &treasury_fee);
        }
        if referral_fee > 0 {
            if let Some(referrer) = terms.and_then(|terms| terms.referrer) {
                token_client.transfer(&env.current_contract_address(), &referrer, &referral_fee);
            }
        }

        if payout_amount > 0 {
            token_client.transfer(&env.current_contract_address(), &fallback, &payout_amount);
        }

        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disbursed)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        Self::bump_escrow_ttl(
            env.clone(),
            escrow_id,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        )?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "fallback_disbursed"), escrow_id),
            (fallback.clone(), payout_amount),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_RELEASED,
            escrow_id,
            &record.token,
            payout_amount,
            &record.payer,
            &fallback,
            &record.profile_hash,
        );

        Ok(())
    }

    pub fn release_fallback(env: Env, escrow_id: u64, caller: Address) -> Result<(), EscrowError> {
        Self::redirect_disbursement(env, escrow_id, caller)
    }

    /// Extends a funded escrow's unlock deadline at the payer's request.
    pub fn extend_lock_duration(
        env: Env,
        escrow_id: u64,
        caller: Address,
        extra_seconds: u64,
    ) -> Result<(), EscrowError> {
        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }
        if caller != record.payer {
            return Err(EscrowError::Unauthorized);
        }
        caller.require_auth();

        if extra_seconds == 0 {
            return Err(EscrowError::InvalidExtension);
        }

        let now = env.ledger().timestamp();
        if now >= record.unlock_timestamp {
            return Err(EscrowError::UnlockTimePassed);
        }

        let previous_unlock_timestamp = record.unlock_timestamp;
        record.unlock_timestamp = previous_unlock_timestamp
            .checked_add(extra_seconds)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        Self::save_escrow_record(&env, escrow_id, &mut record);

        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "lock_extended"), escrow_id),
            (
                previous_unlock_timestamp,
                record.unlock_timestamp,
                extra_seconds,
            ),
        );

        Ok(())
    }

    pub fn get_escrow(env: Env, escrow_id: u64) -> Result<EscrowRecord, EscrowError> {
        let key = DataKey::Escrow(escrow_id);
        env.storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)
    }

    /// Read-only query helper returning the last ledger sequence number at which
    /// `escrow_id` was created or underwent a state update (Issue 68).
    pub fn get_escrow_checkpoint(env: Env, escrow_id: u64) -> Result<u32, EscrowError> {
        let record = Self::get_escrow(env, escrow_id)?;
        Ok(record.last_ledger_sequence)
    }

    /// Reads escrow IDs from a bounded payer or beneficiary index.
    /// `start` is a zero-based offset into that address's index.
    fn get_escrows_by_address(
        env: &Env,
        address: &Address,
        start: u64,
        limit: u32,
        is_payer: bool,
    ) -> Vec<u64> {
        let mut result = Vec::new(env);

        let count_key = if is_payer {
            DataKey::EscrowPayerIndexCount(address.clone())
        } else {
            DataKey::EscrowBeneficiaryIndexCount(address.clone())
        };

        let count: u64 = env.storage().persistent().get(&count_key).unwrap_or(0);
        let effective_limit = u64::from(limit.min(MAX_PAGE_SIZE));

        if effective_limit == 0 || start >= count {
            return result;
        }

        let end = start.saturating_add(effective_limit).min(count);
        let page_size = u64::from(MAX_PAGE_SIZE);

        for offset in start..end {
            let page_number = offset / page_size;
            let slot = (offset % page_size) as u32;

            let page_key = if is_payer {
                DataKey::EscrowPayerIndex(address.clone(), page_number)
            } else {
                DataKey::EscrowBeneficiaryIndex(address.clone(), page_number)
            };

            let ids: Vec<u64> = env
                .storage()
                .persistent()
                .get(&page_key)
                .unwrap_or(Vec::new(env));

            if let Some(escrow_id) = ids.get(slot) {
                if let Some(record) = env
                    .storage()
                    .persistent()
                    .get::<DataKey, EscrowRecord>(&DataKey::Escrow(escrow_id))
                {
                    let matches_address = if is_payer {
                        record.payer == *address
                    } else {
                        record.beneficiary == *address
                    };

                    if matches_address {
                        result.push_back(escrow_id);
                    }
                }
            }
        }

        result
    }

    /// Returns escrow IDs indexed by payer, using a zero-based start offset.
    pub fn get_escrows_by_payer(env: Env, payer: Address, start: u64, limit: u32) -> Vec<u64> {
        Self::get_escrows_by_address(&env, &payer, start, limit, true)
    }

    /// Returns escrow IDs indexed by current beneficiary, using a zero-based start offset.
    pub fn get_escrows_by_beneficiary(
        env: Env,
        beneficiary: Address,
        start: u64,
        limit: u32,
    ) -> Vec<u64> {
        Self::get_escrows_by_address(&env, &beneficiary, start, limit, false)
    }

    /// Paginated, read-only audit export of escrow records.
    pub fn get_escrows_paginated(env: Env, start_id: u64, limit: u32) -> Vec<EscrowEntry> {
        let effective_limit = limit.min(MAX_PAGE_SIZE) as u64;
        if effective_limit == 0 {
            return Vec::new(&env);
        }

        let counter: u64 = env
            .storage()
            .instance()
            .get(&DataKey::EscrowCounter)
            .unwrap_or(0);

        let first = start_id.max(1);
        if first > counter {
            return Vec::new(&env);
        }

        let last = (first - 1).saturating_add(effective_limit).min(counter);
        let persistent = env.storage().persistent();
        let mut page: Vec<EscrowEntry> = Vec::new(&env);

        for escrow_id in first..=last {
            let key = DataKey::Escrow(escrow_id);
            if let Some(record) = persistent.get::<DataKey, EscrowRecord>(&key) {
                page.push_back(EscrowEntry { escrow_id, record });
            }
        }

        page
    }

    /// Returns the number of escrows created by the contract.
    pub fn get_escrow_count(env: Env) -> u64 {
        env.storage()
            .instance()
            .get(&DataKey::EscrowCounter)
            .unwrap_or(0)
    }

    /// Returns the total escrow count and counts grouped by lifecycle status.
    pub fn get_contract_summary(env: Env) -> ContractSummary {
        let count_for = |status: EscrowStatus| -> u64 {
            env.storage()
                .instance()
                .get(&DataKey::EscrowStatusCount(status))
                .unwrap_or(0)
        };
        ContractSummary {
            total_escrows: Self::get_escrow_count(env.clone()),
            funded_escrows: count_for(EscrowStatus::Funded),
            disbursed_escrows: count_for(EscrowStatus::Disbursed),
            refunded_escrows: count_for(EscrowStatus::Refunded),
            disputed_escrows: count_for(EscrowStatus::Disputed),
        }
    }

    pub fn get_counter(env: Env) -> u64 {
        env.storage()
            .instance()
            .get(&DataKey::EscrowCounter)
            .unwrap_or(0)
    }

    pub fn get_admin(env: Env) -> Result<Address, EscrowError> {
        env.storage()
            .instance()
            .get(&DataKey::Admin)
            .ok_or(EscrowError::NotInitialized)
    }

    pub fn get_treasury(env: Env) -> Result<Address, EscrowError> {
        env.storage()
            .instance()
            .get(&DataKey::Treasury)
            .ok_or(EscrowError::NotInitialized)
    }

    pub fn get_fee_bps(env: Env) -> u32 {
        env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0)
    }

    pub fn preview_payout(env: Env, amount: i128, has_referrer: bool) -> (i128, i128, i128) {
        let fee_bps: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0);
        let (fee_amount, referral_fee) =
            match Self::compute_fee_and_referrer(amount, fee_bps, has_referrer) {
                Ok(fees) => fees,
                Err(_) => {
                    let fee_amount = amount.saturating_mul(fee_bps as i128) / BPS_DIVISOR;
                    let referral_fee = if has_referrer {
                        fee_amount.saturating_mul(20) / 100
                    } else {
                        0
                    };
                    (fee_amount, referral_fee)
                }
            };
        let payout_amount = amount.saturating_sub(fee_amount);
        (fee_amount, referral_fee, payout_amount)
    }

    // --- Issue 44: Dynamic tiered platform fee with timelocked cap ---

    /// Returns the current platform fee configuration.
    pub fn get_fee_config(env: Env) -> Result<FeeConfig, EscrowError> {
        Self::load_fee_config(&env)
    }

    /// Proposes a new platform fee rate. The change is stored as pending and
    /// cannot take effect until the 7-day timelock has elapsed. Admin only.
    pub fn propose_fee_update(
        env: Env,
        caller: Address,
        new_fee_bps: u32,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if new_fee_bps > MAX_FEE_BPS {
            return Err(EscrowError::InvalidBps);
        }

        let mut config = Self::load_fee_config(&env)?;
        let now = env.ledger().timestamp();
        config.pending_fee_change = Some(Vec::from_array(&env, [u64::from(new_fee_bps), now]));
        env.storage().instance().set(&DataKey::FeeConfig, &config);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "fee_update_proposed"), caller),
            (new_fee_bps, now.saturating_add(FEE_TIMELOCK_SECONDS)),
        );
        Ok(())
    }

    /// Applies a pending fee update once the minimum 7-day timelock has passed.
    pub fn apply_fee_update(env: Env, caller: Address) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        let mut config = Self::load_fee_config(&env)?;
        let pending = config
            .pending_fee_change
            .clone()
            .ok_or(EscrowError::FeeUpdateNotProposed)?;
        let pending_fee_bps = u32::try_from(pending.get(0).ok_or(EscrowError::StorageCorrupted)?)
            .map_err(|_| EscrowError::StorageCorrupted)?;
        let proposed_at = pending.get(1).ok_or(EscrowError::StorageCorrupted)?;
        if pending_fee_bps > MAX_FEE_BPS {
            return Err(EscrowError::InvalidBps);
        }
        let ready_at = proposed_at
            .checked_add(FEE_TIMELOCK_SECONDS)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if env.ledger().timestamp() < ready_at {
            return Err(EscrowError::FeeTimelockNotMet);
        }

        config.fee_bps = pending_fee_bps;
        config.pending_fee_change = None;
        env.storage().instance().set(&DataKey::FeeConfig, &config);
        env.storage()
            .instance()
            .set(&DataKey::FeeBps, &config.fee_bps);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "fee_update_applied"), caller),
            config.fee_bps,
        );
        Ok(())
    }

    // --- Issue 45: Milestone-based phased escrow disbursement ---

    /// Creates an escrow whose total amount is split into discrete milestone
    /// tranches. The milestone amounts must be positive and sum exactly to
    /// `amount`.
    #[allow(clippy::too_many_arguments)]
    pub fn create_escrow_with_milestones(
        env: Env,
        payer: Address,
        beneficiary: Address,
        token: Address,
        amount: i128,
        profile_hash: BytesN<32>,
        lock_duration: u64,
        milestones: Vec<Milestone>,
    ) -> Result<u64, EscrowError> {
        if milestones.is_empty() {
            return Err(EscrowError::InvalidMilestoneAllocation);
        }
        let mut total: i128 = 0;
        for i in 0..milestones.len() {
            let m = milestones.get(i).ok_or(EscrowError::StorageCorrupted)?;
            if m.amount <= 0 || m.status != MilestoneStatus::Pending {
                return Err(EscrowError::InvalidMilestoneAllocation);
            }
            total = total
                .checked_add(m.amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }
        if total != amount {
            return Err(EscrowError::InvalidMilestoneAllocation);
        }

        let escrow_id = Self::create_escrow_internal(
            env.clone(),
            payer,
            beneficiary,
            token,
            amount,
            profile_hash,
            lock_duration,
            None,
        )?;

        let mkey = DataKey::EscrowMilestones(escrow_id);
        env.storage().persistent().set(&mkey, &milestones);
        env.storage().persistent().extend_ttl(
            &mkey,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        Ok(escrow_id)
    }

    /// Returns the milestone tranches stored for an escrow.
    pub fn get_escrow_milestones(env: Env, escrow_id: u64) -> Result<Vec<Milestone>, EscrowError> {
        env.storage()
            .persistent()
            .get(&DataKey::EscrowMilestones(escrow_id))
            .ok_or(EscrowError::MilestoneNotFound)
    }

    /// Alias for `get_escrow_milestones`.
    pub fn get_milestones(env: Env, escrow_id: u64) -> Result<Vec<Milestone>, EscrowError> {
        Self::get_escrow_milestones(env, escrow_id)
    }

    /// Releases a single pending milestone tranche to the beneficiary after
    /// payer authorization. Milestones can be settled in any order; the fee is
    /// deducted and routed to the configured fee recipient. When every
    /// milestone is approved the escrow transitions to Disbursed.
    pub fn release_milestone(
        env: Env,
        escrow_id: u64,
        milestone_index: u32,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        record.payer.require_auth();

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let mkey = DataKey::EscrowMilestones(escrow_id);
        let mut milestones: Vec<Milestone> = env
            .storage()
            .persistent()
            .get(&mkey)
            .ok_or(EscrowError::MilestoneNotFound)?;
        let mut milestone = milestones
            .get(milestone_index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if milestone.status != MilestoneStatus::Pending {
            return Err(EscrowError::MilestoneNotPending);
        }

        let token_client = token::Client::new(&env, &record.token);
        let contract_balance = token_client.balance(&env.current_contract_address());
        let distributable = if contract_balance < milestone.amount {
            contract_balance
        } else {
            milestone.amount
        };
        let fee_config = Self::load_fee_config(&env)?;
        let (fee_amount, _) =
            Self::compute_fee_and_referrer(distributable, fee_config.fee_bps, false)?;
        let payout_amount = distributable
            .checked_sub(fee_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;

        if fee_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &fee_config.fee_recipient,
                &fee_amount,
            );
        }
        if payout_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.beneficiary,
                &payout_amount,
            );
        }

        milestone.status = MilestoneStatus::Approved;
        milestones.set(milestone_index, milestone);
        env.storage().persistent().set(&mkey, &milestones);
        env.storage().persistent().extend_ttl(
            &mkey,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        let mut all_approved = true;
        for i in 0..milestones.len() {
            let m = milestones.get(i).ok_or(EscrowError::StorageCorrupted)?;
            if m.status != MilestoneStatus::Approved {
                all_approved = false;
                break;
            }
        }
        if all_approved {
            Self::transition_escrow_status(&env, &mut record, EscrowStatus::Disbursed)?;
            Self::save_escrow_record(&env, escrow_id, &mut record);
            env.storage().persistent().extend_ttl(
                &key,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            );
        }
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (
                Symbol::new(&env, "milestone_released"),
                escrow_id,
                milestone_index,
            ),
            (payout_amount, fee_amount),
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_RELEASED,
            escrow_id,
            &record.token,
            payout_amount,
            &record.payer,
            &record.beneficiary,
            &record.profile_hash,
        );
        Ok(())
    }

    /// Reclaims all still-pending milestones to the payer after the escrow
    /// unlock timeout. Already-approved milestones stay settled.
    pub fn refund_unreleased_milestones(env: Env, escrow_id: u64) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let key = DataKey::Escrow(escrow_id);
        let mut record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::EscrowNotFound)?;

        record.payer.require_auth();

        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }
        if env.ledger().timestamp() < record.unlock_timestamp {
            return Err(EscrowError::UnlockTimeNotReached);
        }

        let mkey = DataKey::EscrowMilestones(escrow_id);
        let mut milestones: Vec<Milestone> = env
            .storage()
            .persistent()
            .get(&mkey)
            .ok_or(EscrowError::MilestoneNotFound)?;

        let mut refund_total: i128 = 0;
        for i in 0..milestones.len() {
            let mut m = milestones.get(i).ok_or(EscrowError::StorageCorrupted)?;
            if m.status == MilestoneStatus::Pending {
                refund_total = refund_total
                    .checked_add(m.amount)
                    .ok_or(EscrowError::ArithmeticOverflow)?;
                m.status = MilestoneStatus::Refunded;
                milestones.set(i, m);
            }
        }
        if refund_total == 0 {
            return Err(EscrowError::NoRefundableMilestones);
        }

        let token_client = token::Client::new(&env, &record.token);
        let contract_balance = token_client.balance(&env.current_contract_address());
        let refund_amount = if contract_balance < refund_total {
            contract_balance
        } else {
            refund_total
        };
        if refund_amount > 0 {
            token_client.transfer(
                &env.current_contract_address(),
                &record.payer,
                &refund_amount,
            );
        }

        env.storage().persistent().set(&mkey, &milestones);
        env.storage().persistent().extend_ttl(
            &mkey,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        Self::transition_escrow_status(&env, &mut record, EscrowStatus::Refunded)?;
        Self::save_escrow_record(&env, escrow_id, &mut record);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "milestone_refunded"), escrow_id),
            refund_amount,
        );
        Self::emit_escrow_event(
            &env,
            EVENT_ACTION_REFUNDED,
            escrow_id,
            &record.token,
            refund_amount,
            &record.payer,
            &record.beneficiary,
            &record.profile_hash,
        );
        Ok(())
    }

    // --- Rate-Limiting Volume Governor (Issue 57) ---

    /// Engages the emergency circuit breaker (Issue 46), halting new escrow
    /// creation (`create_escrow`, `create_escrow_with_params`,
    /// `create_escrow_with_proof`, `batch_create_escrows`) until the pause
    /// expires or an admin lifts it with `unpause_contract`. Refunds and
    /// releases remain operational. Restricted to multi-admin authorization:
    /// `caller` must be the primary admin or a registered admin
    /// (`AdminRegistry`). `duration_seconds` must be in
    /// `1..=MAX_PAUSE_DURATION_SECONDS` (72 hours) so the pause always
    /// auto-expires. Returns the expiration timestamp. Re-pausing while
    /// already paused updates the initiator and expiration.
    pub fn pause_contract(
        env: Env,
        caller: Address,
        duration_seconds: u64,
    ) -> Result<u64, EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if duration_seconds == 0 || duration_seconds > MAX_PAUSE_DURATION_SECONDS {
            return Err(EscrowError::InvalidPauseDuration);
        }
        let expiration_timestamp = env
            .ledger()
            .timestamp()
            .checked_add(duration_seconds)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let state = EmergencyPauseState {
            paused: true,
            initiator: Some(caller.clone()),
            expiration_timestamp,
        };
        env.storage()
            .instance()
            .set(&DataKey::EmergencyPauseState, &state);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);
        env.events().publish(
            (Symbol::new(&env, "contract_paused"), caller),
            expiration_timestamp,
        );
        Ok(expiration_timestamp)
    }

    /// Lifts the emergency pause before its expiration (Issue 46).
    /// Restricted to multi-admin authorization, like `pause_contract`.
    /// The stored record is retained with `paused == false` for audit.
    pub fn unpause_contract(env: Env, caller: Address) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        let mut state = Self::emergency_pause_state(&env);
        state.paused = false;
        env.storage()
            .instance()
            .set(&DataKey::EmergencyPauseState, &state);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);
        env.events()
            .publish((Symbol::new(&env, "contract_unpaused"), caller), ());
        Ok(())
    }

    /// Current emergency-pause state (Issue 46), normalized for auto-expiry:
    /// after the expiration timestamp passes this reports `paused == false`
    /// (active) with the last initiator and expiration retained.
    pub fn get_emergency_pause_state(env: Env) -> EmergencyPauseState {
        Self::emergency_pause_state(&env)
    }

    /// Whether new escrow creation is currently halted by the emergency
    /// circuit breaker (Issue 46), accounting for auto-expiry.
    pub fn is_paused(env: Env) -> bool {
        Self::emergency_pause_state(&env).paused
    }

    /// Sets the minimum escrow amount floor for a token (Issue 266).
    /// Escrows below the floor revert with `BelowMinimumAmount`, preventing
    /// dust micro-escrows from bloating persistent storage. A floor of 0
    /// disables the check for that token. Requires administrator
    /// authorization (primary or registered multi-admin).
    pub fn set_min_token_amount(
        env: Env,
        caller: Address,
        token: Address,
        min_amount: i128,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if min_amount < 0 {
            return Err(EscrowError::InvalidVolumeLimit);
        }
        env.storage()
            .instance()
            .set(&DataKey::MinTokenAmount(token.clone()), &min_amount);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);
        env.events().publish(
            (Symbol::new(&env, "min_token_amount_set"), token),
            min_amount,
        );
        Ok(())
    }

    /// Minimum escrow amount floor for a token (Issue 266).
    /// Returns 0 when no floor is configured (check disabled).
    pub fn get_min_token_amount(env: Env, token: Address) -> i128 {
        env.storage()
            .instance()
            .get(&DataKey::MinTokenAmount(token))
            .unwrap_or(0)
    }

    /// Sets the rolling 1-hour volume limit for a specific token.
    /// A limit of 0 disables the volume limit for that token.
    /// Requires administrator authorization.
    pub fn set_token_volume_limit(
        env: Env,
        caller: Address,
        token: Address,
        limit: i128,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        if limit < 0 {
            return Err(EscrowError::InvalidVolumeLimit);
        }

        env.storage()
            .instance()
            .set(&DataKey::TokenVolumeLimit(token.clone()), &limit);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "volume_limit_set"), token), limit);

        Ok(())
    }

    /// Alias for `set_token_volume_limit`.
    pub fn set_volume_limit(
        env: Env,
        caller: Address,
        token: Address,
        limit: i128,
    ) -> Result<(), EscrowError> {
        Self::set_token_volume_limit(env, caller, token, limit)
    }

    /// Gets the rolling 1-hour volume limit for a token. Returns 0 if no limit is set.
    pub fn get_token_volume_limit(env: Env, token: Address) -> i128 {
        env.storage()
            .instance()
            .get(&DataKey::TokenVolumeLimit(token))
            .unwrap_or(0)
    }

    /// Alias for `get_token_volume_limit`.
    pub fn get_volume_limit(env: Env, token: Address) -> i128 {
        Self::get_token_volume_limit(env, token)
    }

    /// Returns the current active 1-hour rolling capital inflow for a token.
    /// If the rolling window has expired, returns 0.
    pub fn get_token_hourly_volume(env: Env, token: Address) -> i128 {
        if let Some(tracker) = env
            .storage()
            .instance()
            .get::<DataKey, VolumeTracker>(&DataKey::TokenVolumeTracker(token))
        {
            let current_time = env.ledger().timestamp();
            if current_time >= tracker.window_start.saturating_add(ROLLING_WINDOW_SECONDS) {
                0
            } else {
                tracker.volume
            }
        } else {
            0
        }
    }

    /// Alias for `get_token_hourly_volume`.
    pub fn get_hourly_volume(env: Env, token: Address) -> i128 {
        Self::get_token_hourly_volume(env, token)
    }

    /// Returns the raw volume tracker for a token (window_start and volume).
    pub fn get_token_volume_tracker(env: Env, token: Address) -> VolumeTracker {
        env.storage()
            .instance()
            .get(&DataKey::TokenVolumeTracker(token))
            .unwrap_or(VolumeTracker {
                window_start: env.ledger().timestamp(),
                volume: 0,
            })
    }

    /// Configures an institutional anchor's verification status for governor limit bypass.
    /// Requires administrator authorization.
    pub fn set_institutional_anchor(
        env: Env,
        caller: Address,
        anchor: Address,
        verified: bool,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.storage()
            .instance()
            .set(&DataKey::InstitutionalAnchor(anchor.clone()), &verified);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "institutional_anchor_set"), anchor),
            verified,
        );

        Ok(())
    }

    /// Alias for `set_institutional_anchor`.
    pub fn set_anchor_bypass(
        env: Env,
        caller: Address,
        anchor: Address,
        bypass: bool,
    ) -> Result<(), EscrowError> {
        Self::set_institutional_anchor(env, caller, anchor, bypass)
    }

    /// Returns whether an address is a verified institutional anchor with bypass privileges.
    pub fn is_institutional_anchor(env: Env, anchor: Address) -> bool {
        env.storage()
            .instance()
            .get(&DataKey::InstitutionalAnchor(anchor))
            .unwrap_or(false)
    }

    /// Alias for `is_institutional_anchor`.
    pub fn is_anchor_bypass(env: Env, anchor: Address) -> bool {
        Self::is_institutional_anchor(env, anchor)
    }

    /// Manually resets the 1-hour rolling volume tracker for a token.
    /// Requires administrator authorization.
    pub fn reset_token_volume_tracker(
        env: Env,
        caller: Address,
        token: Address,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        let tracker = VolumeTracker {
            window_start: env.ledger().timestamp(),
            volume: 0,
        };
        env.storage()
            .instance()
            .set(&DataKey::TokenVolumeTracker(token.clone()), &tracker);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "volume_tracker_reset"), token), caller);

        Ok(())
    }

    // ── Issue #48: Cryptographic KYC attestation ─────────────────────────────

    /// Admin registers or revokes a trusted KYC oracle Ed25519 public key.
    pub fn register_kyc_oracle(
        env: Env,
        caller: Address,
        oracle_pubkey: BytesN<32>,
        trusted: bool,
    ) -> Result<(), EscrowError> {
        caller.require_auth();
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        let key = DataKey::TrustedKycOracle(oracle_pubkey.clone());
        if trusted {
            env.storage().instance().set(&key, &true);
        } else {
            env.storage().instance().remove(&key);
        }
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "kyc_oracle_updated"), caller),
            (oracle_pubkey, trusted),
        );
        Ok(())
    }

    /// Record a KYC attestation for `user` signed by a trusted `oracle_pubkey`.
    ///
    /// The `signature` must be a valid Ed25519 signature over
    /// `profile_hash || timestamp_bytes` where `timestamp_bytes` is the
    /// little-endian u64 encoding of `attested_at`.
    /// Rejects untrusted oracles, future timestamps, stale replays, and attestations older than 24h.
    pub fn verify_kyc_attestation(
        env: Env,
        user: Address,
        profile_hash: BytesN<32>,
        attested_at: u64,
        signature: BytesN<64>,
        oracle_pubkey: BytesN<32>,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        user.require_auth();

        let is_trusted_oracle = env
            .storage()
            .instance()
            .get(&DataKey::TrustedKycOracle(oracle_pubkey.clone()))
            .unwrap_or(false);
        if !is_trusted_oracle {
            return Err(EscrowError::Unauthorized);
        }

        let now = env.ledger().timestamp();
        const MAX_AGE_SECS: u64 = 86_400;
        if attested_at > now {
            return Err(EscrowError::InvalidKycSignature);
        }
        if now - attested_at > MAX_AGE_SECS {
            return Err(EscrowError::KycAttestationExpired);
        }

        let key = DataKey::KycAttestation(user.clone());
        if let Some(existing) = env.storage().persistent().get::<_, KycAttestation>(&key) {
            if attested_at <= existing.attested_at {
                return Err(EscrowError::KycAttestationExpired);
            }
        }

        // Build message: profile_hash (32 bytes) || attested_at as little-endian u64 (8 bytes).
        let ts_bytes = attested_at.to_le_bytes();
        let mut msg_arr = [0u8; 40];
        for (i, b) in profile_hash.to_array().iter().enumerate() {
            msg_arr[i] = *b;
        }
        for (i, b) in ts_bytes.iter().enumerate() {
            msg_arr[32 + i] = *b;
        }
        let message = Bytes::from_array(&env, &msg_arr);

        env.crypto()
            .ed25519_verify(&oracle_pubkey, &message, &signature);

        let attestation = KycAttestation {
            profile_hash: profile_hash.clone(),
            oracle_pubkey: oracle_pubkey.clone(),
            attested_at,
        };
        env.storage().persistent().set(&key, &attestation);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        env.events().publish(
            (Symbol::new(&env, "kyc_verified"), user),
            (profile_hash, oracle_pubkey),
        );
        Ok(())
    }

    /// Return the stored KYC attestation for `user`, or error if none exists.
    pub fn get_kyc_attestation(env: Env, user: Address) -> Result<KycAttestation, EscrowError> {
        env.storage()
            .persistent()
            .get(&DataKey::KycAttestation(user))
            .ok_or(EscrowError::KycNotVerified)
    }

    // ── Issue #49: Cross-currency atomic swap bridge interface ────────────────

    /// Declare a swap route for an escrow's initial token leg.
    ///
    /// Only the escrow payer or an admin may set the swap route.
    /// Slippage is enforced by asserting `min_return_amount > 0`.
    pub fn declare_swap_route(
        env: Env,
        caller: Address,
        escrow_id: u64,
        route: SwapRoute,
    ) -> Result<(), EscrowError> {
        caller.require_auth();
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        if route.min_return_amount <= 0 {
            return Err(EscrowError::SlippageExceeded);
        }
        if route.token_path.len() < 2 {
            return Err(EscrowError::SwapFailed);
        }
        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&DataKey::Escrow(escrow_id))
            .ok_or(EscrowError::EscrowNotFound)?;
        if caller != record.payer && !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if record.status != EscrowStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }

        let swap_key = DataKey::SwapRoute(escrow_id);
        env.storage().persistent().set(&swap_key, &route);
        env.storage().persistent().extend_ttl(
            &swap_key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        env.events().publish(
            (Symbol::new(&env, "swap_route_set"), escrow_id),
            (route.router, route.min_return_amount),
        );
        Ok(())
    }

    /// Retrieve the swap route recorded for `escrow_id`.
    pub fn get_swap_route(env: Env, escrow_id: u64) -> Result<SwapRoute, EscrowError> {
        env.storage()
            .persistent()
            .get(&DataKey::SwapRoute(escrow_id))
            .ok_or(EscrowError::SwapFailed)
    }

    // ── Issue #66: Dynamic deposit collateralisation for untrusted anchors ────

    /// Stake tokens as anchor collateral. The caller (anchor) transfers
    /// `amount` to the contract and the staked balance is bound to `token`.
    pub fn anchor_stake(
        env: Env,
        anchor: Address,
        token: Address,
        amount: i128,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        if amount <= 0 {
            return Err(EscrowError::ZeroAmount);
        }
        anchor.require_auth();

        if !Self::is_token_whitelisted(env.clone(), token.clone()) {
            return Err(EscrowError::TokenNotWhitelisted);
        }

        let stake_key = DataKey::AnchorStake(anchor.clone());
        let time_key = DataKey::AnchorStakeTime(anchor.clone());
        let now = env.ledger().timestamp();

        let prev: Option<AnchorStake> = env.storage().persistent().get(&stake_key);
        let new_amount = match prev {
            Some(existing) => {
                if existing.token != token {
                    return Err(EscrowError::Unauthorized);
                }
                existing
                    .amount
                    .checked_add(amount)
                    .ok_or(EscrowError::ArithmeticOverflow)?
            }
            None => amount,
        };

        let updated = AnchorStake {
            token: token.clone(),
            amount: new_amount,
            staked_at: now,
        };
        env.storage().persistent().set(&stake_key, &updated);
        env.storage().persistent().extend_ttl(
            &stake_key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );
        env.storage().persistent().set(&time_key, &now);
        env.storage().persistent().extend_ttl(
            &time_key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        let token_client = token::Client::new(&env, &token);
        token_client.transfer(&anchor, &env.current_contract_address(), &amount);

        env.events()
            .publish((Symbol::new(&env, "anchor_staked"), anchor), amount);
        Ok(())
    }

    /// Admin slashes an anchor's stake when a dispute is resolved against it.
    pub fn slash_anchor_stake(
        env: Env,
        caller: Address,
        anchor: Address,
        slash_amount: i128,
        token: Address,
        slash_recipient: Address,
    ) -> Result<(), EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        caller.require_auth();
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if slash_amount <= 0 {
            return Err(EscrowError::ZeroAmount);
        }

        let stake_key = DataKey::AnchorStake(anchor.clone());
        let mut stake: AnchorStake = env
            .storage()
            .persistent()
            .get(&stake_key)
            .ok_or(EscrowError::NoStakeFound)?;

        if stake.token != token {
            return Err(EscrowError::Unauthorized);
        }
        if stake.amount < slash_amount {
            return Err(EscrowError::InsufficientStake);
        }

        stake.amount = stake
            .amount
            .checked_sub(slash_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().persistent().set(&stake_key, &stake);
        env.storage().persistent().extend_ttl(
            &stake_key,
            PERSISTENT_EXTEND_TTL_THRESHOLD,
            PERSISTENT_EXTEND_TTL_AMOUNT,
        );

        let token_client = token::Client::new(&env, &token);
        token_client.transfer(
            &env.current_contract_address(),
            &slash_recipient,
            &slash_amount,
        );

        env.events()
            .publish((Symbol::new(&env, "anchor_slashed"), anchor), slash_amount);
        Ok(())
    }

    /// Anchor withdraws staked tokens after the 14-day inactivity cooldown.
    pub fn anchor_unstake(env: Env, anchor: Address, token: Address) -> Result<i128, EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        anchor.require_auth();
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let stake_key = DataKey::AnchorStake(anchor.clone());
        let stake: AnchorStake = env
            .storage()
            .persistent()
            .get(&stake_key)
            .ok_or(EscrowError::NoStakeFound)?;

        if stake.token != token {
            return Err(EscrowError::Unauthorized);
        }

        const COOLDOWN_SECS: u64 = 14 * 24 * 3600;
        let now = env.ledger().timestamp();
        let cooldown_end = stake
            .staked_at
            .checked_add(COOLDOWN_SECS)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if now < cooldown_end {
            return Err(EscrowError::StakeCooldownNotMet);
        }

        let amount = stake.amount;
        env.storage().persistent().remove(&stake_key);
        env.storage()
            .persistent()
            .remove(&DataKey::AnchorStakeTime(anchor.clone()));

        if amount > 0 {
            let token_client = token::Client::new(&env, &token);
            token_client.transfer(&env.current_contract_address(), &anchor, &amount);
        }

        env.events()
            .publish((Symbol::new(&env, "anchor_unstaked"), anchor), amount);
        Ok(amount)
    }

    /// Return the current stake record for `anchor`.
    pub fn get_anchor_stake(env: Env, anchor: Address) -> Result<AnchorStake, EscrowError> {
        env.storage()
            .persistent()
            .get(&DataKey::AnchorStake(anchor))
            .ok_or(EscrowError::NoStakeFound)
    }

    // ── Issue #54: Merkle-proof membership for restricted beneficiary whitelists ─

    /// Admin sets the global SHA-256 Merkle root restricting eligible beneficiaries
    /// across all corridors that do not define a corridor-specific override.
    pub fn set_merkle_root(env: Env, caller: Address, root: BytesN<32>) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.storage()
            .instance()
            .set(&DataKey::BeneficiaryMerkleRoot, &root);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "merkle_root_set"), caller), root);
        Ok(())
    }

    /// Admin clears the global SHA-256 beneficiary Merkle root.
    pub fn clear_merkle_root(env: Env, caller: Address) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.storage()
            .instance()
            .remove(&DataKey::BeneficiaryMerkleRoot);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "merkle_root_cleared"), caller), true);
        Ok(())
    }

    /// Returns the currently configured global SHA-256 beneficiary Merkle root, if any.
    pub fn get_merkle_root(env: Env) -> Option<BytesN<32>> {
        env.storage()
            .instance()
            .get(&DataKey::BeneficiaryMerkleRoot)
    }

    /// Admin sets a SHA-256 Merkle root restricting eligible beneficiaries for a
    /// specific token settlement corridor.
    pub fn set_corridor_merkle_root(
        env: Env,
        caller: Address,
        token: Address,
        root: BytesN<32>,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.storage()
            .instance()
            .set(&DataKey::CorridorMerkleRoot(token.clone()), &root);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "corridor_root_set"), token),
            (caller, root),
        );
        Ok(())
    }

    /// Admin removes the corridor-specific SHA-256 Merkle root for `token`.
    pub fn clear_corridor_merkle_root(
        env: Env,
        caller: Address,
        token: Address,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }
        caller.require_auth();
        if !Self::check_is_admin(&env, &caller) {
            return Err(EscrowError::Unauthorized);
        }

        env.storage()
            .instance()
            .remove(&DataKey::CorridorMerkleRoot(token.clone()));
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events()
            .publish((Symbol::new(&env, "corridor_root_cleared"), token), caller);
        Ok(())
    }

    /// Returns the corridor-specific SHA-256 Merkle root for `token`, if configured.
    pub fn get_corridor_merkle_root(env: Env, token: Address) -> Option<BytesN<32>> {
        env.storage()
            .instance()
            .get(&DataKey::CorridorMerkleRoot(token))
    }

    /// Returns `true` when `token` is governed by either a corridor-specific or
    /// global beneficiary Merkle root.
    pub fn is_corridor_restricted(env: Env, token: Address) -> bool {
        Self::get_active_merkle_root(&env, &token).is_some()
    }

    /// Computes the canonical SHA-256 leaf digest for a beneficiary `Address`
    /// (`sha256(beneficiary.to_xdr())`). Because an XDR-encoded Soroban `Address`
    /// is 40 or 44 bytes (never 64 bytes), leaf preimages are length-separated
    /// from 64-byte internal Merkle pair preimages.
    pub fn compute_beneficiary_leaf(env: Env, beneficiary: Address) -> BytesN<32> {
        let encoded = beneficiary.to_xdr(&env);
        env.crypto().sha256(&encoded).into()
    }

    /// Verifies a SHA-256 sorted-pair Merkle inclusion proof for `leaf` against `root`.
    ///
    /// At each level the current digest and proof sibling are sorted
    /// lexicographically before hashing (`sha256(min(a, b) || max(a, b))`).
    /// Proofs deeper than `MAX_MERKLE_PROOF_DEPTH` are rejected.
    pub fn verify_merkle_proof(
        env: Env,
        leaf: BytesN<32>,
        proof: Vec<BytesN<32>>,
        root: BytesN<32>,
    ) -> bool {
        if proof.len() > MAX_MERKLE_PROOF_DEPTH {
            return false;
        }
        let mut computed_hash = leaf;
        for sibling in proof.iter() {
            computed_hash = Self::hash_merkle_pair(&env, &computed_hash, &sibling);
        }
        computed_hash == root
    }

    /// Convenience view checking whether `beneficiary` satisfies the active
    /// Merkle whitelist for `token` given `proof`. Returns `true` if `token`
    /// is unrestricted.
    pub fn verify_beneficiary_membership(
        env: Env,
        token: Address,
        beneficiary: Address,
        proof: Vec<BytesN<32>>,
    ) -> bool {
        Self::validate_corridor_beneficiary(&env, &token, &beneficiary, Some(&proof)).is_ok()
    }

    /// Releases a funded escrow to an anchor disbursement address after
    /// re-verifying the escrow beneficiary's Merkle inclusion proof against the
    /// corridor's current active Merkle root (supporting post-creation root rotation).
    pub fn release_to_anchor_with_proof(
        env: Env,
        escrow_id: u64,
        caller: Address,
        anchor_disbursement_address: Address,
        merkle_proof: Vec<BytesN<32>>,
    ) -> Result<(), EscrowError> {
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let record: EscrowRecord = env
            .storage()
            .persistent()
            .get(&DataKey::Escrow(escrow_id))
            .ok_or(EscrowError::EscrowNotFound)?;

        Self::validate_corridor_beneficiary(
            &env,
            &record.token,
            &record.beneficiary,
            Some(&merkle_proof),
        )?;

        Self::release_to_anchor(env, escrow_id, caller, anchor_disbursement_address)
    }

    // ── Issue #50: Batch escrow creation and settlement ──────────────────────

    /// Creates multiple escrows atomically in a single transaction, aggregating
    /// token transfers per `(payer, token)` pair into a single cumulative transfer
    /// to minimize cross-contract invocation and ledger gas overhead.
    pub fn batch_create_escrows(
        env: Env,
        items: Vec<EscrowInitParams>,
    ) -> Result<Vec<u64>, EscrowError> {
        let _guard = ReentrancyGuard::enter(&env)?;
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::NotInitialized);
        }

        let count = items.len();
        if count == 0 {
            return Err(EscrowError::EmptyDisbursement);
        }
        if count > MAX_BATCH_SIZE {
            return Err(EscrowError::TooManyDisbursements);
        }

        // Emergency circuit breaker (Issue 46): batch creation must not
        // bypass the pause that guards single escrow creation.
        Self::ensure_not_paused(&env)?;

        let current_time = env.ledger().timestamp();
        let allow_clawback = Self::is_allow_clawback_tokens(env.clone());

        let mut unique_payers: Vec<Address> = Vec::new(&env);
        let mut payer_token_totals: Vec<(Address, Address, i128)> = Vec::new(&env);

        // Pre-validation & aggregation pass: validate every item before auth,
        // state mutation, or token movement.
        for item in items.iter() {
            if item.amount <= 0 {
                return Err(EscrowError::ZeroAmount);
            }
            // Per-token minimum escrow floor (Issue 266), per item.
            Self::ensure_min_token_amount(&env, &item.token, item.amount)?;
            if item.cancellation_penalty_bps > 10_000 {
                return Err(EscrowError::InvalidBps);
            }
            if item.committed_rate.is_some_and(|rate| rate <= 0) {
                return Err(EscrowError::InvalidCommittedRate);
            }
            current_time
                .checked_add(item.lock_duration)
                .ok_or(EscrowError::ArithmeticOverflow)?;

            if !Self::is_token_whitelisted(env.clone(), item.token.clone()) {
                return Err(EscrowError::TokenNotWhitelisted);
            }
            if !allow_clawback && Self::is_token_clawback_enabled(env.clone(), item.token.clone()) {
                return Err(EscrowError::ClawbackNotAllowed);
            }

            // Enforce restricted-corridor Merkle-proof compliance (Issue 54).
            Self::validate_corridor_beneficiary(&env, &item.token, &item.beneficiary, None)?;

            let mut seen_payer = false;
            for existing_payer in unique_payers.iter() {
                if existing_payer == item.payer {
                    seen_payer = true;
                    break;
                }
            }
            if !seen_payer {
                unique_payers.push_back(item.payer.clone());
            }

            Self::accumulate_transfer(
                &mut payer_token_totals,
                &item.payer,
                &item.token,
                item.amount,
            )?;
        }

        // Authenticate each distinct payer once.
        for payer in unique_payers.iter() {
            payer.require_auth();
        }

        // Enforce & update rolling 1-hour volume governor per cumulative `(payer, token)` flow.
        for entry in payer_token_totals.iter() {
            let (payer, token_addr, cumulative_amount) = entry;
            let mut tracker: VolumeTracker = env
                .storage()
                .instance()
                .get(&DataKey::TokenVolumeTracker(token_addr.clone()))
                .unwrap_or(VolumeTracker {
                    window_start: current_time,
                    volume: 0,
                });

            if current_time >= tracker.window_start.saturating_add(ROLLING_WINDOW_SECONDS) {
                tracker.window_start = current_time;
                tracker.volume = 0;
            }

            let volume_limit = Self::get_token_volume_limit(env.clone(), token_addr.clone());
            if volume_limit > 0 {
                let is_exempt = Self::check_is_admin(&env, &payer)
                    || Self::is_institutional_anchor(env.clone(), payer.clone());
                if !is_exempt {
                    let projected_volume = tracker
                        .volume
                        .checked_add(cumulative_amount)
                        .ok_or(EscrowError::ArithmeticOverflow)?;
                    if projected_volume > volume_limit {
                        return Err(EscrowError::HourlyVolumeLimitExceeded);
                    }
                }
            }

            tracker.volume = tracker
                .volume
                .checked_add(cumulative_amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;

            env.storage()
                .instance()
                .set(&DataKey::TokenVolumeTracker(token_addr), &tracker);
        }

        let start_counter: u64 = env
            .storage()
            .instance()
            .get(&DataKey::EscrowCounter)
            .ok_or(EscrowError::NotInitialized)?;
        let final_counter = start_counter
            .checked_add(u64::from(count))
            .ok_or(EscrowError::ArithmeticOverflow)?;

        // Execute ONE cumulative token transfer per `(payer, token)` pair.
        let contract_address = env.current_contract_address();
        for entry in payer_token_totals.iter() {
            let (payer, token_addr, cumulative_amount) = entry;
            token::Client::new(&env, &token_addr).transfer(
                &payer,
                &contract_address,
                &cumulative_amount,
            );
        }

        // Persist all escrow records and terms.
        let mut created_ids: Vec<u64> = Vec::new(&env);
        let mut counter = start_counter;
        for item in items.iter() {
            counter += 1;
            let unlock_timestamp = current_time
                .checked_add(item.lock_duration)
                .ok_or(EscrowError::ArithmeticOverflow)?;

            let mut record = EscrowRecord {
                payer: item.payer.clone(),
                beneficiary: item.beneficiary.clone(),
                token: item.token.clone(),
                amount: item.amount,
                profile_hash: item.profile_hash.clone(),
                status: EscrowStatus::Funded,
                unlock_timestamp,
                last_ledger_sequence: env.ledger().sequence(),
            };

            let key = DataKey::Escrow(counter);
            Self::save_escrow_record(&env, counter, &mut record);

            Self::append_escrow_index(&env, &item.payer, counter, true)?;
            Self::append_escrow_index(&env, &item.beneficiary, counter, false)?;

            env.storage().persistent().extend_ttl(
                &key,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            );

            let terms_key = DataKey::EscrowTerms(counter);
            env.storage().persistent().set(
                &terms_key,
                &EscrowTerms {
                    created_at: current_time,
                    cancellation_penalty_bps: item.cancellation_penalty_bps,
                    referrer: item.referrer,
                    committed_rate: item.committed_rate,
                    hashlock: item.hashlock.clone(),
                    secondary_beneficiary: item.secondary_beneficiary.clone(),
                },
            );
            env.storage().persistent().extend_ttl(
                &terms_key,
                PERSISTENT_EXTEND_TTL_THRESHOLD,
                PERSISTENT_EXTEND_TTL_AMOUNT,
            );

            if let Some(hashlock) = item.hashlock {
                let h_key = DataKey::Hashlock(counter);
                env.storage().persistent().set(&h_key, &hashlock);
                env.storage().persistent().extend_ttl(
                    &h_key,
                    PERSISTENT_EXTEND_TTL_THRESHOLD,
                    PERSISTENT_EXTEND_TTL_AMOUNT,
                );
            }

            if let Some(secondary) = item.secondary_beneficiary {
                let s_key = DataKey::SecondaryBeneficiary(counter);
                env.storage().persistent().set(&s_key, &secondary);
                env.storage().persistent().extend_ttl(
                    &s_key,
                    PERSISTENT_EXTEND_TTL_THRESHOLD,
                    PERSISTENT_EXTEND_TTL_AMOUNT,
                );
            }

            env.events().publish(
                (symbol_short!("created"), counter),
                (item.payer.clone(), item.amount, item.profile_hash.clone()),
            );
            Self::emit_escrow_event(
                &env,
                EVENT_ACTION_CREATED,
                counter,
                &item.token,
                item.amount,
                &item.payer,
                &item.beneficiary,
                &item.profile_hash,
            );
            created_ids.push_back(counter);
        }

        Self::increment_escrow_status_count(&env, EscrowStatus::Funded, u64::from(count))?;
        env.storage()
            .instance()
            .set(&DataKey::EscrowCounter, &final_counter);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_EXTEND_TTL_THRESHOLD, INSTANCE_EXTEND_TTL_AMOUNT);

        env.events().publish(
            (Symbol::new(&env, "batch_created"), count),
            (start_counter + 1, final_counter),
        );

        Ok(created_ids)
    }

    /// Iterates through confirmed anchor order IDs and releases each funded
    /// escrow to its beneficiary in a single transaction, aggregating treasury
    /// and recipient token transfers per token. Requires primary admin authorization.
    pub fn batch_release(env: Env, escrow_ids: Vec<u64>) -> Result<(), EscrowError> {
        let admin: Address = env
            .storage()
            .instance()
            .get(&DataKey::Admin)
            .ok_or(EscrowError::NotInitialized)?;
        Self::batch_release_internal(env, admin, None, escrow_ids)
    }

    /// Batch-releases confirmed escrow IDs to a single `anchor_disbursement_address`
    /// with aggregated payout and treasury transfers per token. Caller must be an
    /// admin or the payer of every escrow in the batch.
    pub fn batch_release_to_anchor(
        env: Env,
        caller: Address,
        anchor_disbursement_address: Address,
        escrow_ids: Vec<u64>,
    ) -> Result<(), EscrowError> {
        Self::batch_release_internal(env, caller, Some(anchor_disbursement_address), escrow_ids)
    }
}
