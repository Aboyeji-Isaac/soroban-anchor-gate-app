use soroban_sdk::{contracttype, Address, BytesN, Vec};

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EscrowStatus {
    Funded,
    Disbursed,
    Refunded,
    Disputed,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContractSummary {
    pub total_escrows: u64,
    pub funded_escrows: u64,
    pub disbursed_escrows: u64,
    pub refunded_escrows: u64,
    pub disputed_escrows: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowRecord {
    pub payer: Address,
    pub beneficiary: Address,
    pub token: Address,
    pub amount: i128,
    pub profile_hash: BytesN<32>,
    pub status: EscrowStatus,
    pub unlock_timestamp: u64,
    pub last_ledger_sequence: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowInitParams {
    pub payer: Address,
    pub beneficiary: Address,
    pub token: Address,
    pub amount: i128,
    pub profile_hash: BytesN<32>,
    pub lock_duration: u64,
    pub cancellation_penalty_bps: u32,
    pub referrer: Option<Address>,
    pub committed_rate: Option<i128>,
    pub hashlock: Option<BytesN<32>>,
    pub secondary_beneficiary: Option<Address>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowTerms {
    pub created_at: u64,
    pub cancellation_penalty_bps: u32,
    pub referrer: Option<Address>,
    pub committed_rate: Option<i128>,
    pub hashlock: Option<BytesN<32>>,
    pub secondary_beneficiary: Option<Address>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowStream {
    pub payer: Address,
    pub beneficiary: Address,
    pub token: Address,
    pub rate_per_second: i128,
    pub last_withdrawn: u64,
    pub end_time: u64,
    pub terminated: bool,
    pub withdraw_delegate: Option<Address>,
    pub paused_at: Option<u64>,
    pub total_paused_secs: u64,
}

/// A single leg of a split payout: one off-chain bank-account commitment that
/// receives a fixed share of an escrow's distributable balance.
///
/// `commitment_hash` is an opaque 32-byte digest that binds the on-chain leg to
/// the anchor's off-chain disbursement instruction (e.g. a hash of the
/// beneficiary bank account + reference), so auditors can reconcile each
/// tracking event against the anchor's ledger without exposing PII on-chain.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisbursementCommitment {
    pub recipient: Address,
    pub amount: i128,
    pub commitment_hash: BytesN<32>,
}

/// One row of a paginated audit export: the escrow identifier paired with
/// its current on-chain record.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowEntry {
    pub escrow_id: u64,
    pub record: EscrowRecord,
}

/// Proposal for token whitelist modification requiring multi-admin consensus.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WhitelistProposal {
    pub proposal_id: u64,
    pub token: Address,
    pub whitelisted: bool,
    pub proposer: Address,
    pub executed: bool,
}

/// Rolling 1-hour volume tracker for an asset.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeTracker {
    pub window_start: u64,
    pub volume: i128,
}

/// Settlement proposal for mutual split between payer and beneficiary.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettlementProposal {
    pub escrow_id: u64,
    pub proposer: Address,
    pub payer_bps: u32,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Admin,
    Treasury,
    FeeBps,
    EscrowCounter,
    EscrowStatusCount(EscrowStatus),
    Escrow(u64),
    TokenWhitelisted(Address),
    WhitelistActive,
    // Clawback compatibility layer (Issue 51)
    TokenClawbackFlag(Address),
    AllowClawbackTokens,
    // Decentralized keeper incentives (Issue 52)
    KeeperBountyBps,
    // Upgradeable contract proxy & migration (Issue 53)
    ContractVersion,
    // Multi-token whitelist voting & admin registry (Issue 59)
    AdminRegistry(Address),
    AdminCount,
    WhitelistProposal(u64),
    ProposalCounter,
    // Rate-limiting volume governor (Issue 57)
    TokenVolumeLimit(Address),
    TokenVolumeTracker(Address),
    InstitutionalAnchor(Address),
    EscrowTerms(u64),
    RateOracle,
    MaxRateDeviationBps,
    RateDispute(u64),
    StreamCounter,
    Stream(u64),
    // Cross-contract reentrancy lock (Issue 67)
    ReentrancyLock,
    // Cryptographic hashlock HTLC release (Issue 65)
    Hashlock(u64),
    // Secondary beneficiary fallback routing (Issue 64)
    SecondaryBeneficiary(u64),
    // Partial dispute settlements with mutual consent (Issue 58)
    SettlementProposal(u64),
    DisputeEvidence(u64),
    // Cryptographic KYC attestation (Issue 48)
    KycAttestation(Address),
    TrustedKycOracle(BytesN<32>),
    // Cross-currency atomic swap bridge (Issue 49)
    SwapRoute(u64),
    // Dynamic anchor collateralisation (Issue 66)
    AnchorStake(Address),
    AnchorStakeTime(Address),
    // Merkle-proof beneficiary whitelist (Issue 54)
    BeneficiaryMerkleRoot,
    CorridorMerkleRoot(Address),
    // Bounded payer and beneficiary escrow ID indexes (Issue 256)
    EscrowPayerIndex(Address, u64),
    EscrowBeneficiaryIndex(Address, u64),
    EscrowPayerIndexCount(Address),
    EscrowBeneficiaryIndexCount(Address),
    // Emergency circuit-breaker pause (Issue 46)
    EmergencyPauseState,
    // Minimum escrow amount floor per token (Issue 266)
    MinTokenAmount(Address),
    // Escrow lock duration bounds (Issue 258)
    MinLockDuration,
    MaxLockDuration,
    // Milestone-based phased escrow disbursement (Issue 45)
    EscrowMilestones(u64),
    // Timelocked tiered platform fee configuration (Issue 44)
    FeeConfig,
}

/// Emergency circuit-breaker state (Issue 46).
///
/// `paused` is the stored flag; readers must also compare
/// `expiration_timestamp` against the ledger timestamp, because the pause
/// auto-expires (reverts to active) once that time passes even though the
/// stored record is retained for audit. `initiator` is the admin who most
/// recently paused the contract, or `None` if it has never been paused.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmergencyPauseState {
    pub paused: bool,
    pub initiator: Option<Address>,
    pub expiration_timestamp: u64,
}

/// Stored KYC attestation: profile hash + oracle pubkey + attestation timestamp.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KycAttestation {
    pub profile_hash: BytesN<32>,
    pub oracle_pubkey: BytesN<32>,
    pub attested_at: u64,
}

/// A single hop in a cross-currency swap route.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SwapRoute {
    pub router: Address,
    pub token_path: Vec<Address>,
    pub min_return_amount: i128,
}

/// Collateral record for an anchor's on-chain stake.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnchorStake {
    pub token: Address,
    pub amount: i128,
    pub staked_at: u64,
}

/// Lifecycle state of a single escrow milestone tranche (Issue 45).
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MilestoneStatus {
    Pending,
    Approved,
    Refunded,
}

/// One tranche of a milestone-gated escrow (Issue 45).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Milestone {
    pub amount: i128,
    pub description_hash: BytesN<32>,
    pub status: MilestoneStatus,
}

/// Platform fee configuration with optional timelocked rate update (Issue 44).
///
/// `pending_fee_change`, when present, holds two `u64` values:
/// `[proposed_fee_bps, proposed_at_timestamp]`.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeeConfig {
    pub fee_recipient: Address,
    pub fee_bps: u32,
    pub pending_fee_change: Option<Vec<u64>>,
}
