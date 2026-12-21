#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
#
# check_math_common_sync.sh — fail if the replay-engine copy of math_common.rs
# drifts from the canonical contract file (Issue #964).
#
# Single source of truth: contracts/src/math_common.rs.
# replay-engine/src/math_common.rs MUST be byte-for-byte identical because it
# is compiled into the offline replay crate and used by the same settlement
# math as live settlement.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

CANONICAL="$REPO_ROOT/contracts/src/math_common.rs"
MIRROR="$REPO_ROOT/replay-engine/src/math_common.rs"

if [ ! -f "$CANONICAL" ]; then
  echo "ERROR: canonical file not found: $CANONICAL" >&2
  exit 1
fi
if [ ! -f "$MIRROR" ]; then
  echo "ERROR: replay mirror not found: $MIRROR" >&2
  exit 1
fi

if cmp -s "$CANONICAL" "$MIRROR"; then
  echo "OK: math_common.rs is synchronized (contracts/ == replay-engine/)"
  exit 0
fi

echo "ERROR: math_common.rs drift detected between contract and replay-engine." >&2
echo "  Canonical: $CANONICAL" >&2
echo "  Mirror   : $MIRROR" >&2
echo "" >&2
echo "Diff (canonical -> mirror):" >&2
diff -u "$CANONICAL" "$MIRROR" >&2 || true
echo "" >&2
echo "Fix by copying the canonical file:" >&2
echo "  cp contracts/src/math_common.rs replay-engine/src/math_common.rs" >&2
exit 1
