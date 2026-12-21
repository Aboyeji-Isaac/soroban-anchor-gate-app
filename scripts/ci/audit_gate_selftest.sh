#!/usr/bin/env bash
#
# Proves that the npm half of the dependency vulnerability gate actually
# blocks: `npm audit --audit-level=high` must exit non-zero for a project with
# a known high-or-critical advisory, and zero for a clean one.
#
# Run it by hand or from a scheduled job — not on every pull request. It
# installs a deliberately vulnerable package from the public registry, and that
# advisory could be withdrawn or the package patched, which would turn a
# per-PR check into a flaky one.
#
# Usage:
#   bash scripts/ci/audit_gate_selftest.sh
#
# Exit status: 0 when the gate behaves correctly, 1 otherwise.

set -euo pipefail

# A package pinned to a version with a published advisory at or above the
# gate's threshold. minimist < 1.2.6 is GHSA-xvch-5gv4-984h (prototype
# pollution), currently rated critical, so `--audit-level=high` catches it.
readonly VULNERABLE_PACKAGE="minimist@1.2.5"
readonly AUDIT_LEVEL="high"

workdir="$(mktemp -d)"
trap 'rm -rf "$workdir"' EXIT

fail() {
  echo "SELFTEST FAILED: $*" >&2
  exit 1
}

echo "=== Dependency vulnerability gate self-test ==========================="
echo "npm version: $(npm --version)"
echo "audit level: $AUDIT_LEVEL"
echo

# ---------------------------------------------------------------------------
# Case 1: a project with no dependencies must pass the gate.
# ---------------------------------------------------------------------------
echo "--- Case 1: clean project must PASS ---"
mkdir -p "$workdir/clean"
(
  cd "$workdir/clean"
  npm init -y > /dev/null 2>&1
  npm install --package-lock-only --no-audit --no-fund > /dev/null 2>&1
)
clean_status=0
(cd "$workdir/clean" && npm audit --audit-level="$AUDIT_LEVEL") || clean_status=$?
echo "exit status: $clean_status"
[ "$clean_status" -eq 0 ] ||
  fail "clean project was rejected by the gate (exit $clean_status)"
echo "OK: clean project passes."
echo

# ---------------------------------------------------------------------------
# Case 2: a project with a known high-severity advisory must fail the gate.
# ---------------------------------------------------------------------------
echo "--- Case 2: vulnerable project must FAIL ---"
mkdir -p "$workdir/vulnerable"
(
  cd "$workdir/vulnerable"
  npm init -y > /dev/null 2>&1
  npm install --package-lock-only --no-audit --no-fund \
    "$VULNERABLE_PACKAGE" > /dev/null 2>&1
)
vulnerable_status=0
(cd "$workdir/vulnerable" && npm audit --audit-level="$AUDIT_LEVEL") ||
  vulnerable_status=$?
echo "exit status: $vulnerable_status"
[ "$vulnerable_status" -ne 0 ] ||
  fail "gate accepted $VULNERABLE_PACKAGE; CI would not block this merge"
echo "OK: vulnerable project is blocked."
echo

echo "=== Self-test passed: the gate blocks high-severity advisories ========"
