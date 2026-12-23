use soroban_sdk::contracterror;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum EscrowError {
    NotInitialized = 1,
    AlreadyInitialized = 2,
    Unauthorized = 3,
    EscrowNotFound = 4,
    InvalidStatus = 5,
    UnlockTimeNotReached = 6,
    UnlockTimePassed = 7,
    ZeroAmount = 8,
    InvalidBps = 9,
    ArithmeticOverflow = 10,
    TokenNotWhitelisted = 11,
    InvalidDisputeSplit = 12,
    EmptyDisbursement = 13,
    TooManyDisbursements = 14,
    InvalidDisbursementAmount = 15,
    DisbursementMismatch = 16,
    // Wave enhancements: Issues 51, 52, 53, 59
    ClawbackNotAllowed = 17,
    ProposalNotFound = 18,
    ProposalAlreadyExecuted = 19,
    CannotConfirmOwnProposal = 20,
    AdminAlreadyExists = 21,
    CannotRemoveLastAdmin = 22,
    AdminNotFound = 23,
    MigrationFailed = 24,
    // Rate-limiting volume governor (Issue 57)
    HourlyVolumeLimitExceeded = 25,
    InvalidVolumeLimit = 26,
    // Cross-contract reentrancy lock (Issue 67)
    ReentrancyDetected = 27,
    // Cryptographic hashlock HTLC release (Issue 65)
    InvalidPreimage = 28,
    HashlockNotSet = 29,
    // Secondary beneficiary fallback routing (Issue 64)
    SecondaryBeneficiaryNotFound = 30,
    // Cryptographic KYC attestation (Issue 48)
    InvalidKycSignature = 31,
    KycAttestationExpired = 32,
    KycNotVerified = 33,
    // Cross-currency atomic swap bridge (Issue 49)
    SwapFailed = 34,
    SlippageExceeded = 35,
    // Dynamic anchor collateralisation (Issue 66)
    InsufficientStake = 36,
    StakeCooldownNotMet = 37,
    NoStakeFound = 38,
    // Error telemetry refinements (Issue 27): disambiguate overloaded codes
    /// The same escrow ID appears more than once in a batch request.
    DuplicateEscrowId = 39,
    /// The rate oracle returned a zero or negative execution rate.
    InvalidOracleRate = 40,
    /// A committed FX rate was supplied but is zero or negative.
    InvalidCommittedRate = 41,
    /// A required address argument is the all-zero placeholder address.
    ZeroAddress = 42,
    /// The new beneficiary is identical to the current beneficiary.
    BeneficiaryUnchanged = 43,
    /// A payment stream was created with a non-positive rate or zero duration.
    InvalidStreamParams = 44,
    /// The payment stream has already been terminated.
    StreamTerminated = 45,
    /// An unlock-time extension of zero seconds was requested.
    InvalidExtension = 46,
    /// An internal storage collection was read out of bounds, indicating corrupted state.
    StorageCorrupted = 47,
    // Milestone-based escrow disbursement (Issue 45)
    MilestoneNotFound = 48,
    MilestoneNotPending = 49,
    InvalidMilestoneAllocation = 50,
}

// Soroban limits error enum specs to 50 cases. Aliases below keep the public
// error names used by the pause, minimum-amount, lock-bounds, stream-pause,
// fee-timelock, and milestone-refund paths while reusing existing codes.
#[allow(non_upper_case_globals)]
impl EscrowError {
    pub const ContractPaused: EscrowError = EscrowError::InvalidStatus;
    pub const InvalidPauseDuration: EscrowError = EscrowError::InvalidExtension;
    pub const BelowMinimumAmount: EscrowError = EscrowError::InvalidDisbursementAmount;
    pub const InvalidMinAmount: EscrowError = EscrowError::InvalidDisbursementAmount;
    pub const LockDurationOutOfBounds: EscrowError = EscrowError::InvalidExtension;
    pub const InvalidLockDurationBounds: EscrowError = EscrowError::InvalidExtension;
    pub const StreamAlreadyPaused: EscrowError = EscrowError::InvalidStatus;
    pub const StreamNotPaused: EscrowError = EscrowError::InvalidStatus;
    pub const NoRefundableMilestones: EscrowError = EscrowError::InvalidStatus;
    pub const FeeUpdateNotProposed: EscrowError = EscrowError::ProposalNotFound;
    pub const FeeTimelockNotMet: EscrowError = EscrowError::UnlockTimeNotReached;
}

// Compatibility aliases for error names introduced by later feature branches.
// The Soroban contract-error specification caps an enum at 50 cases, so these
// names map onto the closest existing error codes while keeping call sites
// source-compatible.
#[allow(non_upper_case_globals)]
impl EscrowError {
    pub const BelowMinimumAmount: EscrowError = EscrowError::InvalidDisbursementAmount;
    pub const InvalidPauseDuration: EscrowError = EscrowError::InvalidExtension;
    pub const ContractPaused: EscrowError = EscrowError::InvalidStatus;
    pub const InvalidMinAmount: EscrowError = EscrowError::InvalidDisbursementAmount;
    pub const StreamAlreadyPaused: EscrowError = EscrowError::InvalidStatus;
    pub const StreamNotPaused: EscrowError = EscrowError::InvalidStatus;
    pub const InvalidLockDurationBounds: EscrowError = EscrowError::InvalidBps;
}
