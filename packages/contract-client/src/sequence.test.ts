import assert from "node:assert";
import { test, describe } from "node:test";
import { Keypair } from "@stellar/stellar-sdk";
import { SequenceManager, SequenceManagerError } from "./sequence";

const ACCOUNT = Keypair.random().publicKey();

function fakeSource(start: bigint, delayMs = 0) {
  const state = { seq: start, calls: 0 };
  return {
    state,
    getAccount: async (_id: string) => {
      state.calls++;
      if (delayMs) await new Promise((r) => setTimeout(r, delayMs));
      const value = state.seq.toString();
      return { sequenceNumber: () => value };
    },
  };
}

describe("SequenceManager", () => {
  test("first reservation loads from RPC and returns on-chain + 1", async () => {
    const src = fakeSource(100n);
    const m = new SequenceManager(src);
    const r = await m.reserve(ACCOUNT);
    assert.strictEqual(r.sequence, 101n);
    assert.strictEqual(r.account.sequenceNumber(), "100");
    assert.strictEqual(src.state.calls, 1);
  });

  test("subsequent reservations increment locally without RPC", async () => {
    const src = fakeSource(5n);
    const m = new SequenceManager(src);
    const a = await m.reserve(ACCOUNT);
    const b = await m.reserve(ACCOUNT);
    const c = await m.reserve(ACCOUNT);
    assert.deepStrictEqual([a.sequence, b.sequence, c.sequence], [6n, 7n, 8n]);
    assert.strictEqual(src.state.calls, 1);
    assert.deepStrictEqual(m.pending(ACCOUNT), [6n, 7n, 8n]);
  });

  test("concurrent dispatch never hands out duplicate sequences", async () => {
    const src = fakeSource(1_000n, 5);
    const m = new SequenceManager(src);
    const results = await Promise.all(Array.from({ length: 50 }, () => m.reserve(ACCOUNT)));
    const seqs = results.map((r) => r.sequence);
    assert.strictEqual(new Set(seqs).size, 50);
    assert.deepStrictEqual(
      [...seqs].sort((a, b) => Number(a - b)),
      Array.from({ length: 50 }, (_, i) => 1_001n + BigInt(i)),
    );
    assert.strictEqual(src.state.calls, 1);
  });

  test("accounts are tracked independently", async () => {
    const other = Keypair.random().publicKey();
    const m = new SequenceManager(fakeSource(10n));
    const [a, b] = await Promise.all([m.reserve(ACCOUNT), m.reserve(other)]);
    assert.strictEqual(a.sequence, 11n);
    assert.strictEqual(b.sequence, 11n);
  });

  test("confirm removes the sequence from pending", async () => {
    const m = new SequenceManager(fakeSource(0n));
    const r = await m.reserve(ACCOUNT);
    m.confirm(ACCOUNT, r.sequence);
    assert.deepStrictEqual(m.pending(ACCOUNT), []);
    assert.throws(() => m.confirm(ACCOUNT, r.sequence), SequenceManagerError);
  });

  test("fail resynchronizes with RPC and drops later speculative sequences", async () => {
    const src = fakeSource(20n);
    const m = new SequenceManager(src);
    const a = await m.reserve(ACCOUNT); // 21
    await m.reserve(ACCOUNT); // 22
    await m.reserve(ACCOUNT); // 23
    // 21 never landed; ledger still at 20.
    await m.fail(ACCOUNT, a.sequence);
    assert.strictEqual(src.state.calls, 2);
    assert.deepStrictEqual(m.pending(ACCOUNT), []);
    const next = await m.reserve(ACCOUNT);
    assert.strictEqual(next.sequence, 21n);
  });

  test("fail keeps earlier pending sequences and resumes above them", async () => {
    const src = fakeSource(0n);
    const m = new SequenceManager(src);
    await m.reserve(ACCOUNT); // 1
    const b = await m.reserve(ACCOUNT); // 2
    src.state.seq = 0n; // 1 still in flight
    await m.fail(ACCOUNT, b.sequence);
    assert.deepStrictEqual(m.pending(ACCOUNT), [1n]);
    assert.strictEqual((await m.reserve(ACCOUNT)).sequence, 2n);
  });

  test("fail rejects unknown sequences", async () => {
    const m = new SequenceManager(fakeSource(0n));
    await m.reserve(ACCOUNT);
    await assert.rejects(m.fail(ACCOUNT, 99n), SequenceManagerError);
  });

  test("reset forces a reload", async () => {
    const src = fakeSource(7n);
    const m = new SequenceManager(src);
    await m.reserve(ACCOUNT);
    src.state.seq = 40n;
    m.reset(ACCOUNT);
    assert.strictEqual((await m.reserve(ACCOUNT)).sequence, 41n);
    m.reset();
    assert.deepStrictEqual(m.pending(ACCOUNT), []);
  });

  test("RPC errors propagate and leave the manager usable", async () => {
    let fail = true;
    const m = new SequenceManager({
      getAccount: async () => {
        if (fail) throw new Error("rpc down");
        return { sequenceNumber: () => "3" };
      },
    });
    await assert.rejects(m.reserve(ACCOUNT), /rpc down/);
    fail = false;
    assert.strictEqual((await m.reserve(ACCOUNT)).sequence, 4n);
  });

  test("rejects invalid input", async () => {
    assert.throws(() => new SequenceManager(undefined as never), SequenceManagerError);
    const m = new SequenceManager({ getAccount: async () => ({ sequenceNumber: () => "abc" }) });
    await assert.rejects(m.reserve(""), SequenceManagerError);
    await assert.rejects(m.reserve(ACCOUNT), SequenceManagerError);
  });
});
