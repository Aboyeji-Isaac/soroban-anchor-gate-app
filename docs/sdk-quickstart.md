# TypeScript SDK Quickstart: Streams, Batching, and SEP-38 Quotes

This guide shows copy-pasteable TypeScript examples for the
`@soroban-anchor-gate/contract-client` package in
`packages/contract-client`. It covers client setup, escrow creation, SEP-38
exchange quotes, transaction simulation, recurring payment streams, and
offline batch assembly.

Every symbol imported from `@soroban-anchor-gate/contract-client` is exported
from `packages/contract-client/src/index.ts`, either directly or through one
of its `export * from` re-exports.

## Naming notes

The SDK uses explicit method names for a few operations that issues and older
notes sometimes call by shorter names:

| Common name | Actual SDK symbol | Location |
| --- | --- | --- |
| `createEscrow` | `EscrowGateClient.createEscrowWithParams` or `EscrowGateClient.buildCreateEscrowTx` + `EscrowGateClient.buildOperation("create_escrow", ...)` | `packages/contract-client/src/index.ts` |
| `simulateAndPrepareTransaction` | Web app helper in `apps/web/src/lib/transaction.ts` (not part of the SDK package) | `apps/web/src/lib/transaction.ts` |
| create-escrow fee estimate | `simulateCreateEscrow` | `packages/contract-client/src/simulation.ts` |

## Prerequisites

Build the package from the monorepo root before importing it in another
workspace:

```bash
cd packages/contract-client
npm ci
npm run build
```

The examples below use the default Testnet preset. Testnet has a
repository-verified contract deployment. Mainnet and Standalone require an
explicit contract ID.

## 1. Initialize the client

```ts
import {
  EscrowGateClient,
  TESTNET,
  createClientConfig,
} from "@soroban-anchor-gate/contract-client";

// TESTNET includes the verified contract ID and Testnet passphrase.
const config = createClientConfig(TESTNET);
const client = new EscrowGateClient(config);

console.log("Contract:", config.contractId);
console.log("RPC:", config.rpcUrl);

// Mainnet and Standalone require an explicit C... contract ID:
// import { MAINNET, createClientConfig } from "@soroban-anchor-gate/contract-client";
// const mainnetConfig = createClientConfig(
//   MAINNET,
//   "C...your-mainnet-contract-id..."
// );
// const mainnetClient = new EscrowGateClient(mainnetConfig);
```

You can also override the RPC URL with `createNetworkConfig` before calling
`createClientConfig`:

```ts
import {
  EscrowGateClient,
  createClientConfig,
  createNetworkConfig,
} from "@soroban-anchor-gate/contract-client";

const localTestnet = createNetworkConfig("testnet", {
  rpcUrl: "http://localhost:8000/soroban/rpc",
});
const client = new EscrowGateClient(createClientConfig(localTestnet));
```

## 2. Create an escrow

The SDK exposes two create-escrow entrypoints. Use
`buildCreateEscrowTx` with `buildOperation("create_escrow", ...)` for the
simple six-argument contract call:

```ts
import {
  EscrowGateClient,
  TESTNET,
  computeProfileHash,
  createClientConfig,
  toStroops,
  type EscrowCreateParams,
} from "@soroban-anchor-gate/contract-client";

const config = createClientConfig(TESTNET);
const client = new EscrowGateClient(config);

const params: EscrowCreateParams = {
  payer: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  beneficiary: "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
  token: config.contractId, // replace with the token contract address
  amount: toStroops("100.00"),
  profileHashHex: computeProfileHash("IBAN: DE89370400440532013000"),
  lockDurationSeconds: 7n * 24n * 60n * 60n,
};

const createEscrowOperation = client.buildOperation(
  "create_escrow",
  client.buildCreateEscrowTx(params)
);
```

For referral attribution, committed FX rates, HTLC hashlocks, or a secondary
beneficiary, use `createEscrowWithParams`:

```ts
import {
  EscrowGateClient,
  TESTNET,
  computeProfileHash,
  createClientConfig,
  toStroops,
} from "@soroban-anchor-gate/contract-client";

const config = createClientConfig(TESTNET);
const client = new EscrowGateClient(config);

const createEscrowWithParamsOperation = client.createEscrowWithParams({
  payer: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  beneficiary: "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
  token: config.contractId, // replace with the token contract address
  amount: toStroops("250.00"),
  profileHashHex: computeProfileHash("IBAN: DE89370400440532013000"),
  lockDuration: 30n * 24n * 60n * 60n,
  cancellationPenaltyBps: 500,
  committedRate: 10_000_000n,
});
```

Both methods return a Soroban operation. Add the operation to a
`TransactionBuilder` to simulate, sign, and submit it.

## 3. Get a SEP-38 exchange quote

`getAnchorExchangeQuote` discovers the anchor's quote server from
`/.well-known/stellar.toml`, reads `ANCHOR_QUOTE_SERVER`, and calls the SEP-38
`GET /price` endpoint. It returns an indicative quote and does not require
SEP-10 authentication.

```ts
import { getAnchorExchangeQuote } from "@soroban-anchor-gate/contract-client";

const quote = await getAnchorExchangeQuote(
  "testanchor.stellar.org",
  "iso4217:USD",
  "stellar:USDC:GA5ZSEJYB37JRC5AVCIA5MOP4RHTM335X2KGX3IHOJAPP5RE34K4KZVN",
  "100.00",
  {
    context: "sep31",
    countryCode: "US",
    sellDeliveryMethod: "bank_account",
  }
);

console.log({
  anchorDomain: quote.anchorDomain,
  quoteServer: quote.quoteServer,
  totalPrice: quote.totalPrice,
  sellAmount: quote.sellAmount,
  buyAmount: quote.buyAmount,
  fee: quote.fee,
});
```

For server-side code, tests, or a proxy, pass a custom `fetch`
implementation through `options.fetch`. Pass a SEP-10 JWT through
`options.authToken` when the anchor requires authenticated pricing.

## 4. Simulate and prepare a transaction

### SDK fee estimate for `create_escrow`

`simulateCreateEscrow` simulates `create_escrow` through Soroban RPC and
returns fee estimates as `bigint` stroops without signing or submitting:

```ts
import {
  TESTNET,
  createClientConfig,
  simulateCreateEscrow,
  toStroops,
  computeProfileHash,
} from "@soroban-anchor-gate/contract-client";

const config = createClientConfig(TESTNET);

const estimate = await simulateCreateEscrow({
  config,
  payer: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  beneficiary: "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
  token: config.contractId, // replace with the token contract address
  amount: toStroops("100.00"),
  profileHashHex: computeProfileHash("IBAN: DE89370400440532013000"),
  lockDurationSeconds: 86_400n,
});

console.log({
  resourceFeeStroops: estimate.estimatedResourceFeeStroops.toString(),
  transactionFeeStroops: estimate.estimatedTransactionFeeStroops.toString(),
  latestLedger: estimate.latestLedger,
  requiresRestore: estimate.requiresRestore,
});
```

### Web app helper: `simulateAndPrepareTransaction`

The web application has a helper named `simulateAndPrepareTransaction` in
`apps/web/src/lib/transaction.ts`. It assembles a simulation response into an
unsigned prepared transaction. This helper is not exported by the SDK
package, so import it from the web app path alias:

```ts
import { rpc } from "@stellar/stellar-sdk";
import {
  EscrowGateClient,
  TESTNET,
  createClientConfig,
  toStroops,
  computeProfileHash,
} from "@soroban-anchor-gate/contract-client";
import {
  buildInitialTransaction,
  simulateAndPrepareTransaction,
  submitSignedTransaction,
  pollTransactionConfirmation,
} from "@/lib/transaction";

const config = createClientConfig(TESTNET);
const client = new EscrowGateClient(config);
const server = new rpc.Server(config.rpcUrl);

const payer = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

const operation = client.buildOperation(
  "create_escrow",
  client.buildCreateEscrowTx({
    payer,
    beneficiary: "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
    token: config.contractId, // replace with the token contract address
    amount: toStroops("100.00"),
    profileHashHex: computeProfileHash("IBAN: DE89370400440532013000"),
    lockDurationSeconds: 86_400n,
  })
);

const tx = await buildInitialTransaction(
  server,
  payer,
  operation,
  config.networkPassphrase
);

const { preparedTx, simulation } = await simulateAndPrepareTransaction(
  server,
  tx
);

// Sign preparedTx.toXDR() with your wallet, then submit the signed envelope:
const signedXdr = await walletSign(preparedTx.toXDR(), config.networkPassphrase);
const hash = await submitSignedTransaction(server, signedXdr, config.networkPassphrase);
const confirmation = await pollTransactionConfirmation(server, hash);
console.log(confirmation);
```

`walletSign` stands for your wallet integration, such as Freighter's
`signTransaction`. Keep private keys in the wallet and never in web source.

## 5. Recurring payment streams

Streams use exact `bigint` arithmetic for rates and durations. Compute the
total locked amount with `calculateStreamTotalAmount`, build the stream call
with `createStream`, withdraw accrued funds with `streamWithdraw`, and stop a
stream early with `terminateStream`.

```ts
import {
  EscrowGateClient,
  TESTNET,
  calculateStreamWithdrawable,
  calculateStreamTotalAmount,
  createClientConfig,
  fromStroops,
  toStroops,
  type CreateStreamParams,
  type EscrowStream,
} from "@soroban-anchor-gate/contract-client";

const config = createClientConfig(TESTNET);
const client = new EscrowGateClient(config);

const payer = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
const beneficiary = "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

const streamParams: CreateStreamParams = {
  payer,
  beneficiary,
  token: config.contractId, // replace with the token contract address
  ratePerSecond: toStroops("0.00001"),
  durationSeconds: 30n * 24n * 60n * 60n,
};

const totalLocked = calculateStreamTotalAmount(
  streamParams.ratePerSecond,
  streamParams.durationSeconds
);
console.log("Total stream funding:", fromStroops(totalLocked));

const createStreamOperation = client.createStream(streamParams);

// Withdraw accrued funds from stream 1:
const withdrawOperation = client.streamWithdraw(1n);

// Terminate stream 1 early (payer only):
const terminateOperation = client.terminateStream({
  streamId: 1n,
  payer,
});

// Read stream 1 and compute the amount withdrawable at a ledger timestamp:
const getStreamOperation = client.getStream(1n);

const stream: EscrowStream = {
  payer,
  beneficiary,
  token: config.contractId, // replace with the token contract address
  ratePerSecond: streamParams.ratePerSecond,
  lastWithdrawn: 1_700_000_000n,
  endTime: 1_700_086_400n,
  terminated: false,
};

const withdrawable = calculateStreamWithdrawable(stream, 1_700_043_200n);
console.log("Withdrawable now:", fromStroops(withdrawable));
```

When an RPC response or ledger entry returns the stream struct as an
`xdr.ScVal`, decode it with `decodeEscrowStream(scVal)` or
`client.parseEscrowStream(scVal)`.

## 6. Batching and offline transaction assembly

The `batch` module separates building, signing, and submitting. This supports
air-gapped signers and batch workflows where several calls are built online,
signed elsewhere, and submitted later.

```ts
import {
  TESTNET,
  buildUnsignedXDR,
  createClientConfig,
  submitSignedXDR,
  type ContractCall,
} from "@soroban-anchor-gate/contract-client";

const config = createClientConfig(TESTNET);
const sourceAccount = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

// Discovery gateway/existing sequence number, read before going offline.
const sequence = "4294967296";

const calls: ContractCall[] = [
  {
    sourceAccount,
    sequence,
    contractId: config.contractId,
    method: "get_escrow",
    args: [
      // Built with client.buildGetEscrowTx(1n) when the client is available.
    ],
    networkPassphrase: config.networkPassphrase,
  },
];

const unsignedEnvelopes = calls.map((call) => buildUnsignedXDR(call));

// The offline signer signs each envelope, returning signed base64 XDR.
const signedEnvelopes = await Promise.all(
  unsignedEnvelopes.map((xdr) => walletSign(xdr, config.networkPassphrase))
);

// Submit each signed envelope and wait for it to settle.
for (const signedXDR of signedEnvelopes) {
  const receipt = await submitSignedXDR(signedXDR, { config });
  console.log("Settled:", receipt.hash, receipt.status);
}
```

For calls that need typed arguments, build the arguments with the client's
`build*Tx` methods and pass them in `args`. For example, a refund call uses
`client.buildRefundTx(7n)` and `method: "refund"`. The SDK also exports
`decodeTransactionXDR` for inspecting an envelope before submission and
`TransactionSubmissionError` for handling rejected, retryable, failed, or
timed-out submissions.

## 7. Error handling

Contract errors are typed. Use `isContractError` and `parseContractError` to
turn RPC or simulation failures into an error object with the contract error
code and description.

```ts
import {
  isContractError,
  parseContractError,
} from "@soroban-anchor-gate/contract-client";

try {
  await simulateCreateEscrow({
    config: createClientConfig(TESTNET),
    payer: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    beneficiary: "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
    token: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    amount: 1n,
    profileHashHex: "0".repeat(64),
    lockDurationSeconds: 86_400n,
  });
} catch (error) {
  if (isContractError(error)) {
    console.error(error.code, error.message);
  } else {
    const contractError = parseContractError(error);
    console.error(contractError?.code, contractError?.message ?? String(error));
  }
}
```

## Verification

Run the SDK checks after changing any example that relies on package exports:

```bash
cd packages/contract-client
npm run typecheck
npm run build
```

Check that each symbol imported from `@soroban-anchor-gate/contract-client`
exists in `packages/contract-client/src/index.ts` or in one of the modules it
re-exports:

```bash
for symbol in EscrowGateClient createClientConfig createNetworkConfig TESTNET \
  getAnchorExchangeQuote simulateCreateEscrow toStroops fromStroops \
  calculateStreamTotalAmount calculateStreamWithdrawable decodeEscrowStream \
  buildUnsignedXDR submitSignedXDR decodeTransactionXDR isContractError \
  parseContractError computeProfileHash; do
  grep -Rq "export .*${symbol}" packages/contract-client/src || echo "Missing: ${symbol}"
done
```
