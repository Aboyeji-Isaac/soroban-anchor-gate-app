#!/usr/bin/env node
/**
 * Packaging smoke test for the dual ESM/CommonJS build (#108).
 *
 * Verifies that:
 *  - package.json advertises `types`, `import` and `require` targets;
 *  - every target exists after `npm run build`;
 *  - a CommonJS `require()` consumer and an ESM `import` consumer both load
 *    the package through its public name, exactly as Node and bundlers such as
 *    Vite/Next.js resolve it.
 */
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import path from "node:path";

const packageDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const pkg = JSON.parse(readFileSync(path.join(packageDir, "package.json"), "utf8"));

assert.ok(pkg.exports && pkg.exports["."], "package.json must declare a '.' exports entry");
const rootExport = pkg.exports["."];
assert.equal(typeof rootExport.import, "string", "exports['.'].import must be declared");
assert.equal(typeof rootExport.require, "string", "exports['.'].require must be declared");
assert.equal(typeof rootExport.types, "string", "exports['.'].types must be declared");
for (const key of ["import", "require", "types"]) {
  const target = path.join(packageDir, rootExport[key]);
  assert.ok(existsSync(target), `exports['.'].${key} target is missing: ${rootExport[key]}`);
}

const specifier = pkg.name;

const cjsScript = `
const assert = require("node:assert/strict");
const sdk = require(${JSON.stringify(specifier)});
assert.equal(typeof sdk.EscrowGateClient, "function");
assert.equal(typeof sdk.computeProfileHash, "function");
console.log("CJS require() resolved the package");
`;
execFileSync(process.execPath, ["-e", cjsScript], { cwd: packageDir, stdio: "inherit" });

const esmScript = `
import assert from "node:assert/strict";
import { EscrowGateClient, computeProfileHash } from ${JSON.stringify(specifier)};
assert.equal(typeof EscrowGateClient, "function");
assert.equal(typeof computeProfileHash, "function");
console.log("ESM import resolved the package");
`;
execFileSync(process.execPath, ["--input-type=module", "-e", esmScript], {
  cwd: packageDir,
  stdio: "inherit",
});

// Vite/Next resolve the same `import` condition. Guard against accidentally
// pointing it at CommonJS output, which would break tree-shaking and named
// imports in those bundlers.
const esmSource = readFileSync(path.join(packageDir, rootExport.import), "utf8");
assert.ok(
  /(^|\n)\s*export\s/m.test(esmSource),
  "the exports['.'].import target must contain ESM exports"
);
console.log("dual-package check OK: CJS, ESM and type targets resolve");
