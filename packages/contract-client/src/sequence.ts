/**
 * Automatic sequence number management with a local speculative queue.
 *
 * Stellar rejects a transaction whose sequence number is not exactly one more
 * than the source account's current sequence (`txBadSeq`). When an application
 * submits several escrow transactions from the same account back to back, each
 * `getAccount` call returns the same on-chain sequence, so every transaction
 * after the first collides. {@link SequenceManager} hands out sequence numbers
 * from an in-memory counter per account, serializes reservations so concurrent
 * callers never receive the same number, and resynchronizes with the RPC
 * server when a transaction fails so the queue never drifts from the ledger.
 *
 * @packageDocumentation
 */

import { Account } from "@stellar/stellar-sdk";

/** Minimal RPC surface used to load an account's on-chain sequence. */
export interface SequenceSource {
  /** Loads the account; only `sequenceNumber()` is used. */
  getAccount(accountId: string): Promise<{ sequenceNumber(): string }>;
}

/** A sequence number reserved for one transaction. */
export interface SequenceReservation {
  /** Source account the reservation belongs to. */
  accountId: string;
  /** Sequence number the transaction must use. */
  sequence: bigint;
  /**
   * An `Account` positioned so that `TransactionBuilder` produces a
   * transaction with {@link SequenceReservation.sequence}.
   */
  account: Account;
}

/** Thrown for invalid input or a misuse of {@link SequenceManager}. */
export class SequenceManagerError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "SequenceManagerError";
  }
}

interface AccountState {
  /** Last sequence known to be committed on chain (or loaded from RPC). */
  confirmed: bigint;
  /** Last sequence handed out locally. */
  next: bigint;
  /** Sequences reserved but not yet confirmed or failed. */
  pending: Set<bigint>;
  /** Tail of the per-account mutex chain. */
  lock: Promise<void>;
  /** When true, the next reservation reloads the sequence from RPC. */
  stale: boolean;
}

function parseSequence(value: string): bigint {
  if (!/^\d+$/.test(value)) {
    throw new SequenceManagerError(`invalid sequence number from RPC: ${value}`);
  }
  return BigInt(value);
}

/**
 * Tracks pending sequence numbers per account and issues them speculatively.
 *
 * Usage:
 * ```ts
 * const seq = new SequenceManager(server);
 * const r = await seq.reserve(publicKey);
 * const tx = new TransactionBuilder(r.account, opts).addOperation(op).build();
 * try {
 *   await submit(tx);
 *   seq.confirm(publicKey, r.sequence);
 * } catch (err) {
 *   await seq.fail(publicKey, r.sequence);
 *   throw err;
 * }
 * ```
 */
export class SequenceManager {
  private readonly accounts = new Map<string, AccountState>();

  constructor(private readonly source: SequenceSource) {
    if (!source || typeof source.getAccount !== "function") {
      throw new SequenceManagerError("a source with getAccount() is required");
    }
  }

  /** Runs `fn` while holding the per-account lock. */
  private async withLock<T>(accountId: string, fn: (s: AccountState) => Promise<T>): Promise<T> {
    let state = this.accounts.get(accountId);
    if (!state) {
      state = { confirmed: -1n, next: -1n, pending: new Set(), lock: Promise.resolve(), stale: true };
      this.accounts.set(accountId, state);
    }
    const s = state;
    let release!: () => void;
    const previous = s.lock;
    s.lock = new Promise<void>((r) => (release = r));
    await previous;
    try {
      return await fn(s);
    } finally {
      release();
    }
  }

  private async load(accountId: string, s: AccountState): Promise<void> {
    const account = await this.source.getAccount(accountId);
    const onChain = parseSequence(account.sequenceNumber());
    s.confirmed = onChain;
    // Never move backwards past sequences still in flight.
    let maxPending = onChain;
    for (const p of s.pending) if (p > maxPending) maxPending = p;
    s.next = s.pending.size > 0 ? maxPending : onChain;
    s.stale = false;
  }

  /**
   * Reserves the next sequence number for `accountId`.
   *
   * The first reservation (or the first after {@link fail} / {@link reset})
   * loads the on-chain sequence; later ones increment locally without an RPC
   * round trip. Concurrent calls are serialized so each gets a unique number.
   */
  async reserve(accountId: string): Promise<SequenceReservation> {
    if (typeof accountId !== "string" || accountId.length === 0) {
      throw new SequenceManagerError("accountId must be a non-empty string");
    }
    return this.withLock(accountId, async (s) => {
      if (s.stale) await this.load(accountId, s);
      s.next += 1n;
      s.pending.add(s.next);
      // TransactionBuilder increments the account's sequence when building.
      const account = new Account(accountId, (s.next - 1n).toString());
      return { accountId, sequence: s.next, account };
    });
  }

  /** Marks a reserved sequence as committed on chain. */
  confirm(accountId: string, sequence: bigint): void {
    const s = this.accounts.get(accountId);
    if (!s || !s.pending.delete(sequence)) {
      throw new SequenceManagerError(`sequence ${sequence} is not pending for ${accountId}`);
    }
    if (sequence > s.confirmed) s.confirmed = sequence;
  }

  /**
   * Marks a reserved sequence as failed and resynchronizes with RPC.
   *
   * A failed (or never-included) transaction leaves a gap that would make
   * every later speculative sequence invalid, so the local counter is reloaded
   * from the ledger before the next reservation is issued.
   */
  async fail(accountId: string, sequence: bigint): Promise<void> {
    await this.withLock(accountId, async (s) => {
      if (!s.pending.delete(sequence)) {
        throw new SequenceManagerError(`sequence ${sequence} is not pending for ${accountId}`);
      }
      s.stale = true;
      // Reservations above the failed one can no longer succeed.
      for (const p of [...s.pending]) if (p > sequence) s.pending.delete(p);
      await this.load(accountId, s);
    });
  }

  /** Sequences currently reserved and awaiting confirmation, ascending. */
  pending(accountId: string): bigint[] {
    const s = this.accounts.get(accountId);
    return s ? [...s.pending].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0)) : [];
  }

  /** Forces the next reservation for `accountId` to reload from RPC. */
  reset(accountId?: string): void {
    if (accountId === undefined) {
      this.accounts.clear();
      return;
    }
    const s = this.accounts.get(accountId);
    if (s) {
      s.pending.clear();
      s.stale = true;
    }
  }
}
