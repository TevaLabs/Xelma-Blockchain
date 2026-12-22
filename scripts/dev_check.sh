#!/usr/bin/env bash
#
# dev_check.sh — Run local CI checks in the same order and with the same flags
# as .github/workflows/ci.yml.
#
# Usage:
#   ./scripts/dev_check.sh           # Full CI mirror (fmt, tests, clippy, WASM build & size gate)
#   ./scripts/dev_check.sh --quick   # Fast pre-push check (fmt, clippy, unit tests only)
#   ./scripts/dev_check.sh --help    # Show usage information
#
# Run from the repository root, or anywhere — paths are resolved relative to
# the script's own location.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

QUICK=0

usage() {
  cat <<'EOF'
Usage: ./scripts/dev_check.sh [OPTIONS]

Run local validation gates mirroring .github/workflows/ci.yml.

Options:
  --quick      Fast mode: run cargo fmt --check, clippy, and library unit tests only.
               Skips targeted suites, benchmarks, and the release WASM build/size gate.
  -h, --help   Show this help message and exit.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --quick)
      QUICK=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: Unknown option: $1" >&2
      echo "" >&2
      usage >&2
      exit 1
      ;;
  esac
done

cd "$REPO_ROOT"

export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-always}"
export RUST_BACKTRACE="${RUST_BACKTRACE:-1}"

step() {
  echo ""
  echo "============================================"
  echo "  $1"
  echo "============================================"
}

if [[ "$QUICK" -eq 1 ]]; then
  step "[1/3] Formatting check (cargo fmt)"
  cargo fmt --all -- --check

  step "[2/3] Clippy lints (CI flags)"
  cargo clippy --workspace --all-targets --locked -- -D warnings

  step "[3/3] Quick unit tests (cargo test --workspace --lib)"
  cargo test --workspace --lib --locked

  echo ""
  echo "All --quick checks passed."
  exit 0
fi

step "[1/9] Formatting check (cargo fmt)"
cargo fmt --all -- --check

step "[2/9] Workspace tests (CI: rust-test)"
cargo test --workspace --verbose --locked

step "[3/9] Deterministic replay parity suite (CI: rust-test)"
cargo test -p xelma-replay --locked -- --nocapture

step "[4/9] Emergency claims-only drill test (CI: rust-test)"
cargo test --package xelma-contract --lib tests::drill --locked -- --nocapture

step "[5/9] Adversarial CI-critical scenarios (CI: rust-test)"
cargo test --package xelma-contract --lib test_critical_ --locked -- --nocapture

step "[6/9] Settlement math golden vectors (CI: rust-test)"
cargo test --package xelma-contract --lib tests::settlement_math_vectors:: --locked -- --nocapture

step "[7/9] Cost/gas regression benchmarks (CI: rust-test)"
cargo test --package xelma-contract cost_benchmarks --locked -- --nocapture

step "[8/9] Clippy lints (CI: rust-test)"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "[9/9] Contract WASM build & size gate (CI: contract-build, wasm-size-gate)"
cargo rustc \
  --manifest-path=contracts/Cargo.toml \
  --crate-type=cdylib \
  --target=wasm32v1-none \
  --release \
  --locked

WASM_PATH="target/wasm32v1-none/release/xelma_contract.wasm"
if [[ ! -f "$WASM_PATH" ]]; then
  echo "ERROR: WASM artifact not found at $WASM_PATH" >&2
  exit 1
fi
ls -lh "$WASM_PATH"

bash scripts/check_wasm_size.sh "$WASM_PATH"

echo ""
echo "All CI mirror checks passed."
