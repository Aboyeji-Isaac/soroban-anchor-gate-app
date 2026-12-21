#!/usr/bin/env bash
#
# Merge gate for the Go relay's dependency vulnerabilities.
#
# `govulncheck` has no ignore file, so it cannot distinguish a newly introduced
# advisory from the ones the relay already carries. This wrapper does: it fails
# only on a reachable advisory that is NOT in the baseline, which is what
# "block PRs that introduce a high/critical CVE" actually requires.
#
# The baseline is also checked for rot: if a listed advisory is no longer
# reachable, the gate fails and asks for the entry to be removed, so the list
# can only shrink.
#
# Only advisories govulncheck reports as *called* count. An advisory in a module
# the relay never reaches is recorded by the scan but is not a live risk, and
# failing on it would train people to ignore this gate.
#
# Usage:
#   bash scripts/ci/govulncheck_gate.sh [module-dir] [baseline-file]
#
# Defaults: services/relay and services/relay/govulncheck-baseline.txt
#
# Exit status: 0 when no un-baselined advisory is reachable, 1 otherwise.

set -uo pipefail

readonly MODULE_DIR="${1:-services/relay}"
readonly BASELINE_FILE="${2:-services/relay/govulncheck-baseline.txt}"

if ! command -v govulncheck > /dev/null 2>&1; then
  echo "::error::govulncheck is not installed or not on PATH." >&2
  exit 1
fi

report="$(mktemp)"
trap 'rm -f "$report"' EXIT

echo "Scanning $MODULE_DIR with $(govulncheck -version 2>/dev/null |
  head -1 || echo govulncheck)"

# govulncheck exits 3 when it finds something, which is not an error here: the
# baseline comparison below decides the verdict.
(cd "$MODULE_DIR" && govulncheck -format=json ./...) > "$report" 2>/dev/null
scan_status=$?
if [ "$scan_status" -ne 0 ] && [ "$scan_status" -ne 3 ]; then
  echo "::error::govulncheck failed to run (exit $scan_status)." >&2
  exit 1
fi

python3 - "$report" "$BASELINE_FILE" <<'PY'
"""Compares reachable advisories against the committed baseline."""
import json
import sys

report_path, baseline_path = sys.argv[1], sys.argv[2]

decoder = json.JSONDecoder()
raw = open(report_path, encoding="utf-8").read()
objects = []
index = 0
while index < len(raw):
    while index < len(raw) and raw[index].isspace():
        index += 1
    if index >= len(raw):
        break
    obj, index = decoder.raw_decode(raw, index)
    objects.append(obj)

# A finding is reachable ("called") when govulncheck resolved the trace down to
# a specific function in the scanned module's call graph.
reachable = {}
for obj in objects:
    finding = obj.get("finding")
    if not finding:
        continue
    if not any("function" in frame for frame in finding.get("trace", [])):
        continue
    # trace[0] is the vulnerable symbol itself; later frames walk out to the
    # relay's own entry point.
    vulnerable = (finding.get("trace") or [{}])[0]
    reachable[finding["osv"]] = {
        "module": vulnerable.get("module") or "standard library",
        "version": vulnerable.get("version") or "",
        "fixed": finding.get("fixed_version") or "none published",
    }

try:
    baseline_lines = open(baseline_path, encoding="utf-8").read().splitlines()
except FileNotFoundError:
    baseline_lines = []
baseline = {
    line.split("#", 1)[0].strip()
    for line in baseline_lines
    if line.split("#", 1)[0].strip()
}

introduced = sorted(set(reachable) - baseline)
stale = sorted(baseline - set(reachable))

print(f"Reachable advisories: {len(reachable)}")
print(f"Baselined advisories: {len(baseline)}")
print()

if introduced:
    print("NEW reachable advisories (not in the baseline):")
    for osv in introduced:
        detail = reachable[osv]
        print(
            f"  {osv}  {detail['module']}@{detail['version']}"
            f"  -> fixed in {detail['fixed']}"
        )
        print(f"    https://pkg.go.dev/vuln/{osv}")
    print()

if stale:
    print("Baseline entries that are no longer reachable:")
    for osv in stale:
        print(f"  {osv}")
    print()

if introduced:
    print(
        "::error::This change introduces "
        f"{len(introduced)} reachable Go advisory/advisories. Upgrade the "
        "affected module, or add the ID to "
        f"{baseline_path} with a written justification."
    )
    sys.exit(1)

if stale:
    print(
        "::error::"
        f"{len(stale)} baseline entry/entries no longer apply. Remove them "
        f"from {baseline_path} so the gate keeps blocking a regression."
    )
    sys.exit(1)

print("No un-baselined reachable advisories. Gate passed.")
PY
