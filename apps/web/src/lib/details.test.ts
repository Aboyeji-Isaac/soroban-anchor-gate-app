import assert from "node:assert/strict";
import { test } from "node:test";
import { parseId, decodeRecord } from "./details";

test("route IDs are unsigned 64-bit decimals", () => {
  assert.equal(parseId("18446744073709551615"), (1n << 64n) - 1n);
  for (const id of ["-1","1.2","E-001","18446744073709551616"]) assert.throws(()=>parseId(id));
});
test("decode a Soroban enum and reject malformed escrow data", () => {
  const record = {payer:"p",beneficiary:"b",token:"t",amount:1n,unlock_timestamp:10n,status:["Disputed"]};
  assert.equal(decodeRecord(record).status,"Disputed");
  assert.throws(()=>decodeRecord({...record,status:["Unknown"]}));
  assert.throws(()=>decodeRecord({...record,amount:0n}));
});
