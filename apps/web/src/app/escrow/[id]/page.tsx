"use client";

import { useEffect, useRef, useState } from "react";
import dynamic from "next/dynamic";
import { useParams } from "next/navigation";
import { getAddress, getNetworkDetails, requestAccess, signTransaction } from "@stellar/freighter-api";
import { rpc } from "@stellar/stellar-sdk";
import { getAppConfig } from "@/lib/config";
import { Details, loadEscrow, parseId } from "@/lib/details";
import { buildInitialTransaction, simulateAndPrepareTransaction, verifyWalletNetwork,
  submitSignedTransaction, pollTransactionConfirmation, buildProposeSettlementCall,
  buildAcceptSettlementCall, verifyPreimage, buildReleaseWithPreimageCall } from "@/lib/transaction";
import { DisputeSlider } from "@/components/DisputeSlider";
import { EscrowTimeline } from "@/components/EscrowTimeline";
import { CountdownTimer } from "@/components/CountdownTimer";
import { Button } from "@/components/ui/button";
import "./print.css";

const PaymentQR = dynamic(() => import("@/components/PaymentQR"), {
  ssr: false,
  loading: () => (
    <div role="status" aria-live="polite" data-testid="payment-qr-loading" className="text-xs text-muted-foreground animate-pulse">
      Loading payment QR code...
    </div>
  ),
});

const ReceiptPDF = dynamic(() => import("@/components/ReceiptPDF"), {
  ssr: false,
  loading: () => (
    <div role="status" aria-live="polite" data-testid="receipt-pdf-loading" className="text-xs text-muted-foreground animate-pulse">
      Loading receipt...
    </div>
  ),
});

function Skeleton() {
  return <div role="status" className="mx-auto max-w-3xl animate-pulse rounded-xl bg-muted p-12">Reading escrow…</div>;
}

const demo: Details = { payer:"Demo payer", beneficiary:"Demo beneficiary", token:"XLM",
  status:"Funded", amount:1250000000n, unlock_timestamp:0n };

export default function Page() {
  const {id} = useParams<{id:string}>();
  return <Escrow key={id} id={id}/>;
}

function Escrow({id}: {id:string}) {
  const [attempt,retry] = useState(0);
  const [record,setRecord] = useState<Details>();
  const [error,setError] = useState("");
  const [wallet,setWallet] = useState("");
  const [bps,setBps] = useState(5000);
  const [busy,setBusy] = useState(false);
  const [message,setMessage] = useState("");
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const sample = id === "E-001";
  useEffect(() => {
    if (sample) return;
    let active = true;
    async function refresh() {
      try {
        const result = await loadEscrow(getAppConfig(), parseId(id));
        if (active) setRecord(result);
      } catch {
        if (active) setError("Could not read this escrow. Check the ID and RPC connection.");
      }
    }
    void refresh();
    return () => {active = false;};
  }, [attempt,id,sample]);
  function reload() {setRecord(undefined);setError("");retry(n=>n+1);}
  if (!sample && !record && !error) return <Skeleton/>;
  const data = record ?? demo;
  const amount = (data.amount/10000000n).toString()+"."+(data.amount%10000000n).toString().padStart(7,"0");
  const party = wallet === data.payer || wallet === data.beneficiary;
  const config = record ? getAppConfig() : null;
  const native = config && data.token === config.nativeSacTokenAddress;
  const proposal = data.proposal;
  async function act(kind:"connect"|"accept"|"propose"|"release") {
    if (!record || !config || busy) return;
    setBusy(true);
    setMessage("");
    try {
      const escrow = parseId(id);
      if (kind === "connect") await requestAccess();
      const {address} = await getAddress();
      if (!address) throw new Error("Connect Freighter first");
      verifyWalletNetwork(await getNetworkDetails(),config.networkPassphrase);
      setWallet(address);
      if (kind === "connect") return;
      if (address !== wallet || !party) throw new Error("Reconnect the escrow participant wallet");
      if (kind === "release" && (!record.lock || address !== record.beneficiary)) return;
      if (kind !== "release" && record.status !== "Disputed") return;
      if (kind === "accept") {
        const current = await loadEscrow(config,escrow);
        if (!proposal || proposal.proposer === address || current.proposal?.proposer !== proposal.proposer ||
            current.proposal.payer_bps !== proposal.payer_bps) throw new Error("Proposal changed. Refresh the escrow.");
      }
      const op = kind === "release" ? buildReleaseWithPreimageCall(config.contractId,escrow,
        await verifyPreimage(input.current?.value ?? "",record.lock!))
        : kind === "accept" ? buildAcceptSettlementCall(config.contractId,escrow,address)
        : buildProposeSettlementCall(config.contractId,escrow,address,bps);
      dialog.current?.close();
      const server = new rpc.Server(config.rpcUrl);
      const tx = await buildInitialTransaction(server,address,op,config.networkPassphrase);
      const {preparedTx} = await simulateAndPrepareTransaction(server,tx);
      const signed = await signTransaction(preparedTx.toXDR(), {address,networkPassphrase:config.networkPassphrase});
      if (signed.error || !signed.signedTxXdr) throw new Error("Signature declined");
      const hash = await submitSignedTransaction(server,signed.signedTxXdr,config.networkPassphrase);
      setMessage("Submitted "+hash);
      await pollTransactionConfirmation(server,hash);
      setMessage("Confirmed "+hash);
      reload();
    } catch (e) {
      setMessage(kind === "release" ? (e instanceof Error && e.message.includes("does not match")
        ? "Secret does not match the hashlock" : "Release could not be confirmed. Check your wallet and escrow.")
        : e instanceof Error ? e.message : "Request failed");
    } finally {setBusy(false);}
  }
  return <main className="mx-auto max-w-3xl space-y-6 px-5 py-10">
    <h1 className="text-2xl font-semibold">Escrow {id}</h1>
    {!record && <strong className="rounded bg-amber-100 p-2 text-amber-950">Demo · sample data only</strong>}
    {error && <p role="alert">{error}</p>}
    {!sample && <Button disabled={busy} onClick={reload}>{error ? "Retry" : "Refresh"}</Button>}
    <section className="space-y-3 break-all rounded-xl border p-5">
      <h2 className="text-xl">{amount} {native ? "XLM" : data.token}</h2>
      <p>Payer · {data.payer}</p><p>Beneficiary · {data.beneficiary}</p>
    </section>
    <EscrowTimeline status={data.status} escrowId={id}/>
    {record && data.status === "Funded" && <CountdownTimer expiresAt={Number(data.unlock_timestamp)*1000}/>}
    {record && native && data.status === "Funded" && <details><summary>Direct payment QR · bypasses escrow</summary>
      <PaymentQR destination={data.beneficiary} amount={amount} networkPassphrase={config.networkPassphrase}/></details>}
    {record && !native && <p>Payment QR unavailable without verified asset details.</p>}
    {record && <p>PDF unavailable until the settlement hash, ledger time and anchor are verified.</p>}
    {record && config && <ReceiptPDF transaction={{payer:data.payer,beneficiary:data.beneficiary,amount,
      snapshot:{status:record.status,contractId:config.contractId},network:config.networkPassphrase,
      token:native?"XLM":data.token,escrowId:id,transactionHash:"",timestamp:"",anchorId:""}}/>}
    {record && (data.status==="Disputed" || data.lock) &&
      <Button disabled={busy} onClick={()=>act("connect")}>{wallet || "Connect Freighter"}</Button>}
    {record && data.status==="Disputed" && party && <section className="space-y-4 rounded-xl border p-5">
      <h2>Mutual settlement</h2>
      <DisputeSlider payerBps={bps} onChange={setBps}/>
      <Button disabled={busy} onClick={()=>act("propose")}>Propose split</Button>
      {proposal && <p>Payer {proposal.payer_bps/100}% · Beneficiary {(10000-proposal.payer_bps)/100}%</p>}
      {proposal && proposal.proposer!==wallet && <Button disabled={busy} onClick={()=>act("accept")}>Accept existing split</Button>}
    </section>}
    {data.unavailable && <p>No proposal or hashlock could be read. Refresh to check again.</p>}
    {record && data.lock && wallet===data.beneficiary && <Button disabled={busy} onClick={()=>dialog.current?.showModal()}>Reveal secret</Button>}
    <dialog ref={dialog} className="m-auto max-w-md rounded-xl bg-background p-6 text-foreground" onClose={()=>{if(input.current) input.current.value="";}}>
      <form className="space-y-4" onSubmit={e=>{e.preventDefault();void act("release");}}>
        <label>UTF-8 secret<input required type="password" autoComplete="off" ref={input} className="w-full rounded border p-2"/></label>
        <p>The RPC will see a matching secret during simulation before signing. Submission makes it public.</p>
        <p role="alert">{message}</p>
        <Button type="submit" disabled={busy}>Verify and release</Button>
        <Button type="button" onClick={()=>dialog.current?.close()}>Cancel</Button>
      </form>
    </dialog>
    <p aria-live="polite" className="break-all">{message}</p>
  </main>;
}
