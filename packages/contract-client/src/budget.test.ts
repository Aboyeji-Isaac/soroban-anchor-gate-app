import assert from "node:assert";
import { test, describe } from "node:test";
import { SorobanDataBuilder } from "@stellar/stellar-sdk";
import {
  DEFAULT_BUDGET_WARN_RATIO,
  TX_MAX_CPU_INSTRUCTIONS,
  TX_MAX_MEMORY_BYTES,
  formatBudgetProfile,
  parseSimulationCost,
  profileSimulationBudget,
  type BudgetLogger,
} from "./budget";

/** Collects warnings instead of writing them to the console. */
const recorder = (): BudgetLogger & { messages: string[] } => {
  const messages: string[] = [];
  return { messages, warn: (message: string) => messages.push(message) };
};

/** Builds a simulation response carrying a `cost` object. */
const withCost = (cpuInsns: unknown, memBytes: unknown) => ({
  id: "1",
  latestLedger: 100,
  events: [],
  minResourceFee: "12345",
  cost: { cpuInsns, memBytes },
});

describe("parseSimulationCost", () => {
  test("parses the decimal strings Soroban RPC returns", () => {
    assert.deepStrictEqual(parseSimulationCost(withCost("4250000", "1048576")), {
      cpuInstructions: 4_250_000,
      memoryBytes: 1_048_576,
    });
  });

  test("accepts numbers and bigints from hand-built transports", () => {
    assert.deepStrictEqual(parseSimulationCost(withCost(10, 20n)), {
      cpuInstructions: 10,
      memoryBytes: 20,
    });
  });

  test("accepts zero usage", () => {
    assert.deepStrictEqual(parseSimulationCost(withCost("0", "0")), {
      cpuInstructions: 0,
      memoryBytes: 0,
    });
  });

  test("rejects malformed, negative and out-of-range counts", () => {
    assert.strictEqual(parseSimulationCost(withCost("abc", "10")), null);
    assert.strictEqual(parseSimulationCost(withCost("-1", "10")), null);
    assert.strictEqual(parseSimulationCost(withCost("1.5", "10")), null);
    assert.strictEqual(parseSimulationCost(withCost(Number.NaN, "10")), null);
    assert.strictEqual(parseSimulationCost(withCost("10", undefined)), null);
    assert.strictEqual(
      parseSimulationCost(withCost("9007199254740993", "10")),
      null
    );
  });

  test("returns null when cost is absent or the response is not an object", () => {
    assert.strictEqual(parseSimulationCost({ id: "1", latestLedger: 1 }), null);
    assert.strictEqual(parseSimulationCost({ cost: null }), null);
    assert.strictEqual(parseSimulationCost(null), null);
    assert.strictEqual(parseSimulationCost(undefined), null);
    assert.strictEqual(parseSimulationCost("not-a-response"), null);
  });
});

describe("profileSimulationBudget", () => {
  test("reports utilization from cost without warning on a cheap transaction", () => {
    const logger = recorder();
    const profile = profileSimulationBudget(withCost("4250000", "1048576"), {
      logger,
    });
    assert.strictEqual(profile.source, "cost");
    assert.strictEqual(profile.cpuInstructions.used, 4_250_000);
    assert.strictEqual(profile.cpuInstructions.limit, TX_MAX_CPU_INSTRUCTIONS);
    assert.ok(Math.abs(profile.cpuInstructions.utilization! - 0.0425) < 1e-12);
    assert.strictEqual(profile.memoryBytes.limit, TX_MAX_MEMORY_BYTES);
    assert.strictEqual(profile.nearLimit, false);
    assert.strictEqual(profile.overLimit, false);
    assert.deepStrictEqual(profile.warnings, []);
    assert.deepStrictEqual(logger.messages, []);
    assert.strictEqual(profile.warnRatio, DEFAULT_BUDGET_WARN_RATIO);
  });

  test("warns when a high-gas simulation passes 80% of the CPU limit", () => {
    const logger = recorder();
    const profile = profileSimulationBudget(withCost("85000000", "1048576"), {
      logger,
    });
    assert.strictEqual(profile.nearLimit, true);
    assert.strictEqual(profile.overLimit, false);
    assert.strictEqual(profile.cpuInstructions.nearLimit, true);
    assert.strictEqual(profile.memoryBytes.nearLimit, false);
    assert.strictEqual(logger.messages.length, 1);
    assert.match(logger.messages[0], /uses 85\.0% of the CPU instruction limit/);
    assert.match(logger.messages[0], /85,000,000 \/ 100,000,000 instructions/);
    assert.deepStrictEqual(profile.warnings, logger.messages);
  });

  test("warns at exactly the 80% boundary but not just below it", () => {
    const atBoundary = profileSimulationBudget(withCost("80000000", "0"), {
      logger: null,
    });
    assert.strictEqual(atBoundary.cpuInstructions.nearLimit, true);

    const belowBoundary = profileSimulationBudget(withCost("79999999", "0"), {
      logger: null,
    });
    assert.strictEqual(belowBoundary.cpuInstructions.nearLimit, false);
    assert.deepStrictEqual(belowBoundary.warnings, []);
  });

  test("flags a transaction over the limit with distinct wording", () => {
    const logger = recorder();
    const profile = profileSimulationBudget(withCost("120000000", "1024"), {
      logger,
    });
    assert.strictEqual(profile.overLimit, true);
    assert.strictEqual(profile.cpuInstructions.overLimit, true);
    assert.match(logger.messages[0], /exceeds 120\.0% of CPU instruction limit/);
  });

  test("warns separately for memory and reports both resources", () => {
    const logger = recorder();
    const profile = profileSimulationBudget(
      withCost("95000000", String(TX_MAX_MEMORY_BYTES)),
      { logger }
    );
    assert.strictEqual(logger.messages.length, 2);
    assert.match(logger.messages[0], /CPU instruction limit/);
    assert.match(logger.messages[1], /host memory limit/);
    assert.strictEqual(profile.memoryBytes.utilization, 1);
    assert.strictEqual(profile.memoryBytes.overLimit, false);
  });

  test("honours a custom warn ratio", () => {
    const strict = profileSimulationBudget(withCost("50000000", "0"), {
      warnRatio: 0.5,
      logger: null,
    });
    assert.strictEqual(strict.cpuInstructions.nearLimit, true);
    assert.strictEqual(strict.warnRatio, 0.5);

    const relaxed = profileSimulationBudget(withCost("50000000", "0"), {
      warnRatio: 1,
      logger: null,
    });
    assert.strictEqual(relaxed.nearLimit, false);
  });

  test("honours custom resource limits", () => {
    const profile = profileSimulationBudget(withCost("900", "450"), {
      cpuInstructionLimit: 1_000,
      memoryByteLimit: 500,
      logger: null,
    });
    assert.strictEqual(profile.cpuInstructions.utilization, 0.9);
    assert.strictEqual(profile.memoryBytes.utilization, 0.9);
    assert.strictEqual(profile.warnings.length, 2);
  });

  test("falls back to transactionData instructions when cost is absent", () => {
    const logger = recorder();
    const profile = profileSimulationBudget(
      {
        id: "1",
        latestLedger: 100,
        events: [],
        minResourceFee: "12345",
        transactionData: new SorobanDataBuilder()
          .setResources(90_000_000, 2_048, 512)
          .setResourceFee(12_345)
          .build(),
      },
      { logger }
    );
    assert.strictEqual(profile.source, "transactionData");
    assert.strictEqual(profile.cpuInstructions.used, 90_000_000);
    assert.strictEqual(profile.memoryBytes.used, null);
    assert.strictEqual(profile.memoryBytes.utilization, null);
    assert.strictEqual(profile.memoryBytes.nearLimit, false);
    assert.strictEqual(logger.messages.length, 1);
    assert.match(logger.messages[0], /uses 90\.0% of the CPU instruction limit/);
  });

  test("accepts a SorobanDataBuilder that has not been built yet", () => {
    const profile = profileSimulationBudget(
      {
        transactionData: new SorobanDataBuilder().setResources(5_000, 0, 0),
      },
      { logger: null }
    );
    assert.strictEqual(profile.source, "transactionData");
    assert.strictEqual(profile.cpuInstructions.used, 5_000);
  });

  test("prefers cost over transactionData when both are present", () => {
    const profile = profileSimulationBudget(
      {
        cost: { cpuInsns: "1000", memBytes: "2000" },
        transactionData: new SorobanDataBuilder()
          .setResources(99_000_000, 0, 0)
          .build(),
      },
      { logger: null }
    );
    assert.strictEqual(profile.source, "cost");
    assert.strictEqual(profile.cpuInstructions.used, 1_000);
    assert.strictEqual(profile.memoryBytes.used, 2_000);
  });

  test("reports resources as unavailable instead of throwing", () => {
    for (const response of [
      undefined,
      null,
      {},
      { id: "1", latestLedger: 1, error: "HostError" },
      { transactionData: {} },
      { transactionData: { build: () => null } },
      {
        transactionData: {
          build: () => {
            throw new Error("corrupt XDR");
          },
        },
      },
    ]) {
      const profile = profileSimulationBudget(response, { logger: null });
      assert.strictEqual(profile.source, null);
      assert.strictEqual(profile.cpuInstructions.used, null);
      assert.strictEqual(profile.memoryBytes.used, null);
      assert.strictEqual(profile.nearLimit, false);
      assert.strictEqual(profile.overLimit, false);
      assert.deepStrictEqual(profile.warnings, []);
    }
  });

  test("rejects an invalid warn ratio or limit override", () => {
    const cases: Array<[Record<string, number>, RegExp]> = [
      [{ warnRatio: 0 }, /warnRatio must be a number in \(0, 1]/],
      [{ warnRatio: 1.5 }, /warnRatio must be a number in \(0, 1]/],
      [{ warnRatio: Number.NaN }, /warnRatio must be a number in \(0, 1]/],
      [{ cpuInstructionLimit: 0 }, /cpuInstructionLimit must be a positive integer/],
      [{ cpuInstructionLimit: 1.5 }, /cpuInstructionLimit must be a positive integer/],
      [{ memoryByteLimit: -1 }, /memoryByteLimit must be a positive integer/],
    ];
    for (const [options, message] of cases) {
      assert.throws(
        () => profileSimulationBudget(withCost("1", "1"), options),
        (error: unknown) =>
          error instanceof RangeError && message.test((error as Error).message)
      );
    }
  });

  test("defaults to the console logger and can be silenced", () => {
    const original = console.warn;
    const seen: string[] = [];
    console.warn = (message?: unknown) => {
      seen.push(String(message));
    };
    try {
      profileSimulationBudget(withCost("99000000", "0"));
      assert.strictEqual(seen.length, 1);
      assert.match(seen[0], /Soroban budget warning/);

      profileSimulationBudget(withCost("99000000", "0"), { logger: null });
      assert.strictEqual(seen.length, 1);
    } finally {
      console.warn = original;
    }
  });
});

describe("formatBudgetProfile", () => {
  test("summarizes both resources on one line", () => {
    const profile = profileSimulationBudget(withCost("85000000", "419430"), {
      logger: null,
    });
    assert.strictEqual(
      formatBudgetProfile(profile),
      "CPU 85.0% (85,000,000/100,000,000), memory 1.0% (419,430/41,943,040)"
    );
  });

  test("marks unreported resources as unavailable", () => {
    const profile = profileSimulationBudget({}, { logger: null });
    assert.strictEqual(
      formatBudgetProfile(profile),
      "CPU unavailable, memory unavailable"
    );
  });
});
