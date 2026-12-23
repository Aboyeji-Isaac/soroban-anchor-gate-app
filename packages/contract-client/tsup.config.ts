import { defineConfig } from "tsup";

/**
 * Dual-package build for the contract client (#108).
 *
 * Emits ESM (`.mjs`) and CommonJS (`.cjs`) bundles together with declaration
 * files and source maps. Keeping the two extensions explicit means Node,
 * Vite and Next.js each select the matching condition from `exports` without
 * needing `"type": "module"` on the package.
 */
export default defineConfig({
  entry: ["src/index.ts"],
  format: ["esm", "cjs"],
  dts: true,
  sourcemap: true,
  clean: true,
  splitting: false,
  target: "es2022",
  outDir: "dist",
  outExtension({ format }) {
    return { js: format === "cjs" ? ".cjs" : ".mjs" };
  },
});
