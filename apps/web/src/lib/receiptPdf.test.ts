import assert from "node:assert";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, test } from "node:test";
import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  RECEIPT_BRAND,
  RECEIPT_DISCLAIMER,
  ReceiptPDF,
  buildReceiptPdf,
  formatReceiptTimestamp,
  isStellarAddress,
  receiptFileName,
  validateReceipt,
  wrapText,
  type ReceiptTransaction,
} from "../components/ReceiptPDF";

const MOCK: ReceiptTransaction = {
  transactionHash:
    "9f2c1b7d4e6a8c0d2f4b6a8c0e2d4f6a8b0c2e4d6f8a0b2c4d6e8f0a2b4c6d8e",
  timestamp: "2026-11-20T10:15:00.000Z",
  payer: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  beneficiary: "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
  anchorId: "anchor-ngn-001",
  amount: "1250.0000000",
  token: "USDC",
  feePaid: "0.0001000",
  escrowId: "42",
  network: "Stellar Testnet",
};

function pdfText(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString("latin1");
}

describe("ReceiptPDF document structure", () => {
  test("emits a well-formed single-page PDF", () => {
    const text = pdfText(buildReceiptPdf(MOCK));
    assert.ok(text.startsWith("%PDF-1.4"));
    assert.ok(text.trimEnd().endsWith("%%EOF"));
    assert.ok(text.includes("/Count 1"));
    assert.ok(text.includes("/MediaBox"));
  });

  test("every xref offset points at its object", () => {
    const text = pdfText(buildReceiptPdf(MOCK));
    const xrefStart = text.lastIndexOf("xref\n0 ");
    assert.ok(xrefStart > 0);

    const header = text.slice(xrefStart).split("\n");
    const count = Number(header[1].split(" ")[1]);
    assert.strictEqual(count, 8);

    // header: ["xref", "0 <count>", free entry (object 0), object 1, ...]
    for (let id = 1; id < count; id++) {
      const entry = header[2 + id];
      const offset = Number(entry.slice(0, 10));
      assert.ok(
        text.startsWith(`${id} 0 obj`, offset),
        `xref entry ${id} does not point at object ${id}`
      );
    }
  });

  test("records the content length matching the stream body", () => {
    const text = pdfText(buildReceiptPdf(MOCK));
    const declared = Number(/\/Length (\d+)/.exec(text)?.[1]);
    const body = text.slice(text.indexOf("stream\n") + "stream\n".length, text.indexOf("endstream"));
    assert.strictEqual(declared, body.length);
  });
});

describe("ReceiptPDF content", () => {
  test("includes branding, settlement details, and the transaction proof", () => {
    const text = pdfText(buildReceiptPdf(MOCK));
    assert.ok(text.includes(RECEIPT_BRAND));
    assert.ok(text.includes("Escrow Settlement Receipt"));
    assert.ok(text.includes(MOCK.transactionHash));
    assert.ok(text.includes(MOCK.payer));
    assert.ok(text.includes(MOCK.beneficiary));
    assert.ok(text.includes(MOCK.anchorId));
    assert.ok(text.includes("1250.0000000 USDC"));
    assert.ok(text.includes("2026-11-20 10:15:00 UTC"));
    assert.ok(text.includes("anchor-ngn-001"));
  });

  test("includes the legal disclaimer", () => {
    const text = pdfText(buildReceiptPdf(MOCK));
    assert.ok(text.includes("LEGAL DISCLAIMER"));
    assert.ok(text.includes("not a licensed money transmitter"));
    assert.ok(text.includes(RECEIPT_DISCLAIMER.slice(0, 40)));
  });

  test("omits optional rows that were not provided", () => {
    const text = pdfText(
      buildReceiptPdf({ ...MOCK, feePaid: undefined, escrowId: undefined, network: undefined })
    );
    assert.ok(!text.includes("FEES PAID"));
    assert.ok(!text.includes("ESCROW ID"));
  });

  test("escapes parentheses and strips non-ASCII characters", () => {
    const text = pdfText(buildReceiptPdf({ ...MOCK, anchorId: "(G)ABC\\", payer: "Ünicode" }));
    assert.ok(text.includes("\\(G\\)ABC\\\\"));
    assert.ok(text.includes("?nicode"));
  });
});

describe("ReceiptPDF validation", () => {
  test("accepts a complete transaction", () => {
    assert.deepStrictEqual(validateReceipt(MOCK), []);
  });

  test("reports every missing required field", () => {
    const errors = validateReceipt({});
    assert.strictEqual(errors.length, 6);
    assert.ok(errors.some((error) => error.includes("transaction hash")));
    assert.ok(errors.some((error) => error.includes("timestamp")));
  });

  test("rejects a receipt with an unparseable timestamp", () => {
    assert.ok(
      validateReceipt({ ...MOCK, timestamp: "not-a-date" }).some((error) =>
        error.includes("timestamp")
      )
    );
    assert.strictEqual(formatReceiptTimestamp("not-a-date"), "");
  });

  test("throws instead of producing a corrupt document", () => {
    assert.throws(
      () => buildReceiptPdf({ ...MOCK, transactionHash: "" }),
      /Cannot build receipt PDF/
    );
  });
});

describe("ReceiptPDF helpers", () => {
  test("derives a filename from the transaction hash", () => {
    assert.strictEqual(
      receiptFileName(MOCK),
      "soroban-anchor-receipt-9f2c1b7d4e6a.pdf"
    );
    assert.strictEqual(receiptFileName({ ...MOCK, transactionHash: "" }), "soroban-anchor-receipt-escrow.pdf");
  });

  test("wraps long text on word boundaries", () => {
    const lines = wrapText("one two three four five", 9);
    assert.deepStrictEqual(lines, ["one two", "three", "four five"]);
    assert.deepStrictEqual(wrapText("", 10), []);
  });

  test("formats timestamps as UTC strings", () => {
    assert.strictEqual(
      formatReceiptTimestamp(new Date("2026-01-02T03:04:05.678Z")),
      "2026-01-02 03:04:05 UTC"
    );
  });

  test("splits overlong unbroken Stellar G... and C... addresses in wrapText", () => {
    const gAddr = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
    const cAddr = "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT";
    const gLines = wrapText(gAddr, 28);
    const cLines = wrapText(cAddr, 20);

    assert.deepStrictEqual(gLines, [gAddr.slice(0, 28), gAddr.slice(28)]);
    assert.ok(gLines.every((line) => line.length <= 28));
    assert.strictEqual(cLines.join(""), cAddr);
    assert.ok(cLines.every((line) => line.length <= 20));
  });

  test("identifies 56-character Stellar G... and C... StrKey addresses", () => {
    assert.strictEqual(
      isStellarAddress("GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"),
      true
    );
    assert.strictEqual(
      isStellarAddress("CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT"),
      true
    );
    assert.strictEqual(isStellarAddress("anchor-ngn-001"), false);
    assert.strictEqual(isStellarAddress("GSHORT"), false);
  });
});

describe("ReceiptPDF overflow and A4 print layout", () => {
  const CONTRACT_MOCK: ReceiptTransaction = {
    ...MOCK,
    payer: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    beneficiary: "CBIHLECKLMXYK6FPHSGGVYF6AHNFRHR3T5EIFIS3PFQDFKDQWNR25PHT",
  };

  test("renders ReceiptPDF with break-all, font-mono, and min-w-0 for G... and C... addresses", () => {
    const html = renderToStaticMarkup(React.createElement(ReceiptPDF, { transaction: CONTRACT_MOCK }));
    assert.ok(html.includes("receipt-pdf"));
    assert.ok(html.includes("min-w-0"));
    assert.ok(html.includes("font-mono"));
    assert.ok(html.includes("break-all"));
    assert.ok(html.includes('data-stellar-address="true"'));
    assert.ok(html.includes(CONTRACT_MOCK.payer));
    assert.ok(html.includes(CONTRACT_MOCK.beneficiary));
  });

  test("PDF stream scales down long identifiers and wraps tokens beyond the line budget", () => {
    const veryLongToken = "C".repeat(120);
    const text = pdfText(buildReceiptPdf({ ...CONTRACT_MOCK, anchorId: veryLongToken }));
    assert.ok(text.includes(`/F1 9 Tf`), "long identifiers use compact 9pt font for A4 margin fit");
    assert.ok(text.includes("C".repeat(72)));
    assert.ok(text.includes("C".repeat(48)));
  });

  test("print.css constrains receipt grids and Stellar addresses within A4 printable width", () => {
    const css = readFileSync(
      resolve(process.cwd(), "src/app/escrow/[id]/print.css"),
      "utf8"
    );
    assert.ok(css.includes("size: A4 portrait"), "declares A4 portrait page size");
    assert.ok(css.includes("word-break: break-all"), "forces wrapping on unbroken addresses");
    assert.ok(css.includes("overflow-wrap: anywhere"), "prevents horizontal clipping");
    assert.ok(css.includes("min-width: 0"), "prevents CSS grid tracks from overflowing A4 width");
    assert.ok(css.includes("[data-stellar-address]"), "styles Stellar addresses explicitly for print");
  });
});

test("live state exports without claiming settlement or inventing transaction fields", () => {
  const state: ReceiptTransaction = { ...MOCK, transactionHash: "", timestamp: "", anchorId: "",
    escrowId: "42", network: "Testnet", token: "XLM", snapshot: { status: "Funded", contractId: "C123" } };
  const text = new TextDecoder().decode(buildReceiptPdf(state));
  assert.match(text, /Escrow state snapshot/);
  assert.match(text, /Funded/);
  assert.match(text, /C123/);
  assert.doesNotMatch(text, /Escrow Settlement Receipt|SETTLED AT|TRANSACTION HASH/);
  assert.strictEqual(receiptFileName(state), "soroban-anchor-state-42.pdf");
  assert.throws(() => buildReceiptPdf({ ...state, escrowId: "" }));
  assert.throws(() => buildReceiptPdf({ ...state, snapshot: undefined }));
});
