#!/usr/bin/env node
/**
 * Gas budget regression checker (#156).
 *
 * Parses the baseline tables in `docs/gas-benchmarks.md` and the live tables
 * printed by `cargo test gas_benchmark -- --nocapture --test-threads=1`, then
 * flags any entrypoint whose CPU instructions or memory bytes grow by more than
 * the allowed threshold.
 *
 * A PR carrying the `gas-budget-approved` label overrides the failure while the
 * report still shows every regression for reviewers.
 */

'use strict';

const fs = require('node:fs');

const DEFAULT_THRESHOLD_PERCENT = 10;
const APPROVED_LABELS = new Set(['gas-budget-approved']);
const REPORT_MARKER = '<!-- gas-regression-report -->';

function parseNumber(cell) {
  const cleaned = String(cell).replace(/[`*,\s]/g, '');
  if (!/^\d+$/.test(cleaned)) return null;
  return Number(cleaned);
}

function stripCell(cell) {
  return String(cell).replace(/`/g, '').trim();
}

/**
 * Extracts gas samples from markdown tables that use the benchmark header:
 * Entrypoint | Payload | CPU Instructions | Memory (Bytes) | ...
 */
function parseGasTables(markdown) {
  const samples = new Map();
  let inTable = false;

  for (const rawLine of String(markdown).split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line.startsWith('|')) {
      inTable = false;
      continue;
    }

    const cells = line
      .replace(/^\|/, '')
      .replace(/\|$/, '')
      .split('|')
      .map((cell) => cell.trim());

    if (!inTable) {
      if (
        cells.length >= 4 &&
        stripCell(cells[0]) === 'Entrypoint' &&
        stripCell(cells[1]) === 'Payload' &&
        stripCell(cells[2]) === 'CPU Instructions' &&
        stripCell(cells[3]) === 'Memory (Bytes)'
      ) {
        inTable = true;
      }
      continue;
    }

    // Separator row: | :--- | :--- | ...
    if (cells.every((cell) => /^:?-{2,}:?$/.test(cell.replace(/\s/g, '')))) {
      continue;
    }

    if (cells.length < 4) continue;
    const entrypoint = stripCell(cells[0]);
    const payload = stripCell(cells[1]);
    const cpu = parseNumber(cells[2]);
    const mem = parseNumber(cells[3]);
    if (!entrypoint || cpu === null || mem === null) continue;

    samples.set(`${entrypoint}\u0000${payload}`, { entrypoint, payload, cpu, mem });
  }

  return samples;
}

function percentDelta(actual, baseline) {
  if (baseline === 0) return actual === 0 ? 0 : Infinity;
  return ((actual - baseline) / baseline) * 100;
}

function isOverThreshold(actual, baseline, thresholdPercent) {
  if (actual > baseline) return percentDelta(actual, baseline) > thresholdPercent;
  // Any increase when the baseline is zero is a regression.
  return false;
}

function compareGas({
  baselineText,
  actualText,
  thresholdPercent = DEFAULT_THRESHOLD_PERCENT,
  labels = [],
}) {
  const baseline = parseGasTables(baselineText);
  const actual = parseGasTables(actualText);
  const labelSet = new Set(labels.map((label) => String(label).trim()).filter(Boolean));
  const approved = [...APPROVED_LABELS].some((label) => labelSet.has(label));

  if (baseline.size === 0) {
    throw new Error('No gas baseline tables found in docs/gas-benchmarks.md');
  }
  if (actual.size === 0) {
    throw new Error('No gas benchmark tables found in the profiling output');
  }

  const rows = [];
  const regressions = [];
  const missing = [];

  for (const [key, base] of baseline) {
    const live = actual.get(key);
    if (!live) {
      missing.push({ ...base });
      rows.push({ ...base, actual: null, status: 'missing' });
      continue;
    }

    const cpuDelta = percentDelta(live.cpu, base.cpu);
    const memDelta = percentDelta(live.mem, base.mem);
    const regressed =
      isOverThreshold(live.cpu, base.cpu, thresholdPercent) ||
      isOverThreshold(live.mem, base.mem, thresholdPercent);
    const row = {
      ...base,
      actual: live,
      cpuDelta,
      memDelta,
      status: regressed ? (approved ? 'approved-regression' : 'regression') : 'ok',
    };
    rows.push(row);
    if (regressed) regressions.push(row);
  }

  const added = [];
  for (const [key, live] of actual) {
    if (!baseline.has(key)) {
      added.push(live);
      rows.push({ ...live, actual: live, status: 'new' });
    }
  }

  return {
    rows,
    regressions,
    missing,
    added,
    approved,
    thresholdPercent,
    failed: regressions.length > 0 && !approved,
  };
}

function formatPercent(delta) {
  if (!Number.isFinite(delta)) return 'n/a';
  const rounded = Math.round(delta * 100) / 100;
  return `${rounded >= 0 ? '+' : ''}${rounded}%`;
}

function formatNumber(value) {
  return Number(value).toLocaleString('en-US');
}

function renderReport(result) {
  const lines = [];
  lines.push(REPORT_MARKER);
  lines.push('## ⛽ Gas Budget Regression Report');
  lines.push('');

  if (result.failed) {
    lines.push(
      `❌ **${result.regressions.length} entr${result.regressions.length === 1 ? 'y' : 'ies'} exceed the ${result.thresholdPercent}% gas budget threshold.** Add the \`gas-budget-approved\` label with a justification to override.`
    );
  } else if (result.regressions.length > 0 && result.approved) {
    lines.push(
      `⚠️ **${result.regressions.length} regression(s) detected but approved via the \`gas-budget-approved\` label.**`
    );
  } else {
    lines.push(`✅ **No gas regression above the ${result.thresholdPercent}% threshold.**`);
  }

  lines.push('');
  lines.push('| Entrypoint | Payload | CPU (base → PR) | CPU Δ | Memory (base → PR) | Mem Δ | Status |');
  lines.push('| :--- | :--- | ---: | ---: | ---: | ---: | :--- |');

  for (const row of result.rows) {
    const live = row.actual;
    const cpu = live ? `${formatNumber(row.cpu)} → ${formatNumber(live.cpu)}` : `${formatNumber(row.cpu)} → —`;
    const mem = live ? `${formatNumber(row.mem)} → ${formatNumber(live.mem)}` : `${formatNumber(row.mem)} → —`;
    const cpuDelta = live ? formatPercent(row.cpuDelta) : 'n/a';
    const memDelta = live ? formatPercent(row.memDelta) : 'n/a';
    lines.push(
      `| \`${row.entrypoint}\` | ${row.payload} | ${cpu} | ${cpuDelta} | ${mem} | ${memDelta} | ${row.status} |`
    );
  }

  if (result.missing.length > 0) {
    lines.push('');
    lines.push(
      `⚠️ Missing from profiling output: ${result.missing
        .map((sample) => `\`${sample.entrypoint}\` (${sample.payload})`)
        .join(', ')}`
    );
  }

  if (result.added.length > 0) {
    lines.push('');
    lines.push(
      `ℹ️ New entries not in the baseline (informational): ${result.added
        .map((sample) => `\`${sample.entrypoint}\` (${sample.payload})`)
        .join(', ')}`
    );
  }

  lines.push('');
  lines.push(`Baseline: \`docs/gas-benchmarks.md\` · Threshold: ${result.thresholdPercent}%`);
  lines.push('');
  return lines.join('\n');
}

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (!token.startsWith('--')) continue;
    const key = token.slice(2);
    const value = argv[i + 1];
    if (value === undefined || value.startsWith('--')) {
      args[key] = true;
    } else {
      args[key] = value;
      i += 1;
    }
  }
  return args;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const baselinePath = args.baseline || 'docs/gas-benchmarks.md';
  const actualPath = args.actual;
  const outputPath = args.output;
  const thresholdPercent = args.threshold
    ? Number(args.threshold)
    : DEFAULT_THRESHOLD_PERCENT;
  const labels = args.labels
    ? String(args.labels)
        .split(',')
        .map((label) => label.trim())
        .filter(Boolean)
    : [];

  if (!actualPath) {
    console.error(
      'Usage: gas_regression.js --baseline <file> --actual <file> [--output <file>] [--threshold 10] [--labels a,b]'
    );
    process.exit(2);
  }

  const result = compareGas({
    baselineText: fs.readFileSync(baselinePath, 'utf8'),
    actualText: fs.readFileSync(actualPath, 'utf8'),
    thresholdPercent,
    labels,
  });
  const report = renderReport(result);

  if (outputPath) fs.writeFileSync(outputPath, report);
  process.stdout.write(`${report}\n`);

  if (result.failed) {
    console.error(
      `Gas regression: ${result.regressions
        .map((row) => `${row.entrypoint} (${row.payload})`)
        .join(', ')}`
    );
    process.exitCode = 1;
  }
}

module.exports = {
  APPROVED_LABELS,
  DEFAULT_THRESHOLD_PERCENT,
  REPORT_MARKER,
  compareGas,
  parseGasTables,
  renderReport,
};

if (require.main === module) {
  main();
}
