import assert from "node:assert";
import { test, describe } from "node:test";
import { Keypair, xdr } from "@stellar/stellar-sdk";
import {
  DEFAULT_BUMP_THRESHOLD_LEDGERS,
  LEDGERS_PER_DAY,
  SECONDS_PER_LEDGER,
  buildEscrowLedgerKey,
  inspectEscrowTTL,
} from "./ttl";

const contractId = "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT";
const config = {
  contractId,
  rpcUrl: "https://soroban-testnet.stellar.org",
  networkPassphrase: "Test SDF Network ; September 2015",
};
const mockServer = (entries: unknown[], latestLedger: number) => ({
  getLedgerEntries: async () => ({ entries, latestLedger }),
}) as never;

describe("inspectEscrowTTL", () => {
  test("returns remaining ledgers and days without bump", async () => {
    const info = await inspectEscrowTTL(1n, {
      config,
      server: mockServer([{ liveUntilLedgerSeq: 1000 + 2 * LEDGERS_PER_DAY + 100_000 }], 1000),
    });
    assert.strictEqual(info.remainingLedgers, 2 * LEDGERS_PER_DAY + 100_000);
    assert.ok(Math.abs(info.remainingDays - (2 + 100_000 / LEDGERS_PER_DAY)) < 1e-9);
    assert.strictEqual(info.needsBump, false);
  });

  test("recommends bump at the threshold boundary", async () => {
    const info = await inspectEscrowTTL(1n, {
      config,
      server: mockServer([{ liveUntilLedgerSeq: 100_500 }], 500),
    });
    assert.strictEqual(info.remainingLedgers, 100_000);
    assert.strictEqual(info.needsBump, true);
    assert.match(info.recommendation, /Bump recommended/);
  });

  test("honours a custom threshold and clamps expired to zero", async () => {
    const info = await inspectEscrowTTL(2n, {
      config,
      bumpThresholdLedgers: 10,
      server: mockServer([{ liveUntilLedgerSeq: 90 }], 100),
    });
    assert.strictEqual(info.remainingLedgers, 0);
    assert.strictEqual(info.needsBump, true);
  });

  test("throws when the entry is missing", async () => {
    await assert.rejects(
      inspectEscrowTTL(3n, { config, server: mockServer([], 10) }),
      /not found or already expired/
    );
  });

  test("rejects negative ids, bad threshold and bad config", async () => {
    const server = mockServer([], 1);
    await assert.rejects(inspectEscrowTTL(-1n, { config, server }), /negative/);
    await assert.rejects(
      inspectEscrowTTL(1n, { config, server, bumpThresholdLedgers: -1 }),
      /non-negative/
    );
    await assert.rejects(
      inspectEscrowTTL(1n, { config: { ...config, contractId: Keypair.random().publicKey() }, server })
    );
  });

  test("classifies entries just above the default threshold as active", async () => {
    const currentLedger = 50_000;
    const remaining = DEFAULT_BUMP_THRESHOLD_LEDGERS + 1;
    const info = await inspectEscrowTTL(10n, {
      config,
      server: mockServer(
        [{ liveUntilLedgerSeq: currentLedger + remaining }],
        currentLedger
      ),
    });

    assert.strictEqual(info.escrowId, 10n);
    assert.strictEqual(info.currentLedger, currentLedger);
    assert.strictEqual(info.liveUntilLedger, currentLedger + remaining);
    assert.strictEqual(info.remainingLedgers, remaining);
    assert.strictEqual(
      info.remainingDays,
      (remaining * SECONDS_PER_LEDGER) / 86_400
    );
    assert.strictEqual(info.needsBump, false);
    assert.strictEqual(info.recommendation, "No bump required");
  });

  test("classifies entries at the default threshold as expiring soon", async () => {
    const currentLedger = 50_000;
    const remaining = DEFAULT_BUMP_THRESHOLD_LEDGERS;
    const info = await inspectEscrowTTL(11n, {
      config,
      server: mockServer(
        [{ liveUntilLedgerSeq: currentLedger + remaining }],
        currentLedger
      ),
    });

    assert.strictEqual(info.remainingLedgers, remaining);
    assert.strictEqual(info.needsBump, true);
    assert.match(info.recommendation, /^Bump recommended:/);
    assert.ok(info.recommendation.includes(String(remaining)));
  });

  test("classifies archived entries at and below the current ledger", async () => {
    const currentLedger = 75_000;
    for (const [escrowId, liveUntil] of [
      [20n, currentLedger],
      [21n, currentLedger - 1],
      [22n, 0],
    ] as const) {
      const info = await inspectEscrowTTL(escrowId, {
        config,
        server: mockServer([{ liveUntilLedgerSeq: liveUntil }], currentLedger),
      });
      assert.strictEqual(info.remainingLedgers, 0);
      assert.strictEqual(info.remainingDays, 0);
      assert.strictEqual(info.needsBump, true);
      assert.match(info.recommendation, /^Bump recommended: only 0 ledgers/);
    }
  });

  test("reports the recommended remaining-ledger count in the message", async () => {
    const currentLedger = 1_000;
    const remaining = LEDGERS_PER_DAY;
    const info = await inspectEscrowTTL(30n, {
      config,
      server: mockServer(
        [{ liveUntilLedgerSeq: currentLedger + remaining }],
        currentLedger
      ),
    });

    assert.strictEqual(info.remainingLedgers, LEDGERS_PER_DAY);
    assert.strictEqual(info.remainingDays, 1);
    assert.strictEqual(
      info.recommendation,
      `Bump recommended: only ${LEDGERS_PER_DAY} ledgers (~1.0 days) remain`
    );
  });

  test("applies custom threshold boundaries deterministically", async () => {
    const currentLedger = 4_000;
    const threshold = 10;

    const above = await inspectEscrowTTL(40n, {
      config,
      bumpThresholdLedgers: threshold,
      server: mockServer(
        [{ liveUntilLedgerSeq: currentLedger + threshold + 1 }],
        currentLedger
      ),
    });
    assert.strictEqual(above.remainingLedgers, threshold + 1);
    assert.strictEqual(above.needsBump, false);

    const at = await inspectEscrowTTL(41n, {
      config,
      bumpThresholdLedgers: threshold,
      server: mockServer(
        [{ liveUntilLedgerSeq: currentLedger + threshold }],
        currentLedger
      ),
    });
    assert.strictEqual(at.remainingLedgers, threshold);
    assert.strictEqual(at.needsBump, true);

    const zeroThresholdArchived = await inspectEscrowTTL(42n, {
      config,
      bumpThresholdLedgers: 0,
      server: mockServer([{ liveUntilLedgerSeq: currentLedger }], currentLedger),
    });
    assert.strictEqual(zeroThresholdArchived.remainingLedgers, 0);
    assert.strictEqual(zeroThresholdArchived.needsBump, true);

    const zeroThresholdActive = await inspectEscrowTTL(43n, {
      config,
      bumpThresholdLedgers: 0,
      server: mockServer([{ liveUntilLedgerSeq: currentLedger + 1 }], currentLedger),
    });
    assert.strictEqual(zeroThresholdActive.remainingLedgers, 1);
    assert.strictEqual(zeroThresholdActive.needsBump, false);
    assert.strictEqual(zeroThresholdActive.recommendation, "No bump required");
  });

  test("rejects entries missing liveUntilLedgerSeq and non-integer thresholds", async () => {
    await assert.rejects(
      inspectEscrowTTL(50n, {
        config,
        server: mockServer([{}], 100),
      }),
      /not found or already expired/
    );
    const server = mockServer([], 100);
    await assert.rejects(
      inspectEscrowTTL(50n, { config, server, bumpThresholdLedgers: 1.5 }),
      /non-negative integer/
    );
  });

  test("builds a persistent contract-data key", () => {
    const key = buildEscrowLedgerKey(contractId, 7n);
    assert.strictEqual(key.type, "contractData");
    assert.strictEqual(
      (key as any).contractData.durability.name,
      xdr.ContractDataDurability.persistent.name
    );
  });
});
