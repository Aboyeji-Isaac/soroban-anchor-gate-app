/**
 * Basis-point split calculation for arbiter dispute resolution.
 *
 * The on-chain `resolve_dispute` entry point divides an escrowed amount
 * between the payer and the beneficiary according to two basis-point shares
 * that must sum to 10,000 (100%). This module mirrors that arithmetic
 * exactly on the client so applications can preview the outcome of a
 * resolution before submitting it, with no rounding leakage: the two
 * returned amounts always sum back to the total.
 *
 * Rounding policy (identical to the contract): the payer share is computed
 * with integer division, truncating toward zero, and the beneficiary
 * receives the remainder. Any indivisible stroop therefore goes to the
 * beneficiary, deterministically, for every total and split.
 *
 * @packageDocumentation
 */

/**
 * Denominator for basis-point shares: 10,000 basis points is 100%.
 */
export const DISPUTE_SPLIT_BPS_DENOMINATOR = 10_000;

/**
 * Result of {@link calculateDisputeSplit}: the exact stroop amounts each
 * party receives. `payerAmount + beneficiaryAmount` always equals the
 * `totalAmount` that was split.
 */
export interface DisputeSplit {
  /** Amount returned to the payer, in stroops. */
  payerAmount: bigint;
  /** Amount released to the beneficiary, in stroops. */
  beneficiaryAmount: bigint;
}

function assertValidBps(name: string, bps: number): void {
  if (!Number.isInteger(bps) || bps < 0 || bps > DISPUTE_SPLIT_BPS_DENOMINATOR) {
    throw new Error(
      `${name} must be an integer between 0 and ${DISPUTE_SPLIT_BPS_DENOMINATOR} (got ${bps})`
    );
  }
}

function assertValidSplitInputs(
  totalAmount: bigint,
  payerBps: number,
  beneficiaryBps: number
): void {
  if (typeof totalAmount !== "bigint") {
    throw new Error("totalAmount must be a bigint");
  }
  if (totalAmount < 0n) {
    throw new Error("totalAmount cannot be negative");
  }
  assertValidBps("payerBps", payerBps);
  assertValidBps("beneficiaryBps", beneficiaryBps);
  if (payerBps + beneficiaryBps !== DISPUTE_SPLIT_BPS_DENOMINATOR) {
    throw new Error(
      "Dispute split basis points must sum to exactly 10,000 (100%)"
    );
  }
}

/**
 * Splits `totalAmount` between payer and beneficiary by basis points.
 *
 * The payer amount is `totalAmount * payerBps / 10,000` with integer
 * truncation, and the beneficiary amount is the remainder
 * (`totalAmount - payerAmount`), so indivisible stroops are allocated to
 * the beneficiary and the parts always sum to the total — the same policy
 * the contract applies in `resolve_dispute`. All arithmetic is `bigint`,
 * so amounts up to the Soroban `i128` range stay exact.
 *
 * @param totalAmount - Non-negative escrowed amount in stroops.
 * @param payerBps - Payer share in basis points, `0..=10,000`.
 * @param beneficiaryBps - Beneficiary share in basis points, `0..=10,000`.
 * @returns The payer and beneficiary amounts in stroops.
 * @throws {Error} If `totalAmount` is not a non-negative `bigint`, if
 *   either share is not an integer in `0..=10,000`, or if the shares do
 *   not sum to exactly 10,000.
 *
 * @example
 * ```ts
 * calculateDisputeSplit(1_000_000n, 2500, 7500);
 * // { payerAmount: 250_000n, beneficiaryAmount: 750_000n }
 * calculateDisputeSplit(3n, 5000, 5000);
 * // { payerAmount: 1n, beneficiaryAmount: 2n } — remainder to beneficiary
 * ```
 */
export function calculateDisputeSplit(
  totalAmount: bigint,
  payerBps: number,
  beneficiaryBps: number
): DisputeSplit {
  assertValidSplitInputs(totalAmount, payerBps, beneficiaryBps);

  const payerAmount =
    (totalAmount * BigInt(payerBps)) / BigInt(DISPUTE_SPLIT_BPS_DENOMINATOR);
  const split: DisputeSplit = {
    payerAmount,
    beneficiaryAmount: totalAmount - payerAmount,
  };
  assertDisputeSplitInvariant(totalAmount, payerBps, beneficiaryBps, split);
  return split;
}

/**
 * Checks the invariants every dispute split must satisfy, without throwing.
 *
 * A split is valid when the inputs are themselves valid (see
 * {@link calculateDisputeSplit}), both amounts are non-negative `bigint`s,
 * the amounts sum exactly to `totalAmount` (no rounding leakage), and each
 * amount is within one stroop of its exact basis-point share — the payer
 * amount is the truncated share and the beneficiary amount is the
 * remainder, matching the contract's rounding policy.
 *
 * @param totalAmount - Non-negative escrowed amount in stroops.
 * @param payerBps - Payer share in basis points, `0..=10,000`.
 * @param beneficiaryBps - Beneficiary share in basis points, `0..=10,000`.
 * @param split - The candidate split to verify.
 * @returns `true` when every invariant holds, otherwise `false`.
 */
export function checkDisputeSplitInvariant(
  totalAmount: bigint,
  payerBps: number,
  beneficiaryBps: number,
  split: DisputeSplit
): boolean {
  try {
    assertValidSplitInputs(totalAmount, payerBps, beneficiaryBps);
  } catch {
    return false;
  }
  if (
    split === null ||
    typeof split !== "object" ||
    typeof split.payerAmount !== "bigint" ||
    typeof split.beneficiaryAmount !== "bigint" ||
    split.payerAmount < 0n ||
    split.beneficiaryAmount < 0n
  ) {
    return false;
  }
  if (split.payerAmount + split.beneficiaryAmount !== totalAmount) {
    return false;
  }
  const expectedPayerAmount =
    (totalAmount * BigInt(payerBps)) / BigInt(DISPUTE_SPLIT_BPS_DENOMINATOR);
  return split.payerAmount === expectedPayerAmount;
}

/**
 * Asserts the dispute-split invariants, throwing on the first violation.
 *
 * This is the throwing counterpart of {@link checkDisputeSplitInvariant},
 * for call sites that would rather fail fast than branch on a boolean —
 * for example before building a `resolve_dispute` transaction from amounts
 * computed elsewhere.
 *
 * @param totalAmount - Non-negative escrowed amount in stroops.
 * @param payerBps - Payer share in basis points, `0..=10,000`.
 * @param beneficiaryBps - Beneficiary share in basis points, `0..=10,000`.
 * @param split - The candidate split to verify.
 * @throws {Error} If the inputs are invalid or any invariant is violated.
 */
export function assertDisputeSplitInvariant(
  totalAmount: bigint,
  payerBps: number,
  beneficiaryBps: number,
  split: DisputeSplit
): void {
  assertValidSplitInputs(totalAmount, payerBps, beneficiaryBps);
  if (
    split === null ||
    typeof split !== "object" ||
    typeof split.payerAmount !== "bigint" ||
    typeof split.beneficiaryAmount !== "bigint"
  ) {
    throw new Error("Dispute split amounts must be bigints");
  }
  if (split.payerAmount < 0n || split.beneficiaryAmount < 0n) {
    throw new Error("Dispute split amounts cannot be negative");
  }
  if (split.payerAmount + split.beneficiaryAmount !== totalAmount) {
    throw new Error(
      "Dispute split amounts must sum exactly to the total amount (no rounding leakage)"
    );
  }
  const expectedPayerAmount =
    (totalAmount * BigInt(payerBps)) / BigInt(DISPUTE_SPLIT_BPS_DENOMINATOR);
  if (split.payerAmount !== expectedPayerAmount) {
    throw new Error(
      "Dispute split payer amount must be the truncated basis-point share, with the remainder allocated to the beneficiary"
    );
  }
}
