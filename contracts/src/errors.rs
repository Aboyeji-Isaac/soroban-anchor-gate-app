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
    // Emergency circuit-breaker pause (Issue 46)
    ContractPaused = 39,
    InvalidPauseDuration = 40,
    // Minimum escrow amount floor per token (Issue 266)
    BelowMinimumAmount = 41,
    InvalidMinAmount = 42,
}
