import assert from "node:assert";
import { test, describe } from "node:test";
import {
  DISPUTE_SPLIT_BPS_DENOMINATOR,
  assertDisputeSplitInvariant,
  calculateDisputeSplit,
  checkDisputeSplitInvariant,
} from "./split";

/**
 * Deterministic PRNG (mulberry32) so the 1000-amount rounding sweep below
 * exercises the same pseudo-random amounts on every run and in CI.
 */
function mulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

describe("calculateDisputeSplit", () => {
  test("splits even amounts exactly", () => {
    assert.deepStrictEqual(calculateDisputeSplit(1_000_000n, 2500, 7500), {
      payerAmount: 250_000n,
      beneficiaryAmount: 750_000n,
    });
    assert.deepStrictEqual(calculateDisputeSplit(10_000n, 1, 9999), {
      payerAmount: 1n,
      beneficiaryAmount: 9_999n,
    });
    assert.deepStrictEqual(calculateDisputeSplit(0n, 5000, 5000), {
      payerAmount: 0n,
      beneficiaryAmount: 0n,
    });
  });

  test("allocates indivisible stroops to the beneficiary, like the contract", () => {
    // Payer share truncates; beneficiary receives the remainder.
    assert.deepStrictEqual(calculateDisputeSplit(3n, 5000, 5000), {
      payerAmount: 1n,
      beneficiaryAmount: 2n,
    });
    assert.deepStrictEqual(calculateDisputeSplit(1n, 5000, 5000), {
      payerAmount: 0n,
      beneficiaryAmount: 1n,
    });
    assert.deepStrictEqual(calculateDisputeSplit(1n, 9999, 1), {
      payerAmount: 0n,
      beneficiaryAmount: 1n,
    });
    assert.deepStrictEqual(calculateDisputeSplit(10_001n, 3333, 6667), {
      payerAmount: 3_333n,
      beneficiaryAmount: 6_668n,
    });
  });

  test("handles 0% and 100% shares", () => {
    assert.deepStrictEqual(calculateDisputeSplit(123_456n, 0, 10_000), {
      payerAmount: 0n,
      beneficiaryAmount: 123_456n,
    });
    assert.deepStrictEqual(calculateDisputeSplit(123_456n, 10_000, 0), {
      payerAmount: 123_456n,
      beneficiaryAmount: 0n,
    });
    assert.deepStrictEqual(calculateDisputeSplit(1n, 10_000, 0), {
      payerAmount: 1n,
      beneficiaryAmount: 0n,
    });
  });

  test("stays exact at the i128 boundary", () => {
    const maxI128 = 170_141_183_460_469_231_731_687_303_715_884_105_727n;
    const split = calculateDisputeSplit(maxI128, 3333, 6667);
    assert.strictEqual(split.payerAmount + split.beneficiaryAmount, maxI128);
    assert.strictEqual(split.payerAmount, (maxI128 * 3333n) / 10_000n);
  });

  test("enforces basis points summing to exactly 10,000", () => {
    assert.strictEqual(DISPUTE_SPLIT_BPS_DENOMINATOR, 10_000);
    assert.throws(
      () => calculateDisputeSplit(100n, 5000, 4999),
      /sum to exactly 10,000/
    );
    assert.throws(
      () => calculateDisputeSplit(100n, 5000, 5001),
      /sum to exactly 10,000/
    );
    assert.throws(
      () => calculateDisputeSplit(100n, 0, 0),
      /sum to exactly 10,000/
    );
  });

  test("rejects invalid shares and amounts", () => {
    assert.throws(() => calculateDisputeSplit(100n, -1, 10_001), /payerBps/);
    assert.throws(
      () => calculateDisputeSplit(100n, 10_001, -1),
      /payerBps/
    );
    assert.throws(
      () => calculateDisputeSplit(100n, 3333.5, 6666.5),
      /payerBps/
    );
    assert.throws(
      () => calculateDisputeSplit(100n, Number.NaN, 10_000),
      /payerBps/
    );
    assert.throws(
      () => calculateDisputeSplit(100n, 5000, Number.POSITIVE_INFINITY),
      /beneficiaryBps/
    );
    assert.throws(() => calculateDisputeSplit(-1n, 5000, 5000), /negative/);
    assert.throws(
      () => calculateDisputeSplit(100 as never, 5000, 5000),
      /bigint/
    );
  });

  test("rounding holds for 1000 pseudo-random amounts and splits", () => {
    const random = mulberry32(0x5eed);
    for (let i = 0; i < 1000; i++) {
      // Mix small stroop counts (where rounding bites) with large amounts.
      const magnitude = i % 3;
      const totalAmount =
        magnitude === 0
          ? BigInt(Math.floor(random() * 100))
          : magnitude === 1
            ? BigInt(Math.floor(random() * 10_000_000))
            : BigInt(Math.floor(random() * 1_000_000_000)) * 1_000_000_007n +
              BigInt(Math.floor(random() * 10_000));
      const payerBps = Math.floor(random() * 10_001);
      const beneficiaryBps = 10_000 - payerBps;

      const split = calculateDisputeSplit(
        totalAmount,
        payerBps,
        beneficiaryBps
      );

      // No rounding leakage: parts always reconstruct the total.
      assert.strictEqual(
        split.payerAmount + split.beneficiaryAmount,
        totalAmount,
        `leakage at total=${totalAmount} payerBps=${payerBps}`
      );
      // Payer is the truncated share; beneficiary holds the remainder,
      // so each side is within one stroop of its exact share.
      assert.strictEqual(
        split.payerAmount,
        (totalAmount * BigInt(payerBps)) / 10_000n
      );
      const beneficiaryFloor =
        (totalAmount * BigInt(beneficiaryBps)) / 10_000n;
      assert.ok(
        split.beneficiaryAmount === beneficiaryFloor ||
          split.beneficiaryAmount === beneficiaryFloor + 1n,
        `beneficiary off by more than one stroop at total=${totalAmount}`
      );
      assert.ok(split.payerAmount >= 0n && split.beneficiaryAmount >= 0n);
      assert.ok(
        checkDisputeSplitInvariant(
          totalAmount,
          payerBps,
          beneficiaryBps,
          split
        )
      );
    }
  });
});

describe("dispute split invariant checker", () => {
  test("accepts splits produced by calculateDisputeSplit", () => {
    const split = calculateDisputeSplit(999_999n, 1234, 8766);
    assert.strictEqual(
      checkDisputeSplitInvariant(999_999n, 1234, 8766, split),
      true
    );
    assert.doesNotThrow(() =>
      assertDisputeSplitInvariant(999_999n, 1234, 8766, split)
    );
  });

  test("rejects leakage, negatives, and wrong rounding direction", () => {
    // One stroop leaked.
    assert.strictEqual(
      checkDisputeSplitInvariant(100n, 5000, 5000, {
        payerAmount: 50n,
        beneficiaryAmount: 49n,
      }),
      false
    );
    assert.throws(
      () =>
        assertDisputeSplitInvariant(100n, 5000, 5000, {
          payerAmount: 50n,
          beneficiaryAmount: 49n,
        }),
      /rounding leakage/
    );
    // Negative side even though the sum matches.
    assert.strictEqual(
      checkDisputeSplitInvariant(100n, 5000, 5000, {
        payerAmount: -1n,
        beneficiaryAmount: 101n,
      }),
      false
    );
    // Remainder given to the payer instead of the beneficiary.
    assert.strictEqual(
      checkDisputeSplitInvariant(3n, 5000, 5000, {
        payerAmount: 2n,
        beneficiaryAmount: 1n,
      }),
      false
    );
    assert.throws(
      () =>
        assertDisputeSplitInvariant(3n, 5000, 5000, {
          payerAmount: 2n,
          beneficiaryAmount: 1n,
        }),
      /remainder allocated to the beneficiary/
    );
  });

  test("rejects invalid inputs instead of throwing from the checker", () => {
    const split = { payerAmount: 50n, beneficiaryAmount: 50n };
    assert.strictEqual(
      checkDisputeSplitInvariant(-100n, 5000, 5000, split),
      false
    );
    assert.strictEqual(
      checkDisputeSplitInvariant(100n, 5000, 4999, split),
      false
    );
    assert.strictEqual(
      checkDisputeSplitInvariant(100n, 5000, 5000, {
        payerAmount: 50 as never,
        beneficiaryAmount: 50n,
      }),
      false
    );
    assert.throws(
      () => assertDisputeSplitInvariant(100n, 5000, 4999, split),
      /sum to exactly 10,000/
    );
  });
});
