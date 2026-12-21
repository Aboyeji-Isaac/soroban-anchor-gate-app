import { StrKey } from "@stellar/stellar-sdk";
import { parseTokenAmount } from "./crypto";

export const WIZARD_STEPS = ["Token & Amount", "Recipient", "Timeout & Arbiter", "Review & Sign"] as const;
export const LAST_STEP = WIZARD_STEPS.length - 1;
export const WIZARD_DRAFT_STORAGE_KEY = "soroban_escrow_wizard_draft_v1";

/**
 * Non-sensitive draft fields persisted to `sessionStorage` across reloads.
 * Plaintext banking details (`routingInfo` / IBAN / account numbers) are intentionally excluded.
 */
export interface WizardDraft {
  token: string;
  amount: string;
  beneficiary: string;
  lockDurationDays: string;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface WizardState {
  step: number;
  token: string;
  amount: string;
  /** Payer balance in base units, or null when unknown. */
  balance: bigint | null;
  beneficiary: string;
  routingInfo: string;
  lockDurationDays: string;
  /** Advisory only: disputes are resolved on-chain by the protocol admin. */
  arbiter: "protocol-admin";
}

export type WizardAction =
  | { type: "set"; field: "token" | "amount" | "beneficiary" | "routingInfo" | "lockDurationDays"; value: string }
  | { type: "setBalance"; balance: bigint | null }
  | { type: "restoreDraft"; draft: Partial<WizardDraft> }
  | { type: "clearSensitive" }
  | { type: "next" }
  | { type: "back" }
  | { type: "goto"; step: number };

function getDefaultSessionStorage(): StorageLike | null {
  if (typeof window === "undefined") return null;
  try {
    return window.sessionStorage ?? null;
  } catch {
    return null;
  }
}

/** Extracts only the safe non-PII draft fields, stripping sensitive banking secrets. */
export function extractWizardDraft(
  state: Pick<WizardState, "token" | "amount" | "beneficiary" | "lockDurationDays">
): WizardDraft {
  return {
    token: state.token,
    amount: state.amount,
    beneficiary: state.beneficiary,
    lockDurationDays: state.lockDurationDays,
  };
}

/** Persists safe non-PII wizard fields to `sessionStorage`. Never writes `routingInfo`. */
export function saveWizardDraft(
  state: Pick<WizardState, "token" | "amount" | "beneficiary" | "lockDurationDays">,
  storage: StorageLike | null = getDefaultSessionStorage()
): void {
  if (!storage) return;
  try {
    storage.setItem(WIZARD_DRAFT_STORAGE_KEY, JSON.stringify(extractWizardDraft(state)));
  } catch {
    // Ignore storage quota or privacy-mode errors.
  }
}

/** Reads and sanitizes the saved wizard draft from `sessionStorage`, ignoring unknown/sensitive keys. */
export function loadWizardDraft(
  storage: StorageLike | null = getDefaultSessionStorage()
): Partial<WizardDraft> | null {
  if (!storage) return null;
  try {
    const raw = storage.getItem(WIZARD_DRAFT_STORAGE_KEY);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const record = parsed as Record<string, unknown>;
    const draft: Partial<WizardDraft> = {};
    if (typeof record.token === "string") draft.token = record.token;
    if (typeof record.amount === "string") draft.amount = record.amount;
    if (typeof record.beneficiary === "string") draft.beneficiary = record.beneficiary;
    if (typeof record.lockDurationDays === "string") draft.lockDurationDays = record.lockDurationDays;
    return Object.keys(draft).length > 0 ? draft : null;
  } catch {
    return null;
  }
}

/** Removes any persisted wizard draft from `sessionStorage`. */
export function clearWizardDraft(
  storage: StorageLike | null = getDefaultSessionStorage()
): void {
  if (!storage) return;
  try {
    storage.removeItem(WIZARD_DRAFT_STORAGE_KEY);
  } catch {
    // Ignore storage access errors.
  }
}

/** Builds initial wizard state overlaid with any safe draft values from `sessionStorage`. */
export function restoreWizardState(
  defaultToken: string,
  storage: StorageLike | null = getDefaultSessionStorage()
): WizardState {
  const base = initialWizardState(defaultToken);
  const draft = loadWizardDraft(storage);
  if (!draft) return base;
  return wizardReducer(base, { type: "restoreDraft", draft });
}

export function initialWizardState(token: string): WizardState {
  return {
    step: 0,
    token,
    amount: "",
    balance: null,
    beneficiary: "",
    routingInfo: "",
    lockDurationDays: "7",
    arbiter: "protocol-admin",
  };
}

/** Returns an error message for the given step, or null when it is valid. */
export function validateStep(state: WizardState, step: number): string | null {
  try {
    if (step === 0) {
      if (!StrKey.isValidContract(state.token)) return "Token must be a valid C... contract address";
      const base = parseTokenAmount(state.amount, 7);
      if (base <= 0n) return "Amount must be greater than zero";
      if (state.balance !== null && base > state.balance) return "Amount exceeds your available balance";
    } else if (step === 1) {
      const b = state.beneficiary;
      if (!StrKey.isValidEd25519PublicKey(b) && !StrKey.isValidContract(b)) {
        return "Recipient must be a valid Stellar public key or contract address";
      }
      if (state.routingInfo.trim() === "") return "Bank IBAN / routing details are required";
    } else if (step === 2) {
      const days = Number(state.lockDurationDays);
      if (!Number.isInteger(days) || days < 1 || days > 365) {
        return "Lock duration must be a whole number of days between 1 and 365";
      }
    }
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
  return null;
}

export function wizardReducer(state: WizardState, action: WizardAction): WizardState {
  switch (action.type) {
    case "set":
      return { ...state, [action.field]: action.value };
    case "setBalance":
      return { ...state, balance: action.balance };
    case "restoreDraft":
      return {
        ...state,
        token: action.draft.token ? action.draft.token : state.token,
        amount: action.draft.amount ?? state.amount,
        beneficiary: action.draft.beneficiary ?? state.beneficiary,
        lockDurationDays: action.draft.lockDurationDays ? action.draft.lockDurationDays : state.lockDurationDays,
        routingInfo: "",
      };
    case "clearSensitive":
      return { ...state, routingInfo: "" };
    case "next":
      if (state.step >= LAST_STEP || validateStep(state, state.step) !== null) return state;
      return { ...state, step: state.step + 1 };
    case "back":
      return state.step > 0 ? { ...state, step: state.step - 1 } : state;
    case "goto": {
      // Jumping forward requires every earlier step to be valid.
      if (action.step < 0 || action.step > LAST_STEP) return state;
      for (let s = 0; s < action.step; s++) if (validateStep(state, s) !== null) return state;
      return { ...state, step: action.step };
    }
  }
}
