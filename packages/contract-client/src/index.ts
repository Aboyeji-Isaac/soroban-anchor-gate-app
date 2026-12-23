/**
 * Type-safe client helpers for the Soroban Anchor Gate escrow contract.
 *
 * The module builds contract invocation arguments and operations, validates
 * client configuration and user input, and parses contract results into
 * ergonomic TypeScript values. It also re-exports the TTL inspector, SEP-38
 * quote helpers, and exact token unit conversion utilities that make up the
 * public SDK surface.
 *
 * @packageDocumentation
 */

import {
  Account,
  Address,
  Contract,
  Operation,
  BASE_FEE,
  StrKey,
  TransactionBuilder,
  nativeToScVal,
  rpc,
  scValToNative,
  xdr,
} from "@stellar/stellar-sdk";
import { createHash } from "crypto";
import { parseHashlockBytes, verifyPreimageMatchesHashlock } from "./crypto";
import { createEscrowEventIterator } from "./events";
import type { EscrowEvent, WatchEscrowOptions } from "./events";
import { validateNetworkConfig, validateRpcUrl } from "./config";
import type { NetworkName } from "./config";
import {
  calculateStreamTotalAmount,
  decodeEscrowStream,
  escrowInitParamsToScVal,
} from "./encoding";
import type { EscrowInitParamsInput, EscrowStream } from "./encoding";
import {
  disbursementCommitmentsToScVal,
  scValToEscrowsPaginated,
  scValToAnchorStake,
  scValToKycAttestation,
  scValToSwapRoute,
  swapRouteToScVal,
  anchorStakeToScVal,
} from "./encoding";
import type {
  DisbursementCommitment,
  EscrowEntry,
  AnchorStake,
  SwapRoute,
} from "./encoding";

/**
 * Connection and network settings required by {@link EscrowGateClient}.
 *
 * The optional `network` identity is available when settings come from
 * {@link createClientConfig}. Existing callers may continue to provide their
 * own RPC URL and passphrase without it.
 */
export interface ClientConfig {
  /** Soroban contract ID encoded as a Stellar `C...` contract address. */
  contractId: string;
  /** Selected preset identity when using a network configuration. */
  network?: NetworkName;
  /** Soroban RPC endpoint used to simulate and submit transactions. */
  rpcUrl: string;
  /** Stellar network passphrase, for example `Test SDF Network ; September 2015`. */
  networkPassphrase: string;
}

/**
 * Arguments for creating a new escrow through `create_escrow`.
 */
export interface EscrowCreateParams {
  /** Stellar account funding and owning the escrow. */
  payer: string;
  /** Stellar account that can receive the escrowed funds. */
  beneficiary: string;
  /** Token contract address used for the escrow amount. */
  token: string;
  /** Amount in the token's smallest unit (stroops for seven-decimal tokens). */
  amount: bigint;
  /** SHA-256 hash of the beneficiary routing profile, as 64 hexadecimal characters. */
  profileHashHex: string;
  /** Number of seconds the funds remain locked before refunds are allowed. */
  lockDurationSeconds: bigint;
}

/**
 * Arguments for releasing an escrowed payment to an anchor disbursement
 * address through `release_to_anchor`.
 */
export interface ReleaseToAnchorParams {
  /** Identifier of the escrow to release. */
  escrowId: bigint;
  /** Stellar account authorized to invoke the release. */
  caller: string;
  /** Anchor-controlled Stellar account that receives the funds. */
  anchorDisbursementAddress: string;
}

/**
 * On-chain escrow lifecycle states returned by `get_escrow`.
 */
export enum EscrowContractState {
  /** Funds are locked and awaiting release or refund. */
  Funded = "Funded",
  /** Funds were released to the anchor. */
  Disbursed = "Disbursed",
  /** Funds were returned to the payer. */
  Refunded = "Refunded",
  /** The escrow is subject to an active dispute. */
  Disputed = "Disputed",
}

/**
 * Numeric error codes emitted by the escrow contract.
 *
 * The values match the contract's `Error` enum and can be compared against
 * diagnostic events or simulation failures.
 */
export enum EscrowError {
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
  ClawbackNotAllowed = 17,
  ProposalNotFound = 18,
  ProposalAlreadyExecuted = 19,
  CannotConfirmOwnProposal = 20,
  AdminAlreadyExists = 21,
  CannotRemoveLastAdmin = 22,
  AdminNotFound = 23,
  MigrationFailed = 24,
  HourlyVolumeLimitExceeded = 25,
  InvalidVolumeLimit = 26,
  ReentrancyDetected = 27,
  InvalidPreimage = 28,
  HashlockNotSet = 29,
  SecondaryBeneficiaryNotFound = 30,
  InvalidKycSignature = 31,
  KycAttestationExpired = 32,
  KycNotVerified = 33,
  SwapFailed = 34,
  SlippageExceeded = 35,
  InsufficientStake = 36,
  StakeCooldownNotMet = 37,
  NoStakeFound = 38,
}

/**
 * Arguments for resolving a disputed escrow through `resolve_dispute`.
 */
export interface ResolveDisputeParams {
  /** Identifier of the escrow to resolve. */
  escrowId: bigint;
  /** Stellar account authorized to resolve the dispute. */
  caller: string;
  /** Share awarded to the payer, in basis points out of 10,000. */
  payerBps: number;
  /** Share awarded to the beneficiary, in basis points out of 10,000. */
  beneficiaryBps: number;
}

/**
 * Arguments for proposing a mutual dispute settlement through
 * `propose_settlement_by`.
 */
export interface ProposeSettlementByParams {
  /** Identifier of the funded escrow to settle (`u64`). */
  escrowId: bigint;
  /** Stellar account proposing the split (payer or beneficiary). */
  caller: string;
  /** Share awarded to the payer, in basis points from `0` to `10_000` (`u32`). */
  payerBps: number;
}

/**
 * Arguments for accepting a pending mutual dispute settlement through
 * `accept_settlement_by`.
 */
export interface AcceptSettlementByParams {
  /** Identifier of the escrow with a pending settlement proposal (`u64`). */
  escrowId: bigint;
  /** Counterparty Stellar account accepting the settlement proposal. */
  caller: string;
}

/**
 * Arguments for creating a recurring payment stream through `create_stream`.
 */
export interface CreateStreamParams {
  /** Stellar account funding and owning the payment stream. */
  payer: string;
  /** Stellar account authorized to withdraw streamed funds. */
  beneficiary: string;
  /** Token contract address used for the stream. */
  token: string;
  /** Streaming rate in the token's smallest unit per second (`i128`, positive). */
  ratePerSecond: bigint;
  /** Stream duration in seconds (`u64`, positive). */
  durationSeconds: bigint;
}

/**
 * Arguments for terminating an active recurring payment stream through
 * `terminate_stream`.
 */
export interface TerminateStreamParams {
  /** Identifier of the payment stream to terminate (`u64`). */
  streamId: bigint;
  /** Stellar account of the stream's payer. */
  payer: string;
}

/**
 * Arguments for configuring an HTLC SHA-256 hashlock on a funded escrow
 * through `set_hashlock`.
 */
export interface SetHashlockParams {
  /** Identifier of the funded escrow to lock (`u64`). */
  escrowId: bigint;
  /** Stellar account authorized to configure the hashlock (payer or admin). */
  caller: string;
  /** 32-byte SHA-256 hashlock digest as 64 hex characters or 32-byte `Uint8Array`. */
  hashlock: string | Uint8Array;
}

/**
 * Arguments for releasing a hashlocked escrow with its secret preimage through
 * `release_with_preimage`.
 */
export interface ReleaseWithPreimageParams {
  /** Identifier of the hashlocked escrow to release (`u64`). */
  escrowId: bigint;
  /** Secret preimage (`Uint8Array` or UTF-8 `string`) whose SHA-256 matches the hashlock. */
  preimage: Uint8Array | string;
  /**
   * Optional expected 32-byte hashlock (64-char hex or 32-byte `Uint8Array`).
   * When supplied, the SDK verifies `SHA-256(preimage) === expectedHashlock`
   * client-side before building the transaction.
   */
  expectedHashlock?: string | Uint8Array;
}

/**
 * Arguments for updating the token whitelist through `set_token_whitelist`.
 */
export interface SetTokenWhitelistParams {
  /** Stellar account authorized to update the whitelist. */
  caller: string;
  /** Token contract address to update. */
  token: string;
  /** Whether the token should be allowed for escrow creation. */
  whitelisted: boolean;
}

/**
 * Decoded view of an escrow record returned by `get_escrow`.
 */
export interface EscrowRecordView {
  /** Stellar account that funded the escrow. */
  payer: string;
  /** Stellar account that can receive the escrowed funds. */
  beneficiary: string;
  /** Token contract address used for the escrow amount. */
  token: string;
  /** Escrowed amount in the token's smallest unit. */
  amount: bigint;
  /** SHA-256 hash of the beneficiary routing profile, as hexadecimal. */
  profileHashHex: string;
  /** Current lifecycle state of the escrow. */
  status: EscrowContractState;
  /** Unix timestamp, in seconds, when the escrow becomes refundable. */
  unlockTimestamp: bigint;
}

const U64_MAX = (1n << 64n) - 1n;
const MAX_SETTLEMENT_BPS = 10_000;

function assertValidU64(value: bigint, field: string): void {
  if (typeof value !== "bigint" || value < 0n || value > U64_MAX) {
    throw new Error(`${field} must be a non-negative u64 bigint`);
  }
}

function assertFormattedAddress(address: string, field: string): void {
  if (
    typeof address !== "string" ||
    address.trim() !== address ||
    !isValidAddress(address)
  ) {
    throw new Error(`Invalid ${field} address: ${String(address)}`);
  }
}

/**
 * Validates the connection settings for an {@link EscrowGateClient}.
 *
 * @param config - Client configuration to validate.
 * @throws {Error} If the contract ID, RPC URL, or network passphrase is
 *   missing or malformed.
 *
 * @example
 * ```ts
 * validateClientConfig({
 *   contractId: "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT",
 *   rpcUrl: "https://soroban-testnet.stellar.org",
 *   networkPassphrase: "Test SDF Network ; September 2015",
 * });
 * ```
 */
export function validateClientConfig(config: ClientConfig): void {
  if (!config || typeof config !== "object") {
    throw new TypeError("Client configuration is required");
  }
  if (!config.contractId || !StrKey.isValidContract(config.contractId)) {
    throw new Error(`Invalid contract ID format: ${config.contractId}`);
  }
  validateRpcUrl(config.rpcUrl);
  if (
    typeof config.networkPassphrase !== "string" ||
    config.networkPassphrase.trim() === ""
  ) {
    throw new Error("Network passphrase cannot be empty");
  }
  if (config.network !== undefined) validateNetworkConfig(config);
}

/**
 * Checks whether a string is a valid Stellar account or contract address.
 *
 * @param address - Candidate `G...` account or `C...` contract address.
 * @returns `true` when the address has a valid StrKey encoding.
 */
export function isValidAddress(address: string): boolean {
  return (
    StrKey.isValidEd25519PublicKey(address) || StrKey.isValidContract(address)
  );
}

/**
 * Computes the SHA-256 hash used to store a beneficiary routing profile
 * on-chain.
 *
 * Leading and trailing whitespace is ignored so equivalent profiles produce
 * the same hash. The returned value is lowercase hexadecimal and is always 64
 * characters long.
 *
 * @param routingInfo - Raw routing information, such as an IBAN or bank
 *   account reference.
 * @returns Lowercase SHA-256 hash as hexadecimal.
 * @throws {Error} If `routingInfo` is empty or contains only whitespace.
 */
export function computeProfileHash(routingInfo: string): string {
  if (!routingInfo || routingInfo.trim() === "") {
    throw new Error("Routing information cannot be empty");
  }
  return createHash("sha256").update(routingInfo.trim()).digest("hex");
}

/**
 * Validates that a profile hash is exactly 32 bytes of hexadecimal text.
 *
 * @param hashHex - Candidate SHA-256 hash.
 * @throws {Error} If the value is not 64 hexadecimal characters.
 */
export function validateProfileHashHex(hashHex: string): void {
  const hexRegex = /^[0-9a-fA-F]{64}$/;
  if (!hexRegex.test(hashHex)) {
    throw new Error("profileHash must be exactly 32 bytes (64 hex characters)");
  }
}

/**
 * Converts a human-readable token amount to its integer representation.
 *
 * This helper is kept for backwards compatibility. New code should prefer
 * {@link toStroops}, which supports exact decimal exponents and reports
 * sub-stroop precision explicitly.
 *
 * @param amountStr - Non-negative decimal amount string.
 * @param decimals - Number of decimal places used by the token. Defaults to `7`.
 * @returns The amount scaled by `10^decimals`.
 * @throws {Error} If the amount is empty, negative, non-numeric, or has more
 *   fractional digits than `decimals`.
 */
export function parseTokenAmount(
  amountStr: string,
  decimals: number = 7
): bigint {
  if (!amountStr || isNaN(Number(amountStr)) || Number(amountStr) < 0) {
    throw new Error(`Invalid token amount string: ${amountStr}`);
  }
  const parts = amountStr.trim().split(".");
  const integerPart = parts[0] || "0";
  let fractionalPart = parts[1] || "";

  if (fractionalPart.length > decimals) {
    throw new Error(`Amount exceeds maximum supported decimals (${decimals})`);
  }

  fractionalPart = fractionalPart.padEnd(decimals, "0");
  const fullStr = integerPart + fractionalPart;
  return BigInt(fullStr);
}

/**
 * Converts an integer token amount to a human-readable decimal string.
 *
 * This helper is kept for backwards compatibility. New code should prefer
 * {@link fromStroops}, which validates the amount type at runtime.
 *
 * @param amount - Non-negative scaled integer amount.
 * @param decimals - Number of decimal places used by the token. Defaults to `7`.
 * @returns Decimal string with trailing fractional zeroes removed.
 * @throws {Error} If `amount` is negative.
 */
export function formatTokenAmount(
  amount: bigint,
  decimals: number = 7
): string {
  if (amount < 0n) {
    throw new Error("Token amount cannot be negative");
  }
  const str = amount.toString().padStart(decimals + 1, "0");
  const integerPart = str.slice(0, str.length - decimals);
  const fractionalPart = str.slice(str.length - decimals).replace(/0+$/, "");
  return fractionalPart ? `${integerPart}.${fractionalPart}` : integerPart;
}

/**
 * Client for building Soroban invocations targeting the Anchor Gate escrow
 * contract.
 *
 * The client is stateless and does not submit transactions. It validates
 * inputs, encodes contract arguments with the Stellar SDK, and returns
 * operations that callers can add to a `TransactionBuilder`, simulate, sign,
 * and submit through their preferred RPC or wallet flow.
 *
 * @example
 * ```ts
 * const client = new EscrowGateClient({
 *   contractId: "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT",
 *   rpcUrl: "https://soroban-testnet.stellar.org",
 *   networkPassphrase: "Test SDF Network ; September 2015",
 * });
 *
 * const operation = client.buildOperation(
 *   "get_escrow",
 *   client.buildGetEscrowTx(1n)
 * );
 * ```
 */
export class EscrowGateClient {
  /** Stellar SDK contract wrapper bound to {@link ClientConfig.contractId}. */
  public readonly contract: Contract;

  /**
   * Creates a client and validates the supplied configuration.
   *
   * @param config - Contract ID, RPC URL, and network passphrase.
   * @throws {Error} If the configuration is invalid.
   */
  constructor(public readonly config: ClientConfig) {
    validateClientConfig(config);
    this.contract = new Contract(config.contractId);
  }

  /**
   * Watches lifecycle events for one escrow as an asynchronous iterator.
   *
   * The stream begins at the RPC's latest closed ledger and yields later
   * events in ledger order. It polls every four seconds by default, retries
   * transient RPC failures with bounded exponential backoff, and deduplicates
   * overlapping pages using ledger, transaction, operation, and event IDs.
   * Call the iterator's `return()` method (or break from `for await`) to stop
   * polling and clear its timer.
   *
   * @param escrowId - Positive escrow identifier stored by the contract as a
   *   `u64`; escrow IDs begin at `1n`.
   * @param options - Optional polling, timeout, and RPC transport settings.
   * @returns An independent asynchronous iterator of decoded escrow events.
   * @throws {RangeError} If `escrowId` is not a positive `u64` bigint or a
   *   supplied polling option is invalid.
   *
   * @example
   * ```ts
   * const events = client.watchEscrow(42n);
   * for await (const event of events) {
   *   console.log(event.type, event.metadata.txHash);
   *   if (event.type === "disbursed") break;
   * }
   * ```
   */
  public watchEscrow(
    escrowId: bigint,
    options: WatchEscrowOptions = {}
  ): AsyncIterableIterator<EscrowEvent> {
    return createEscrowEventIterator(escrowId, this.config, options);
  }

  /**
   * Creates an unsigned transaction builder using this client's configured
   * network passphrase. The caller remains responsible for adding operations,
   * applying a timeout, signing, and submitting through their chosen flow.
   *
   * @param sourceAccount - Transaction source account and sequence number.
   * @param fee - Base fee in stroops; defaults to `100`.
   * @returns A Stellar SDK builder bound to this client's network.
   * @example
   * ```ts
   * const transaction = client
   *   .createTransactionBuilder(sourceAccount)
   *   .addOperation(client.buildOperation("get_counter", []))
   *   .setTimeout(30)
   *   .build();
   * ```
   */
  public createTransactionBuilder(
    sourceAccount: Account,
    fee: string = "100"
  ): TransactionBuilder {
    return new TransactionBuilder(sourceAccount, {
      fee,
      networkPassphrase: this.config.networkPassphrase,
    });
  }

  /**
   * Builds arguments for the contract's `init` method.
   *
   * @param admin - Stellar account that will administer the contract.
   * @param treasury - Stellar account that receives protocol fees.
   * @param feeBps - Protocol fee in basis points, from `0` to `1000`.
   * @returns ScVal arguments in contract call order.
   * @throws {Error} If an address is invalid or `feeBps` is out of range or
   *   not an integer.
   */
  public buildInitTx(
    admin: string,
    treasury: string,
    feeBps: number
  ): xdr.ScVal[] {
    if (!isValidAddress(admin) || !isValidAddress(treasury)) {
      throw new Error("Invalid admin or treasury address");
    }
    if (feeBps < 0 || feeBps > 1000 || !Number.isInteger(feeBps)) {
      throw new Error("feeBps must be an integer between 0 and 1000 (inclusive)");
    }
    return [
      new Address(admin).toScVal(),
      new Address(treasury).toScVal(),
      nativeToScVal(feeBps, { type: "u32" }),
    ];
  }

  /**
   * Builds arguments for the contract's `create_escrow` method.
   *
   * @param params - Payer, beneficiary, token, amount, profile hash, and lock
   *   duration for the new escrow.
   * @returns ScVal arguments in contract call order.
   * @throws {Error} If an address is invalid, the amount or lock duration is
   *   not positive, or the profile hash is malformed.
   */
  public buildCreateEscrowTx(params: EscrowCreateParams): xdr.ScVal[] {
    if (!isValidAddress(params.payer)) {
      throw new Error(`Invalid payer address: ${params.payer}`);
    }
    if (!isValidAddress(params.beneficiary)) {
      throw new Error(`Invalid beneficiary address: ${params.beneficiary}`);
    }
    if (!isValidAddress(params.token)) {
      throw new Error(`Invalid token address: ${params.token}`);
    }
    if (params.amount <= 0n) {
      throw new Error("Amount must be greater than zero");
    }
    validateProfileHashHex(params.profileHashHex);
    if (params.lockDurationSeconds <= 0n) {
      throw new Error("Lock duration must be greater than zero");
    }

    const hashBytes = Buffer.from(params.profileHashHex, "hex");

    return [
      new Address(params.payer).toScVal(),
      new Address(params.beneficiary).toScVal(),
      new Address(params.token).toScVal(),
      nativeToScVal(params.amount, { type: "i128" }),
      xdr.ScVal.scvBytes(hashBytes),
      nativeToScVal(params.lockDurationSeconds, { type: "u64" }),
    ];
  }

  /**
   * Builds arguments for the contract's `create_escrow_with_params` method.
   *
   * @param params - Structured escrow initialization parameters including
   *   optional referral attribution, committed rate, HTLC hashlock, and
   *   secondary beneficiary.
   * @returns Single-element ScVal argument array containing the encoded
   *   `EscrowInitParams` struct.
   * @throws {Error} If any required or optional parameter fails validation.
   */
  public buildCreateEscrowWithParamsTx(
    params: EscrowInitParamsInput
  ): xdr.ScVal[] {
    return [escrowInitParamsToScVal(params)];
  }

  /**
   * Creates a Soroban contract invocation operation for `create_escrow_with_params`.
   *
   * @param params - Structured escrow initialization parameters including
   *   optional referral attribution, committed rate, HTLC hashlock, and
   *   secondary beneficiary.
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If any required or optional parameter fails validation.
   */
  public createEscrowWithParams(
    params: EscrowInitParamsInput
  ): xdr.Operation {
    return this.buildOperation(
      "create_escrow_with_params",
      this.buildCreateEscrowWithParamsTx(params)
    );
  }

  /**
   * Builds arguments for the contract's `release_to_anchor` method.
   *
   * @param params - Escrow identifier, authorized caller, and anchor
   *   disbursement address.
   * @returns ScVal arguments in contract call order.
   * @throws {Error} If the caller or disbursement address is invalid.
   */
  public buildReleaseToAnchorTx(
    params: ReleaseToAnchorParams
  ): xdr.ScVal[] {
    if (!isValidAddress(params.caller)) {
      throw new Error(`Invalid caller address: ${params.caller}`);
    }
    if (!isValidAddress(params.anchorDisbursementAddress)) {
      throw new Error(
        `Invalid anchor disbursement address: ${params.anchorDisbursementAddress}`
      );
    }
    return [
      nativeToScVal(params.escrowId, { type: "u64" }),
      new Address(params.caller).toScVal(),
      new Address(params.anchorDisbursementAddress).toScVal(),
    ];
  }

  /**
   * Builds arguments for the contract's `refund` method.
   *
   * @param escrowId - Identifier of the escrow to refund.
   * @returns ScVal arguments containing the escrow ID.
   * @throws {Error} If `escrowId` is negative.
   */
  public buildRefundTx(escrowId: bigint): xdr.ScVal[] {
    if (escrowId < 0n) {
      throw new Error("escrowId cannot be negative");
    }
    return [nativeToScVal(escrowId, { type: "u64" })];
  }

  /**
   * Builds arguments for the contract's `resolve_dispute` method.
   *
   * @param params - Escrow identifier, authorized caller, and payer and
   *   beneficiary shares in basis points.
   * @returns ScVal arguments in contract call order.
   * @throws {Error} If the escrow ID is negative, the caller is invalid, or the
   *   split is negative or does not sum to exactly 10,000 basis points.
   */
  public buildResolveDisputeTx(params: ResolveDisputeParams): xdr.ScVal[] {
    if (params.escrowId < 0n) {
      throw new Error("escrowId cannot be negative");
    }
    if (!isValidAddress(params.caller)) {
      throw new Error(`Invalid caller address: ${params.caller}`);
    }
    if (
      params.payerBps < 0 ||
      params.beneficiaryBps < 0 ||
      params.payerBps + params.beneficiaryBps !== 10000
    ) {
      throw new Error(
        "Dispute split basis points must sum to exactly 10,000 (100%)"
      );
    }
    return [
      nativeToScVal(params.escrowId, { type: "u64" }),
      new Address(params.caller).toScVal(),
      nativeToScVal(params.payerBps, { type: "u32" }),
      nativeToScVal(params.beneficiaryBps, { type: "u32" }),
    ];
  }

  /**
   * Builds arguments for the contract's `propose_settlement_by` method.
   *
   * Validates `payerBps` (`0..=10_000`), `escrowId` (`u64`), and `caller`
   * client-side before building the transaction.
   *
   * @param params - Escrow identifier, proposing party (`payer` or
   *   `beneficiary`), and proposed payer share in basis points (`0..=10_000`).
   * @returns ScVal arguments in contract call order (`[escrow_id, caller, payer_bps]`).
   * @throws {Error} If `escrowId` is not a valid `u64`, `caller` is invalid,
   *   or `payerBps` is not an integer between `0` and `10_000` inclusive.
   */
  public buildProposeSettlementByTx(
    params: ProposeSettlementByParams
  ): xdr.ScVal[] {
    assertValidU64(params.escrowId, "escrowId");
    assertFormattedAddress(params.caller, "caller");
    if (
      typeof params.payerBps !== "number" ||
      !Number.isInteger(params.payerBps) ||
      params.payerBps < 0 ||
      params.payerBps > MAX_SETTLEMENT_BPS
    ) {
      throw new Error(
        `payerBps must be an integer between 0 and ${MAX_SETTLEMENT_BPS} (inclusive)`
      );
    }
    return [
      nativeToScVal(params.escrowId, { type: "u64" }),
      new Address(params.caller).toScVal(),
      nativeToScVal(params.payerBps, { type: "u32" }),
    ];
  }

  /**
   * Creates a Soroban contract invocation operation for `propose_settlement_by`.
   *
   * @param params - Escrow identifier, proposing party, and proposed payer
   *   share in basis points (`0..=10_000`).
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If any parameter fails client-side validation.
   */
  public proposeSettlementBy(params: ProposeSettlementByParams): xdr.Operation {
    return this.buildOperation(
      "propose_settlement_by",
      this.buildProposeSettlementByTx(params)
    );
  }

  /**
   * Builds arguments for the contract's `accept_settlement_by` method.
   *
   * @param params - Escrow identifier and accepting counterparty address.
   * @returns ScVal arguments in contract call order (`[escrow_id, caller]`).
   * @throws {Error} If `escrowId` is not a valid `u64` or `caller` is invalid.
   */
  public buildAcceptSettlementByTx(
    params: AcceptSettlementByParams
  ): xdr.ScVal[] {
    assertValidU64(params.escrowId, "escrowId");
    assertFormattedAddress(params.caller, "caller");
    return [
      nativeToScVal(params.escrowId, { type: "u64" }),
      new Address(params.caller).toScVal(),
    ];
  }

  /**
   * Creates a Soroban contract invocation operation for `accept_settlement_by`.
   *
   * @param params - Escrow identifier and accepting counterparty address.
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If any parameter fails client-side validation.
   */
  public acceptSettlementBy(params: AcceptSettlementByParams): xdr.Operation {
    return this.buildOperation(
      "accept_settlement_by",
      this.buildAcceptSettlementByTx(params)
    );
  }

  /**
   * Builds arguments for the contract's `create_stream` method.
   *
   * Validates addresses, positive `ratePerSecond` (`i128`) and
   * `durationSeconds` (`u64`), and checks `ratePerSecond * durationSeconds`
   * against `i128` overflow client-side before building the transaction.
   *
   * @param params - Stream payer, beneficiary, token, per-second rate, and
   *   duration in seconds.
   * @returns ScVal arguments in contract call order
   *   (`[payer, beneficiary, token, rate_per_second, duration]`).
   * @throws {Error} If any address is invalid, rate/duration is non-positive,
   *   or the total funded stream amount overflows `i128`.
   */
  public buildCreateStreamTx(params: CreateStreamParams): xdr.ScVal[] {
    assertFormattedAddress(params.payer, "payer");
    assertFormattedAddress(params.beneficiary, "beneficiary");
    assertFormattedAddress(params.token, "token");
    calculateStreamTotalAmount(params.ratePerSecond, params.durationSeconds);

    return [
      new Address(params.payer).toScVal(),
      new Address(params.beneficiary).toScVal(),
      new Address(params.token).toScVal(),
      nativeToScVal(params.ratePerSecond, { type: "i128" }),
      nativeToScVal(params.durationSeconds, { type: "u64" }),
    ];
  }

  /**
   * Creates a Soroban contract invocation operation for `create_stream`.
   *
   * @param params - Stream payer, beneficiary, token, per-second rate, and
   *   duration in seconds.
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If any parameter fails client-side validation.
   */
  public createStream(params: CreateStreamParams): xdr.Operation {
    return this.buildOperation(
      "create_stream",
      this.buildCreateStreamTx(params)
    );
  }

  /**
   * Builds arguments for the contract's `stream_withdraw` method.
   *
   * @param streamId - Identifier of the payment stream to withdraw from (`u64`).
   * @returns ScVal arguments containing the stream ID (`[stream_id]`).
   * @throws {Error} If `streamId` is not a valid `u64` bigint.
   */
  public buildStreamWithdrawTx(streamId: bigint): xdr.ScVal[] {
    assertValidU64(streamId, "streamId");
    return [nativeToScVal(streamId, { type: "u64" })];
  }

  /**
   * Creates a Soroban contract invocation operation for `stream_withdraw`.
   *
   * @param streamId - Identifier of the payment stream to withdraw from (`u64`).
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If `streamId` is not a valid `u64` bigint.
   */
  public streamWithdraw(streamId: bigint): xdr.Operation {
    return this.buildOperation(
      "stream_withdraw",
      this.buildStreamWithdrawTx(streamId)
    );
  }

  /**
   * Builds arguments for the contract's `terminate_stream` method.
   *
   * @param params - Stream identifier and payer address.
   * @returns ScVal arguments in contract call order (`[stream_id, payer]`).
   * @throws {Error} If `streamId` is not a valid `u64` or `payer` is invalid.
   */
  public buildTerminateStreamTx(params: TerminateStreamParams): xdr.ScVal[] {
    assertValidU64(params.streamId, "streamId");
    assertFormattedAddress(params.payer, "payer");
    return [
      nativeToScVal(params.streamId, { type: "u64" }),
      new Address(params.payer).toScVal(),
    ];
  }

  /**
   * Creates a Soroban contract invocation operation for `terminate_stream`.
   *
   * @param params - Stream identifier and payer address.
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If `streamId` is not a valid `u64` or `payer` is invalid.
   */
  public terminateStream(params: TerminateStreamParams): xdr.Operation {
    return this.buildOperation(
      "terminate_stream",
      this.buildTerminateStreamTx(params)
    );
  }

  /**
   * Builds arguments for the contract's `get_stream` query.
   *
   * @param streamId - Identifier of the payment stream to read (`u64`).
   * @returns ScVal arguments containing the stream ID (`[stream_id]`).
   * @throws {Error} If `streamId` is not a valid `u64` bigint.
   */
  public buildGetStreamTx(streamId: bigint): xdr.ScVal[] {
    assertValidU64(streamId, "streamId");
    return [nativeToScVal(streamId, { type: "u64" })];
  }

  /**
   * Creates a Soroban contract invocation operation for `get_stream`.
   *
   * @param streamId - Identifier of the payment stream to read (`u64`).
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If `streamId` is not a valid `u64` bigint.
   */
  public getStream(streamId: bigint): xdr.Operation {
    return this.buildOperation("get_stream", this.buildGetStreamTx(streamId));
  }

  /**
   * Parses a raw `EscrowStream` ScVal into a validated {@link EscrowStream}.
   *
   * @param rawVal - Struct ScVal returned by a stream query or ledger entry.
   * @returns Decoded {@link EscrowStream} record.
   * @throws {Error} If `rawVal` is not a valid `EscrowStream` struct.
   */
  public parseEscrowStream(rawVal: xdr.ScVal): EscrowStream {
    return decodeEscrowStream(rawVal);
  }

  /**
   * Builds arguments for the contract's `set_hashlock` method.
   *
   * Validates `escrowId` (`u64`), `caller` (`Address`), and `hashlock`
   * (exact 32-byte digest or 64-character hex) client-side before building.
   *
   * @param params - Escrow identifier, authorized caller, and 32-byte SHA-256
   *   hashlock digest.
   * @returns ScVal arguments in contract call order (`[escrow_id, caller, hashlock]`).
   * @throws {Error} If `escrowId`, `caller`, or `hashlock` is invalid.
   */
  public buildSetHashlockTx(params: SetHashlockParams): xdr.ScVal[] {
    assertValidU64(params.escrowId, "escrowId");
    assertFormattedAddress(params.caller, "caller");
    const hashlockBytes = parseHashlockBytes(params.hashlock);
    return [
      nativeToScVal(params.escrowId, { type: "u64" }),
      new Address(params.caller).toScVal(),
      xdr.ScVal.scvBytes(hashlockBytes),
    ];
  }

  /**
   * Creates a Soroban contract invocation operation for `set_hashlock`.
   *
   * @param params - Escrow identifier, authorized caller, and 32-byte SHA-256
   *   hashlock digest.
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If any parameter fails client-side validation.
   */
  public setHashlock(params: SetHashlockParams): xdr.Operation {
    return this.buildOperation("set_hashlock", this.buildSetHashlockTx(params));
  }

  /**
   * Builds arguments for the contract's `release_with_preimage` method.
   *
   * Validates `escrowId` (`u64`) and non-empty `preimage`, and when
   * `expectedHashlock` is provided, verifies client-side that
   * `SHA-256(preimage) === expectedHashlock` before building.
   *
   * @param params - Escrow identifier, secret preimage, and optional expected
   *   hashlock for client-side digest verification.
   * @returns ScVal arguments in contract call order (`[escrow_id, preimage]`).
   * @throws {Error} If `escrowId` is invalid, `preimage` is empty/invalid, or
   *   `expectedHashlock` is malformed or does not match `SHA-256(preimage)`.
   */
  public buildReleaseWithPreimageTx(
    params: ReleaseWithPreimageParams
  ): xdr.ScVal[] {
    assertValidU64(params.escrowId, "escrowId");

    let preimageBytes: Buffer;
    if (typeof params.preimage === "string") {
      if (params.preimage.length === 0) {
        throw new Error("HTLC preimage cannot be empty");
      }
      preimageBytes = Buffer.from(params.preimage, "utf8");
    } else if (params.preimage instanceof Uint8Array) {
      if (params.preimage.length === 0) {
        throw new Error("HTLC preimage cannot be empty");
      }
      preimageBytes = Buffer.from(
        params.preimage.buffer,
        params.preimage.byteOffset,
        params.preimage.byteLength
      );
    } else {
      throw new Error("HTLC preimage must be a Uint8Array or string");
    }

    if (params.expectedHashlock !== undefined) {
      if (
        !verifyPreimageMatchesHashlock(params.preimage, params.expectedHashlock)
      ) {
        throw new Error(
          "Preimage SHA-256 digest does not match expectedHashlock"
        );
      }
    }

    return [
      nativeToScVal(params.escrowId, { type: "u64" }),
      xdr.ScVal.scvBytes(preimageBytes),
    ];
  }

  /**
   * Creates a Soroban contract invocation operation for `release_with_preimage`.
   *
   * @param params - Escrow identifier, secret preimage, and optional expected
   *   hashlock for client-side verification.
   * @returns An operation ready to be added to a `TransactionBuilder`.
   * @throws {Error} If any parameter fails client-side validation or preimage
   *   verification.
   */
  public releaseWithPreimage(params: ReleaseWithPreimageParams): xdr.Operation {
    return this.buildOperation(
      "release_with_preimage",
      this.buildReleaseWithPreimageTx(params)
    );
  }

  /**
   * Builds arguments for the contract's `set_token_whitelist` method.
   *
   * @param params - Caller, token address, and new whitelist status.
   * @returns ScVal arguments in contract call order.
   * @throws {Error} If the caller or token address is invalid.
   */
  public buildSetTokenWhitelistTx(
    params: SetTokenWhitelistParams
  ): xdr.ScVal[] {
    if (!isValidAddress(params.caller)) {
      throw new Error(`Invalid caller address: ${params.caller}`);
    }
    if (!isValidAddress(params.token)) {
      throw new Error(`Invalid token address: ${params.token}`);
    }
    return [
      new Address(params.caller).toScVal(),
      new Address(params.token).toScVal(),
      nativeToScVal(params.whitelisted, { type: "bool" }),
    ];
  }

  /**
   * Builds arguments for the contract's `get_escrow` query.
   *
   * @param escrowId - Identifier of the escrow to read.
   * @returns ScVal arguments containing the escrow ID.
   * @throws {Error} If `escrowId` is negative.
   */
  public buildGetEscrowTx(escrowId: bigint): xdr.ScVal[] {
    if (escrowId < 0n) {
      throw new Error("escrowId cannot be negative");
    }
    return [nativeToScVal(escrowId, { type: "u64" })];
  }

  /**
   * Builds arguments for the contract's `is_token_whitelisted` query.
   *
   * @param token - Token contract address to check.
   * @returns ScVal arguments containing the token address.
   * @throws {Error} If `token` is not a valid Stellar address.
   */
  public buildIsTokenWhitelistedTx(token: string): xdr.ScVal[] {
    if (!isValidAddress(token)) {
      throw new Error(`Invalid token address: ${token}`);
    }
    return [new Address(token).toScVal()];
  }

  /**
   * Creates a Soroban contract invocation operation for a supported method.
   *
   * @param method - Contract method name to invoke.
   * @param args - ScVal arguments produced by one of the `build*Tx` helpers.
   * @returns An operation ready to be added to a `TransactionBuilder`.
   */
  public buildOperation(
    method:
      | "init"
      | "create_escrow"
      | "create_escrow_with_params"
      | "release_to_anchor"
      | "refund"
      | "resolve_dispute"
      | "propose_settlement_by"
      | "accept_settlement_by"
      | "create_stream"
      | "stream_withdraw"
      | "terminate_stream"
      | "get_stream"
      | "set_hashlock"
      | "release_with_preimage"
      | "set_token_whitelist"
      | "is_token_whitelisted"
      | "get_escrow"
      | "release_split"
      | "anchor_stake"
      | "anchor_unstake"
      | "slash_anchor_stake"
      | "verify_kyc_attestation"
      | "declare_swap_route"
      | "get_escrows_paginated"
      | "get_anchor_stake"
      | "get_kyc_attestation"
      | "get_swap_route"
      | "get_counter"
      | "get_admin"
      | "get_treasury"
      | "get_fee_bps",
    args: xdr.ScVal[]
  ): xdr.Operation {
    return this.contract.call(method, ...args);
  }

  /**
   * Builds arguments for the contract's `release_split` method.
   */
  public buildReleaseSplitTx(params: {
    escrowId: bigint;
    caller: string;
    commitments: DisbursementCommitment[];
  }): xdr.ScVal[] {
    if (params.escrowId < 0n) {
      throw new Error("escrowId cannot be negative");
    }
    if (!isValidAddress(params.caller)) {
      throw new Error(`Invalid caller address: ${params.caller}`);
    }
    const commitmentsScVal = disbursementCommitmentsToScVal(params.commitments);
    return [
      nativeToScVal(params.escrowId, { type: "u64" }),
      new Address(params.caller).toScVal(),
      commitmentsScVal,
    ];
  }

  /**
   * Builds arguments for the contract's `get_escrows_paginated` query.
   */
  public buildGetEscrowsPaginatedTx(startId: bigint, limit: number): xdr.ScVal[] {
    if (startId < 0n) {
      throw new Error("startId cannot be negative");
    }
    if (!Number.isInteger(limit) || limit < 0) {
      throw new Error("limit must be a non-negative integer");
    }
    return [
      nativeToScVal(startId, { type: "u64" }),
      nativeToScVal(limit, { type: "u32" }),
    ];
  }

  /**
   * Reads a page of escrow records from the contract via RPC simulation.
   */
  public async getEscrowsPaginated(
    startId: bigint,
    limit: number,
    options: { server?: Pick<rpc.Server, "simulateTransaction"> } = {}
  ): Promise<EscrowEntry[]> {
    const server =
      options.server ??
      new rpc.Server(this.config.rpcUrl, {
        allowHttp: this.config.rpcUrl.startsWith("http://"),
      });
    const args = this.buildGetEscrowsPaginatedTx(startId, limit);
    const op = this.buildOperation("get_escrows_paginated", args);
    const source = new Account(
      (await import("@stellar/stellar-sdk")).Keypair.random().publicKey(),
      "0"
    );
    const tx = new TransactionBuilder(source, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(op)
      .setTimeout(30)
      .build();
    const resp = await server.simulateTransaction(tx);
    if (!resp || typeof resp !== "object" || "error" in resp) {
      throw new Error(
        typeof (resp as any)?.error === "string"
          ? (resp as any).error
          : "Simulation failed"
      );
    }
    const retval = (resp as any).result?.retval;
    if (!retval) throw new Error("Missing simulation result");
    return scValToEscrowsPaginated(retval as xdr.ScVal);
  }

  /**
   * Async generator yielding all escrow entries in pages.
   */
  public async *iterateAllEscrows(
    pageSize: number = 50,
    options: { server?: Pick<rpc.Server, "simulateTransaction"> } = {}
  ): AsyncIterableIterator<EscrowEntry> {
    let cursor = 1n;
    while (true) {
      const page = await this.getEscrowsPaginated(cursor, pageSize, options);
      if (page.length === 0) break;
      for (const entry of page) yield entry;
      const last = page[page.length - 1];
      cursor = last.escrowId + 1n;
      if (page.length < pageSize) break;
    }
  }

  /**
   * Builds arguments for the contract's `anchor_stake` method.
   */
  public buildAnchorStakeTx(params: {
    anchor: string;
    token: string;
    amount: bigint;
  }): xdr.ScVal[] {
    if (!isValidAddress(params.anchor)) throw new Error(`Invalid anchor address: ${params.anchor}`);
    if (!isValidAddress(params.token)) throw new Error(`Invalid token address: ${params.token}`);
    if (params.amount <= 0n) throw new Error("amount must be greater than zero");
    return [
      new Address(params.anchor).toScVal(),
      new Address(params.token).toScVal(),
      nativeToScVal(params.amount, { type: "i128" }),
    ];
  }

  public buildAnchorUnstakeTx(params: { anchor: string; token: string }): xdr.ScVal[] {
    if (!isValidAddress(params.anchor)) throw new Error(`Invalid anchor address: ${params.anchor}`);
    if (!isValidAddress(params.token)) throw new Error(`Invalid token address: ${params.token}`);
    return [new Address(params.anchor).toScVal(), new Address(params.token).toScVal()];
  }

  public buildSlashAnchorStakeTx(params: {
    caller: string;
    anchor: string;
    slashAmount: bigint;
    token: string;
    slashRecipient: string;
  }): xdr.ScVal[] {
    if (!isValidAddress(params.caller)) throw new Error(`Invalid caller address: ${params.caller}`);
    if (!isValidAddress(params.anchor)) throw new Error(`Invalid anchor address: ${params.anchor}`);
    if (!isValidAddress(params.token)) throw new Error(`Invalid token address: ${params.token}`);
    if (!isValidAddress(params.slashRecipient)) throw new Error(`Invalid slash recipient: ${params.slashRecipient}`);
    if (params.slashAmount <= 0n) throw new Error("slashAmount must be greater than zero");
    return [
      new Address(params.caller).toScVal(),
      new Address(params.anchor).toScVal(),
      nativeToScVal(params.slashAmount, { type: "i128" }),
      new Address(params.token).toScVal(),
      new Address(params.slashRecipient).toScVal(),
    ];
  }

  public buildGetAnchorStakeTx(anchor: string): xdr.ScVal[] {
    if (!isValidAddress(anchor)) throw new Error(`Invalid anchor address: ${anchor}`);
    return [new Address(anchor).toScVal()];
  }

  public async getAnchorStake(
    anchor: string,
    options: { server?: Pick<rpc.Server, "simulateTransaction"> } = {}
  ): Promise<AnchorStake> {
    const server =
      options.server ??
      new rpc.Server(this.config.rpcUrl, {
        allowHttp: this.config.rpcUrl.startsWith("http://"),
      });
    const args = this.buildGetAnchorStakeTx(anchor);
    const op = this.buildOperation("get_anchor_stake", args);
    const { Keypair } = await import("@stellar/stellar-sdk");
    const source = Keypair.random().publicKey();
    const acct = new Account(source, "0");
    const tx = new TransactionBuilder(acct, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(op)
      .setTimeout(30)
      .build();
    const resp = await server.simulateTransaction(tx);
    if (!resp || typeof resp !== "object" || "error" in resp) {
      throw new Error(typeof (resp as any)?.error === "string" ? (resp as any).error : "Simulation failed");
    }
    const retval = (resp as any).result?.retval;
    if (!retval) throw new Error("Missing simulation result");
    return scValToAnchorStake(retval as xdr.ScVal);
  }

  public buildVerifyKycAttestationTx(params: {
    user: string;
    profileHashHex: string;
    attestedAt: bigint;
    signatureHex: string;
    oraclePublicKeyHex: string;
  }): xdr.ScVal[] {
    if (!isValidAddress(params.user)) throw new Error(`Invalid user address: ${params.user}`);
    if (!/^[0-9a-fA-F]{64}$/.test(params.profileHashHex)) {
      throw new Error("profileHash must be exactly 32 bytes (64 hex characters)");
    }
    if (!/^[0-9a-fA-F]{128}$/.test(params.signatureHex)) {
      throw new Error("signature must be exactly 64 bytes (128 hex characters)");
    }
    if (!/^[0-9a-fA-F]{64}$/.test(params.oraclePublicKeyHex)) {
      throw new Error("oraclePublicKey must be exactly 32 bytes (64 hex characters)");
    }
    return [
      new Address(params.user).toScVal(),
      xdr.ScVal.scvBytes(Buffer.from(params.profileHashHex, "hex")),
      nativeToScVal(params.attestedAt, { type: "u64" }),
      xdr.ScVal.scvBytes(Buffer.from(params.signatureHex, "hex")),
      xdr.ScVal.scvBytes(Buffer.from(params.oraclePublicKeyHex, "hex")),
    ];
  }

  public buildGetKycAttestationTx(user: string): xdr.ScVal[] {
    if (!isValidAddress(user)) throw new Error(`Invalid user address: ${user}`);
    return [new Address(user).toScVal()];
  }

  public async getKycAttestation(
    user: string,
    options: { server?: Pick<rpc.Server, "simulateTransaction"> } = {}
  ): Promise<{ profileHashHex: string; oraclePublicKeyHex: string; attestedAt: bigint }> {
    const server =
      options.server ??
      new rpc.Server(this.config.rpcUrl, { allowHttp: this.config.rpcUrl.startsWith("http://") });
    const args = this.buildGetKycAttestationTx(user);
    const op = this.buildOperation("get_kyc_attestation", args);
    const { Keypair } = await import("@stellar/stellar-sdk");
    const source = Keypair.random().publicKey();
    const acct = new Account(source, "0");
    const tx = new TransactionBuilder(acct, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(op)
      .setTimeout(30)
      .build();
    const resp = await server.simulateTransaction(tx);
    if (!resp || typeof resp !== "object" || "error" in resp) {
      throw new Error(typeof (resp as any)?.error === "string" ? (resp as any).error : "Simulation failed");
    }
    const retval = (resp as any).result?.retval;
    if (!retval) throw new Error("Missing simulation result");
    const decoded = scValToKycAttestation(retval as xdr.ScVal);
    return {
      profileHashHex: decoded.profileHashHex,
      oraclePublicKeyHex: decoded.oraclePublicKeyHex,
      attestedAt: decoded.attestedAt,
    };
  }

  public buildDeclareSwapRouteTx(params: {
    caller: string;
    escrowId: bigint;
    route: SwapRoute;
  }): xdr.ScVal[] {
    if (!isValidAddress(params.caller)) throw new Error(`Invalid caller address: ${params.caller}`);
    if (params.escrowId < 0n) throw new Error("escrowId cannot be negative");
    if (params.route.tokenPath.length < 2) throw new Error("tokenPath must have at least 2 entries");
    if (params.route.minReturnAmount <= 0n) throw new Error("minReturnAmount must be greater than zero");
    return [
      new Address(params.caller).toScVal(),
      nativeToScVal(params.escrowId, { type: "u64" }),
      swapRouteToScVal(params.route),
    ];
  }

  public buildGetSwapRouteTx(escrowId: bigint): xdr.ScVal[] {
    if (escrowId < 0n) throw new Error("escrowId cannot be negative");
    return [nativeToScVal(escrowId, { type: "u64" })];
  }

  public async getSwapRoute(
    escrowId: bigint,
    options: { server?: Pick<rpc.Server, "simulateTransaction"> } = {}
  ): Promise<SwapRoute> {
    const server =
      options.server ??
      new rpc.Server(this.config.rpcUrl, { allowHttp: this.config.rpcUrl.startsWith("http://") });
    const args = this.buildGetSwapRouteTx(escrowId);
    const op = this.buildOperation("get_swap_route", args);
    const { Keypair } = await import("@stellar/stellar-sdk");
    const source = Keypair.random().publicKey();
    const acct = new Account(source, "0");
    const tx = new TransactionBuilder(acct, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(op)
      .setTimeout(30)
      .build();
    const resp = await server.simulateTransaction(tx);
    if (!resp || typeof resp !== "object" || "error" in resp) {
      throw new Error(typeof (resp as any)?.error === "string" ? (resp as any).error : "Simulation failed");
    }
    const retval = (resp as any).result?.retval;
    if (!retval) throw new Error("Missing simulation result");
    return scValToSwapRoute(retval as xdr.ScVal);
  }

  /**
   * Helper: remaining cooldown seconds for an anchor stake.
   */
  public getAnchorStakeCooldownRemaining(stake: AnchorStake, now: bigint): bigint {
    const cooldownEnd = stake.stakedAt + 14n * 24n * 3600n;
    if (now >= cooldownEnd) return 0n;
    return cooldownEnd - now;
  }

  /**
   * Parses a raw `get_escrow` response into an {@link EscrowRecordView}.
   *
   * @param rawVal - ScVal returned by the contract.
   * @returns Decoded escrow record with addresses, amount, hash, status, and
   *   unlock timestamp.
   * @throws {Error} If `rawVal` does not decode to an escrow record object.
   */
  public parseEscrowRecord(rawVal: xdr.ScVal): EscrowRecordView {
    const native = scValToNative(rawVal);
    if (!native || typeof native !== "object") {
      throw new Error("Invalid escrow record ScVal");
    }

    let status = EscrowContractState.Funded;
    const rawStatus = native.status?.name || native.status || "";
    if (rawStatus === "Disbursed") status = EscrowContractState.Disbursed;
    else if (rawStatus === "Refunded") status = EscrowContractState.Refunded;
    else if (rawStatus === "Disputed") status = EscrowContractState.Disputed;

    let profileHashHex = "";
    if (
      native.profile_hash instanceof Uint8Array ||
      Buffer.isBuffer(native.profile_hash)
    ) {
      profileHashHex = Buffer.from(native.profile_hash).toString("hex");
    } else if (typeof native.profile_hash === "string") {
      profileHashHex = native.profile_hash;
    }

    return {
      payer: String(native.payer || ""),
      beneficiary: String(native.beneficiary || ""),
      token: String(native.token || ""),
      amount: BigInt(native.amount ?? 0),
      profileHashHex,
      status,
      unlockTimestamp: BigInt(native.unlock_timestamp ?? 0),
    };
  }

  /**
   * Converts a contract return ScVal into its native JavaScript value.
   *
   * @param scVal - Return value produced by a contract simulation or
   *   transaction result.
   * @returns The native value decoded by the Stellar SDK. Integers are returned
   *   as `bigint`; structured contract values are returned as objects or
   *   arrays.
   */
  public decodeContractResult(scVal: xdr.ScVal): any {
    return scValToNative(scVal);
  }
}

export * from "./crypto";
export { EscrowEventStreamError } from "./events";
export type {
  EscrowEvent,
  EscrowEventBase,
  EscrowEventMetadata,
  EscrowEventRpcServer,
  EscrowEventStreamErrorKind,
  WatchEscrowOptions,
} from "./events";
export {
  createClientConfig,
  createNetworkConfig,
  MAINNET,
  STANDALONE,
  TESTNET,
  validateNetworkConfig,
} from "./config";
export type {
  NetworkConfig,
  NetworkConfigOverrides,
  NetworkName,
  NetworkPassphrase,
} from "./config";
export * from "./units";
export * from "./sep38";
export * from "./ttl";
export * from "./encoding";
export * from "./simulation";
export * from "./kyc";
export * from "./polling";
export * from "./sequence";
export * from "./time";
export * from "./errors";
export * from "./batch";
export * from "./wallets";
export * from "./budget";
export * from "./split";
