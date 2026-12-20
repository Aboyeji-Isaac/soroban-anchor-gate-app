import { Account, Contract, rpc, scValToNative, TransactionBuilder } from "@stellar/stellar-sdk";
import { AppConfig } from "./config";
import { escrowIdValue } from "./transaction";

export interface Details {
  payer: string;
  beneficiary: string;
  token: string;
  amount: bigint;
  unlock_timestamp: bigint;
  status: "Funded" | "Disputed" | "Refunded" | "Disbursed";
  proposal?: { proposer: string; payer_bps: number };
  lock?: Uint8Array;
  unavailable?: boolean;
}

export function parseId(value: string) {
  if (!/^\d{1,20}$/.test(value) || BigInt(value) > 0xffffffffffffffffn) throw new Error("Invalid escrow ID");
  return BigInt(value);
}

export function decodeRecord(value: Record<string, unknown>): Details {
  const status = Array.isArray(value.status) ? value.status[0] : value.status;
  if (!["Funded","Disputed","Refunded","Disbursed"].includes(status) ||
      typeof value.amount !== "bigint" || value.amount <= 0n ||
      typeof value.unlock_timestamp !== "bigint" ||
      typeof value.payer !== "string" || typeof value.beneficiary !== "string" ||
      typeof value.token !== "string") throw new Error("Unexpected escrow response");
  return { status, payer:value.payer, beneficiary:value.beneficiary, token:value.token,
    amount:value.amount, unlock_timestamp:value.unlock_timestamp };
}

export async function loadEscrow(config: AppConfig, id: bigint): Promise<Details> {
  const server = new rpc.Server(config.rpcUrl);
  const contract = new Contract(config.contractId);
  async function read(method: string) {
    // Simulation needs a source but no funded account or signature.
    const source = new Account("GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF","0");
    const tx = new TransactionBuilder(source, { networkPassphrase:config.networkPassphrase, fee:"100" })
      .addOperation(contract.call(method, escrowIdValue(id))).setTimeout(30).build();
    const sim = await server.simulateTransaction(tx);
    if (!rpc.Api.isSimulationSuccess(sim) || !sim.result) throw new Error("Escrow read unavailable");
    return scValToNative(sim.result.retval);
  }
  const data = decodeRecord(await read("get_escrow"));
  try {
    if (data.status === "Disputed") {
      const p = await read("get_settlement_proposal");
      if (p.escrow_id !== id || ![data.payer,data.beneficiary].includes(p.proposer) ||
          !Number.isInteger(p.payer_bps) || p.payer_bps < 0 || p.payer_bps > 10000) throw new Error("Invalid proposal");
      data.proposal = p;
    } else if (data.status === "Funded") {
      const lock = await read("get_hashlock");
      if (lock instanceof Uint8Array && lock.length === 32) data.lock = lock;
    }
  } catch {
    // Optional getters also reject when a proposal or hashlock is absent.
    data.unavailable = true;
  }
  return data;
}
