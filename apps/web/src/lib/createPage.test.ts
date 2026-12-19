import assert from "node:assert";
import { describe, test } from "node:test";
import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { Keypair } from "@stellar/stellar-sdk";
import CreateEscrowPage from "../app/create/page";
import { EscrowWizard, type TokenOption } from "../components/wizard/EscrowWizard";
import {
  evaluateBalance,
  parseHorizonAccount,
  type TokenBalanceSnapshot,
} from "../hooks/useTokenBalance";
import { getAppConfig } from "./config";
import { hashRoutingInfo } from "./crypto";
import {
  buildEscrowContractCall,
  validateEscrowForm,
  verifyWalletNetwork,
} from "./transaction";
import {
  LAST_STEP,
  WIZARD_STEPS,
  initialWizardState,
  validateStep,
  wizardReducer,
  type WizardState,
} from "./wizard";

const config = getAppConfig();
const VALID_TOKEN = config.nativeSacTokenAddress;
const USDC_TOKEN = "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT";
const TOKENS: TokenOption[] = [
  { label: "Native SAC (XLM)", address: VALID_TOKEN },
  { label: "USDC SAC", address: USDC_TOKEN },
];
const PAYER = Keypair.random().publicKey();
const BENEFICIARY = Keypair.random().publicKey();

function validWizardState(overrides: Partial<WizardState> = {}): WizardState {
  return {
    ...initialWizardState(VALID_TOKEN),
    amount: "125.5",
    balance: 5_000_000_000n,
    beneficiary: BENEFICIARY,
    routingInfo: "IBAN: DE89370400440532013000",
    lockDurationDays: "7",
    ...overrides,
  };
}

describe("/create page rendering", () => {
  test("renders heading, wizard progress steps, and Connect Freighter button", () => {
    const html = renderToStaticMarkup(React.createElement(CreateEscrowPage));
    assert.ok(html.includes("Create Escrow"));
    assert.ok(html.includes("Connect Freighter"));
    assert.ok(html.includes('data-testid="escrow-wizard"'));
    for (let i = 0; i < WIZARD_STEPS.length; i++) {
      const escaped = WIZARD_STEPS[i].replace(/&/g, "&amp;");
      assert.ok(
        html.includes(`${i + 1}. ${escaped}`),
        `missing wizard step ${i + 1}: ${WIZARD_STEPS[i]}`
      );
    }
    assert.ok(html.includes("Connect wallet to check balance"));
  });

  test("renders inline balance guard alert and status message in EscrowWizard", () => {
    const html = renderToStaticMarkup(
      React.createElement(EscrowWizard, {
        walletAddress: PAYER,
        tokens: TOKENS,
        fetchBalance: async () => 50_000_000n,
        simulate: async () => "Simulation OK. Estimated resource fee: 1000 stroops.",
        onSubmit: async () => undefined,
        busy: false,
        statusMessage: "Escrow confirmed in ledger 12345. Tx abcdef1234…",
        balanceAlert: "Insufficient XLM balance: 125.5 required, 5 available.",
        balanceOk: false,
      })
    );

    assert.ok(html.includes('role="alert"'));
    assert.ok(html.includes("Insufficient XLM balance: 125.5 required, 5 available."));
    assert.ok(html.includes('role="status"'));
    assert.ok(html.includes("Escrow confirmed in ledger 12345."));
  });

  test("disables Back button on step 0 and reflects busy state", () => {
    const html = renderToStaticMarkup(
      React.createElement(EscrowWizard, {
        walletAddress: PAYER,
        tokens: TOKENS,
        fetchBalance: async () => 1_000_000_000n,
        simulate: async () => "Simulation OK",
        onSubmit: async () => undefined,
        busy: true,
        statusMessage: "Submitting…",
      })
    );

    assert.ok(html.includes("Submitting…"));
    assert.ok(html.includes("disabled"));
  });
});

describe("/create form validation states and error messages", () => {
  test("validates step 0 token address, amount bounds, and balance limit", () => {
    assert.strictEqual(
      validateStep(validWizardState({ token: "not-a-contract" }), 0),
      "Token must be a valid C... contract address"
    );
    assert.strictEqual(
      validateStep(validWizardState({ amount: "0" }), 0),
      "Amount must be greater than zero"
    );
    assert.ok(validateStep(validWizardState({ amount: "-10" }), 0));
    assert.ok(validateStep(validWizardState({ amount: "" }), 0));
    assert.strictEqual(
      validateStep(validWizardState({ amount: "600", balance: 5_000_000_000n }), 0),
      "Amount exceeds your available balance"
    );
    assert.strictEqual(
      validateStep(validWizardState({ amount: "500", balance: 5_000_000_000n }), 0),
      null
    );
  });

  test("validates step 1 recipient address and bank routing details", () => {
    assert.strictEqual(
      validateStep(validWizardState({ beneficiary: "invalid-address" }), 1),
      "Recipient must be a valid Stellar public key or contract address"
    );
    assert.strictEqual(
      validateStep(validWizardState({ routingInfo: "   " }), 1),
      "Bank IBAN / routing details are required"
    );
    assert.strictEqual(validateStep(validWizardState({ beneficiary: BENEFICIARY }), 1), null);
    assert.strictEqual(validateStep(validWizardState({ beneficiary: USDC_TOKEN }), 1), null);
  });

  test("validates step 2 lock duration boundaries", () => {
    for (const invalid of ["0", "-5", "366", "7.5", "abc", ""]) {
      assert.strictEqual(
        validateStep(validWizardState({ lockDurationDays: invalid }), 2),
        "Lock duration must be a whole number of days between 1 and 365",
        `expected lockDurationDays="${invalid}" to fail`
      );
    }
    for (const valid of ["1", "7", "365"]) {
      assert.strictEqual(validateStep(validWizardState({ lockDurationDays: valid }), 2), null);
    }
  });

  test("validateEscrowForm rejects invalid payer, beneficiary, token, amount, duration, and routing", () => {
    const base = {
      payer: PAYER,
      beneficiary: BENEFICIARY,
      token: VALID_TOKEN,
      amount: "125.5",
      lockDurationDays: "7",
      routingInfo: "IBAN: DE89370400440532013000",
    };

    const ok = validateEscrowForm(base);
    assert.strictEqual(ok.baseUnitsAmount, 1_255_000_000n);
    assert.strictEqual(ok.lockDurationSeconds, 7n * 86_400n);

    assert.throws(() => validateEscrowForm({ ...base, payer: "" }), /Invalid payer/);
    assert.throws(
      () => validateEscrowForm({ ...base, beneficiary: "bad" }),
      /Invalid contractor\/beneficiary address/
    );
    assert.throws(
      () => validateEscrowForm({ ...base, token: "bad" }),
      /Invalid token contract address/
    );
    assert.throws(() => validateEscrowForm({ ...base, amount: "0" }), /greater than zero/);
    assert.throws(
      () => validateEscrowForm({ ...base, lockDurationDays: "0" }),
      /positive integer between 1 and 365 days/
    );
    assert.throws(
      () => validateEscrowForm({ ...base, routingInfo: "  " }),
      /routing information cannot be empty/i
    );
  });
});

describe("/create balance guard warnings", () => {
  test("blocks submission when balance snapshot is unavailable", () => {
    const check = evaluateBalance(null, 100_000_000n, { tokenSymbol: "XLM" });
    assert.strictEqual(check.sufficient, false);
    assert.strictEqual(check.reason, "unavailable");
    assert.match(check.alert ?? "", /Unable to verify your wallet balance/);
  });

  test("warns when token balance is below required amount", () => {
    const snapshot = parseHorizonAccount(
      {
        balances: [
          { asset_type: "native", balance: "50.0000000" },
          { asset_type: "credit_alphanum4", asset_code: "USDC", balance: "25.0000000" },
        ],
        subentry_count: 1,
      },
      { code: "USDC" }
    );

    const check = evaluateBalance(snapshot, 100_000_000_0n, { tokenSymbol: "USDC" });
    assert.strictEqual(check.sufficient, false);
    assert.strictEqual(check.reason, "insufficient-token");
    assert.match(check.alert ?? "", /Insufficient USDC balance/);
  });

  test("warns when available XLM above reserve cannot cover network fee", () => {
    const snapshot: TokenBalanceSnapshot = {
      tokenBalance: 5_000_000_000n,
      tokenFound: true,
      xlmBalance: 10_000_000n,
      minimumXlmReserve: 10_000_000n,
      availableXlm: 0n,
    };

    const check = evaluateBalance(snapshot, 100_000_000n, {
      tokenSymbol: "USDC",
      requiredXlmFeeStroops: 100_000n,
    });
    assert.strictEqual(check.sufficient, false);
    assert.strictEqual(check.reason, "insufficient-xlm");
    assert.match(check.alert ?? "", /Insufficient XLM/);
  });

  test("allows submission when token and XLM fee balances are sufficient", () => {
    const snapshot = parseHorizonAccount({
      balances: [{ asset_type: "native", balance: "250.0000000" }],
      subentry_count: 2,
    });

    const check = evaluateBalance(snapshot, 1_000_000_000n, {
      tokenSymbol: "XLM",
      requiredXlmFeeStroops: 100_000n,
    });
    assert.strictEqual(check.sufficient, true);
    assert.strictEqual(check.reason, null);
    assert.strictEqual(check.alert, null);
  });
});

describe("/create wizard completion and submission flow callbacks", () => {
  test("advances wizard state from step 0 to final review step and builds contract call", async () => {
    let state = initialWizardState(VALID_TOKEN);
    state = wizardReducer(state, { type: "set", field: "amount", value: "125.5" });
    state = wizardReducer(state, { type: "setBalance", balance: 5_000_000_000n });
    state = wizardReducer(state, { type: "next" });
    assert.strictEqual(state.step, 1);

    state = wizardReducer(state, { type: "set", field: "beneficiary", value: BENEFICIARY });
    state = wizardReducer(state, {
      type: "set",
      field: "routingInfo",
      value: "IBAN: DE89370400440532013000",
    });
    state = wizardReducer(state, { type: "next" });
    assert.strictEqual(state.step, 2);

    state = wizardReducer(state, { type: "set", field: "lockDurationDays", value: "14" });
    state = wizardReducer(state, { type: "next" });
    assert.strictEqual(state.step, LAST_STEP);

    const validated = validateEscrowForm({
      payer: PAYER,
      beneficiary: state.beneficiary,
      token: state.token,
      amount: state.amount,
      lockDurationDays: state.lockDurationDays,
      routingInfo: state.routingInfo,
    });
    const profileHash = await hashRoutingInfo(validated.routingInfo);
    assert.match(profileHash, /^[0-9a-f]{64}$/);

    const op = buildEscrowContractCall(config.contractId, validated, profileHash);
    assert.ok(op, "expected Soroban invokeHostFunction operation");
  });

  test("verifyWalletNetwork rejects mismatched network and accepts configured network", () => {
    assert.doesNotThrow(() =>
      verifyWalletNetwork(
        { networkPassphrase: config.networkPassphrase },
        config.networkPassphrase
      )
    );
    assert.throws(
      () =>
        verifyWalletNetwork(
          { networkPassphrase: "Public Global Stellar Network ; September 2015" },
          config.networkPassphrase
        ),
      /network mismatch/i
    );
  });

  test("simulate and submit completion callbacks report preview and confirmation messages", async () => {
    const events: string[] = [];
    const state = validWizardState({ step: LAST_STEP });

    const simulate = async (s: WizardState): Promise<string> => {
      validateEscrowForm({
        payer: PAYER,
        beneficiary: s.beneficiary,
        token: s.token,
        amount: s.amount,
        lockDurationDays: s.lockDurationDays,
        routingInfo: s.routingInfo,
      });
      events.push("simulated");
      return "Simulation OK. Estimated resource fee: 42000 stroops.";
    };

    const onSubmit = async (s: WizardState): Promise<void> => {
      await simulate(s);
      events.push(`submitted:${s.amount}:${s.lockDurationDays}`);
    };

    const preview = await simulate(state);
    assert.match(preview, /Simulation OK\. Estimated resource fee: 42000 stroops\./);

    await onSubmit(state);
    assert.deepStrictEqual(events, ["simulated", "simulated", "submitted:125.5:7"]);
  });
});
