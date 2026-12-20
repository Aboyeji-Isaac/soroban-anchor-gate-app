import { test, describe } from "node:test";
import assert from "node:assert";
import { Keypair } from "@stellar/stellar-sdk";
import {
  LAST_STEP,
  WIZARD_DRAFT_STORAGE_KEY,
  WizardState,
  clearWizardDraft,
  extractWizardDraft,
  initialWizardState,
  loadWizardDraft,
  restoreWizardState,
  saveWizardDraft,
  validateStep,
  wizardReducer,
  type StorageLike,
} from "./wizard";

const TOKEN = "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT";
const filled = (over: Partial<WizardState> = {}): WizardState => ({
  ...initialWizardState(TOKEN),
  amount: "10",
  beneficiary: Keypair.random().publicKey(),
  routingInfo: "DE89370400440532013000",
  ...over,
});

describe("wizard step validation", () => {
  test("step 0 rejects bad token, zero/invalid amount and insufficient balance", () => {
    assert.match(validateStep(filled({ token: "nope" }), 0)!, /contract address/);
    assert.match(validateStep(filled({ amount: "0" }), 0)!, /greater than zero/);
    assert.ok(validateStep(filled({ amount: "abc" }), 0));
    assert.match(validateStep(filled({ balance: 99_999_999n }), 0)!, /balance/);
  });
  test("step 0 accepts amount equal to balance and unknown balance", () => {
    assert.strictEqual(validateStep(filled({ balance: 100_000_000n }), 0), null);
    assert.strictEqual(validateStep(filled({ balance: null }), 0), null);
  });
  test("step 1 validates recipient and routing", () => {
    assert.match(validateStep(filled({ beneficiary: "x" }), 1)!, /Recipient/);
    assert.match(validateStep(filled({ routingInfo: "  " }), 1)!, /required/);
    assert.strictEqual(validateStep(filled({ beneficiary: TOKEN }), 1), null);
  });
  test("step 2 bounds the lock duration", () => {
    for (const d of ["0", "366", "1.5", ""]) assert.ok(validateStep(filled({ lockDurationDays: d }), 2), d);
    for (const d of ["1", "365"]) assert.strictEqual(validateStep(filled({ lockDurationDays: d }), 2), null);
  });
});

describe("wizard reducer transitions", () => {
  test("next is blocked while the current step is invalid", () => {
    const s = initialWizardState(TOKEN);
    assert.strictEqual(wizardReducer(s, { type: "next" }).step, 0);
  });
  test("walks forward through all steps and stops at the last", () => {
    let s = filled();
    for (let i = 0; i < LAST_STEP; i++) s = wizardReducer(s, { type: "next" });
    assert.strictEqual(s.step, LAST_STEP);
    assert.strictEqual(wizardReducer(s, { type: "next" }).step, LAST_STEP);
  });
  test("back never goes below zero and preserves data", () => {
    let s = wizardReducer(filled(), { type: "next" });
    s = wizardReducer(s, { type: "back" });
    assert.strictEqual(s.step, 0);
    assert.strictEqual(s.amount, "10");
    assert.strictEqual(wizardReducer(s, { type: "back" }).step, 0);
  });
  test("goto forward requires earlier steps valid; backward always allowed", () => {
    assert.strictEqual(wizardReducer(initialWizardState(TOKEN), { type: "goto", step: 2 }).step, 0);
    assert.strictEqual(wizardReducer(filled(), { type: "goto", step: 3 }).step, 3);
    assert.strictEqual(wizardReducer(filled({ step: 3 }), { type: "goto", step: 0 }).step, 0);
    assert.strictEqual(wizardReducer(filled(), { type: "goto", step: 9 }).step, 0);
  });
  test("set and setBalance update fields", () => {
    let s = wizardReducer(initialWizardState(TOKEN), { type: "set", field: "amount", value: "5" });
    s = wizardReducer(s, { type: "setBalance", balance: 7n });
    assert.strictEqual(s.amount, "5");
    assert.strictEqual(s.balance, 7n);
  });

  test("clearSensitive wipes routingInfo while preserving safe draft fields", () => {
    const s = filled({ routingInfo: "DE89370400440532013000", amount: "42", lockDurationDays: "14" });
    const cleared = wizardReducer(s, { type: "clearSensitive" });
    assert.strictEqual(cleared.routingInfo, "");
    assert.strictEqual(cleared.amount, "42");
    assert.strictEqual(cleared.beneficiary, s.beneficiary);
    assert.strictEqual(cleared.lockDurationDays, "14");
  });
});

function createMemoryStorage(): StorageLike & { dump: () => Record<string, string> } {
  const data = new Map<string, string>();
  return {
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
    removeItem: (key) => {
      data.delete(key);
    },
    dump: () => Object.fromEntries(data.entries()),
  };
}

describe("wizard draft sessionStorage persistence", () => {
  test("saves non-PII fields and never persists plaintext IBAN / routingInfo", () => {
    const storage = createMemoryStorage();
    const state = filled({
      amount: "250.5",
      lockDurationDays: "14",
      routingInfo: "DE89370400440532013000",
    });

    saveWizardDraft(state, storage);

    const raw = storage.getItem(WIZARD_DRAFT_STORAGE_KEY);
    assert.ok(raw, "draft should be persisted");
    assert.ok(!raw.includes("DE89370400440532013000"), "plaintext IBAN must never be persisted");
    assert.ok(!raw.includes("routingInfo"), "routingInfo key must not be persisted");

    assert.deepStrictEqual(JSON.parse(raw), extractWizardDraft(state));
  });

  test("restores saved draft fields across reload while keeping routingInfo empty", () => {
    const storage = createMemoryStorage();
    const beneficiary = Keypair.random().publicKey();
    const saved = filled({
      beneficiary,
      amount: "125",
      lockDurationDays: "30",
      routingInfo: "GB29NWBK60161331926819",
    });

    saveWizardDraft(saved, storage);
    const restored = restoreWizardState("CDEFAULT", storage);

    assert.strictEqual(restored.token, TOKEN);
    assert.strictEqual(restored.amount, "125");
    assert.strictEqual(restored.beneficiary, beneficiary);
    assert.strictEqual(restored.lockDurationDays, "30");
    assert.strictEqual(restored.routingInfo, "");
    assert.strictEqual(restored.step, 0);
  });

  test("ignores injected sensitive keys and malformed JSON in sessionStorage", () => {
    const storage = createMemoryStorage();
    storage.setItem(
      WIZARD_DRAFT_STORAGE_KEY,
      JSON.stringify({
        token: TOKEN,
        amount: "50",
        beneficiary: "GAAA",
        lockDurationDays: "10",
        routingInfo: "SECRET-IBAN-SHOULD-BE-IGNORED",
        iban: "SECRET-IBAN",
      })
    );

    const draft = loadWizardDraft(storage);
    assert.deepStrictEqual(draft, {
      token: TOKEN,
      amount: "50",
      beneficiary: "GAAA",
      lockDurationDays: "10",
    });
    assert.strictEqual("routingInfo" in (draft ?? {}), false);

    storage.setItem(WIZARD_DRAFT_STORAGE_KEY, "{not valid json");
    assert.strictEqual(loadWizardDraft(storage), null);
  });

  test("clearWizardDraft removes saved draft and storage errors are swallowed safely", () => {
    const storage = createMemoryStorage();
    saveWizardDraft(filled(), storage);
    assert.ok(storage.getItem(WIZARD_DRAFT_STORAGE_KEY));
    clearWizardDraft(storage);
    assert.strictEqual(storage.getItem(WIZARD_DRAFT_STORAGE_KEY), null);

    const brokenStorage: StorageLike = {
      getItem: () => {
        throw new Error("SecurityError");
      },
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
      removeItem: () => {
        throw new Error("SecurityError");
      },
    };
    assert.doesNotThrow(() => saveWizardDraft(filled(), brokenStorage));
    assert.strictEqual(loadWizardDraft(brokenStorage), null);
    assert.doesNotThrow(() => clearWizardDraft(brokenStorage));
  });
});
