#!/usr/bin/env bash
#
# e2e_smoke.sh — Local Soroban RPC smoke test for the full round lifecycle.
#
# Unit tests under contracts/src/tests/ exercise contract logic in-process via
# `soroban_sdk::testutils` and never touch a real RPC, transaction signing, or
# wasm-validation path. This script deploys the *actual compiled WASM* to a
# real local Soroban network and drives one full round, asserting balances and
# on-chain events at each step. It exists to catch deploy/auth/RPC-integration
# failures that in-memory unit tests cannot see (see issue #247) — e.g. it
# caught that `wasm32-unknown-unknown` builds on modern Rust toolchains enable
# wasm `reference-types` by default, producing a WASM module the Soroban host
# rejects at deploy time (see COMPATIBILITY note in contracts build config / CI
# for the fix: build with the `wasm32v1-none` target instead).
#
# Two round paths are available (issue #960):
#
#   MODE=updown (default)
#     initialize -> mint_initial -> create_round(mode 0) -> place_bet
#     -> resolve_round -> claim_winnings
#
#   MODE=precision
#     initialize -> mint_initial (alice, bob) -> create_round(mode 1)
#     -> alice: place_precision_prediction  (direct path)
#     -> bob:   commit_prediction           (sealed sha256 commitment)
#     -> [bet window closes]
#     -> bob:   reveal_prediction           (reveal-only window)
#     -> resolve_round -> alice: claim_winnings
#
#     The commitment is computed off-chain exactly as the contract verifies it:
#     sha256(ScVal::U128(price).to_xdr() || ScVal::Bytes(salt).to_xdr()), so a
#     drift in XDR encoding, auth for multi-party precision flows, or the
#     commit/reveal window boundaries against real ledger close times all fail
#     here instead of in production.
#
# Usage:
#   ./scripts/e2e_smoke.sh
#   MODE=precision ./scripts/e2e_smoke.sh
#
# Environment variables:
#   MODE                 `updown` (default) or `precision`.
#   WASM_PATH            Path to the compiled contract WASM to deploy.
#                         Default: target/wasm32v1-none/release/xelma_contract.wasm
#                         Built automatically with `stellar contract build` if
#                         it doesn't already exist. Must be a `wasm32v1-none`
#                         artifact unless ALLOW_NON_V1_WASM=1.
#   ALLOW_NON_V1_WASM     If "1", skip the wasm32v1-none artifact path check.
#   SKIP_NETWORK_START    If "1", assume a `local` network container is
#                         already running instead of starting/stopping one.
#                         Useful for iterating locally without repeatedly
#                         paying container-startup cost.
#   KEEP_NETWORK          If "1", leave the local network container running
#                         after the script exits (implies no `container stop`).
#
# Prerequisites: stellar CLI (>=22, with `stellar container` support), Docker
# (running), jq, and either xxd or perl (precision mode, to hash the commit
# preimage).
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

MODE="${MODE:-updown}"
WASM_PATH="${WASM_PATH:-"$REPO_ROOT/target/wasm32v1-none/release/xelma_contract.wasm"}"
ALLOW_NON_V1_WASM="${ALLOW_NON_V1_WASM:-0}"
SKIP_NETWORK_START="${SKIP_NETWORK_START:-0}"
KEEP_NETWORK="${KEEP_NETWORK:-0}"
NETWORK="local"

RUN_ID="$$"
ADMIN_ID="e2e-admin-$RUN_ID"
ORACLE_ID="e2e-oracle-$RUN_ID"
USER_ID="e2e-user-$RUN_ID"
# Second participant, only created in precision mode.
USER2_ID="e2e-user2-$RUN_ID"

START_PRICE=15000000    # 1.5 (7 decimals), arbitrary

# UpDown mode
RESOLVE_PRICE=16500000  # price goes up -> the "Up" bet below must win
BET_AMOUNT=500000000

# Precision mode: alice predicts the exact settlement price and must win;
# bob's committed/revealed guess is further away and must lose.
PRECISION_RESOLVE_PRICE=15500000  # 1.55
ALICE_PREDICTED_PRICE=15500000    # exact match -> closest
BOB_PREDICTED_PRICE=14000000      # 1.40, further away
ALICE_STAKE=500000000             # 500 vXLM
BOB_STAKE=300000000               # 300 vXLM

WORK_DIR="$(mktemp -d)"
CREATED_IDS=()

step() { echo ""; echo "=== $* ==="; }

# Print a failure loudly; also emit a GitHub Actions error annotation in CI.
die() {
  local msg="$*"
  echo "ERROR: $msg" >&2
  if [[ "${GITHUB_ACTIONS:-}" == "true" ]]; then
    echo "::error title=e2e smoke ($MODE)::$msg" >&2
  fi
  exit 1
}

cleanup() {
  local exit_code=$?
  if [[ $exit_code -ne 0 ]]; then
    echo ""
    echo "❌ e2e smoke test FAILED (mode=$MODE, exit $exit_code)."
    if [[ "$SKIP_NETWORK_START" != "1" ]] && command -v docker >/dev/null 2>&1; then
      echo "--- recent local network container logs ---"
      # `stellar container logs` follows indefinitely like `docker logs -f`
      # with no bounded/non-follow flag, so it can never be used here.
      docker logs --tail 100 stellar-"$NETWORK" 2>&1 || true
    fi
  fi

  # Background invocations (precision mode) must not outlive the script.
  local pids
  pids="$(jobs -p 2>/dev/null || true)"
  if [[ -n "$pids" ]]; then
    # shellcheck disable=SC2086
    kill $pids >/dev/null 2>&1 || true
  fi

  for id in "${CREATED_IDS[@]+"${CREATED_IDS[@]}"}"; do
    stellar keys rm "$id" --force >/dev/null 2>&1 || true
  done
  rm -rf "$WORK_DIR"

  if [[ "$SKIP_NETWORK_START" != "1" && "$KEEP_NETWORK" != "1" ]]; then
    echo "Stopping local network container..."
    stellar container stop "$NETWORK" >/dev/null 2>&1 || true
  fi

  exit $exit_code
}
trap cleanup EXIT

sha256_hex() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum | cut -d' ' -f1
  else
    shasum -a 256 | cut -d' ' -f1
  fi
}

hex_to_bin() {
  if command -v xxd >/dev/null 2>&1; then
    xxd -r -p
  else
    perl -ne 'chomp; print pack("H*", $_)'
  fi
}

# Explain a failed contract invocation in terms of its most likely cause so
# auth / deploy / window regressions are obvious from the CI log alone.
explain_invoke_failure() {
  local fn="$1" source="$2" status="$3" out="$4"
  local hint="see output above"
  local code
  code="$(sed -n 's/.*Error(Contract, #\([0-9][0-9]*\)).*/\1/p' <<<"$out" | head -n1 || true)"

  if grep -qiE 'Error\(Auth|InvalidAction|require_auth|not authorized|signature' <<<"$out"; then
    hint="AUTHORIZATION failure — '$source' could not authorize '$fn' over real RPC"
  elif grep -qiE 'reference-types|Error\(WasmVm|wasm validation' <<<"$out"; then
    hint="WASM validation failure — is WASM_PATH a wasm32v1-none build?"
  elif grep -qiE 'Budget|ExceededLimit|resource limit' <<<"$out"; then
    hint="resource budget exceeded on the local network"
  elif [[ -n "$code" ]]; then
    case "$code" in
      8)   hint="contract error #8 RoundEnded — bet window already closed (ledger timing)" ;;
      10)  hint="contract error #10 AlreadyBet" ;;
      15)  hint="contract error #15 WrongModeForPrediction — round is not in the expected mode" ;;
      18)  hint="contract error #18 StaleOracleData" ;;
      19)  hint="contract error #19 InvalidOracleRound — payload round_id != round start_ledger" ;;
      24)  hint="contract error #24 FutureOracleData — oracle timestamp ahead of ledger time" ;;
      45)  hint="contract error #45 CommitmentNotFound" ;;
      47)  hint="contract error #47 InvalidRevealWindow — reveal must land in [bet_end_ledger, end_ledger)" ;;
      48)  hint="contract error #48 HashMismatch — off-chain commit hash encoding drifted from the contract" ;;
      64)  hint="contract error #64 InvalidSalt — salt failed the entropy check" ;;
      102) hint="contract error #102 BettingClosed — inside the close buffer" ;;
      *)   hint="contract error #$code (see contracts/src/errors.rs)" ;;
    esac
  fi

  {
    echo "--- '$fn' (source: $source) failed with exit $status ---"
    printf '%s\n' "$out"
    echo "---"
  } >&2
  die "$fn failed: $hint"
}

invoke() {
  local source="$1"
  shift
  local fn="$1"
  local out status=0
  # Event log lines (the "📅 ... Event: ..." lines) are written to stderr;
  # only the decoded return value goes to stdout. Merge both here so event
  # assertions on the captured output work.
  out="$(stellar contract invoke --id "$CONTRACT_ID" --source "$source" --network "$NETWORK" -- "$@" 2>&1)" || status=$?
  if [[ $status -ne 0 ]]; then
    explain_invoke_failure "$fn" "$source" "$status" "$out"
  fi
  printf '%s\n' "$out"
}

read_only() {
  local source="$1"
  shift
  local fn="$1"
  local out status=0
  out="$(stellar contract invoke --id "$CONTRACT_ID" --source "$source" --network "$NETWORK" --send=no -- "$@" 2>"$WORK_DIR/read_only.err")" || status=$?
  if [[ $status -ne 0 ]]; then
    explain_invoke_failure "$fn" "$source" "$status" "$(cat "$WORK_DIR/read_only.err")"
  fi
  printf '%s\n' "$out"
}

# assert_event <output> <needle> <description>
assert_event() {
  if ! grep -qF -- "$2" <<<"$1"; then
    die "expected $3 event ($2) not found"
  fi
  echo "  ✓ $3 event"
}

current_ledger() {
  # Tolerate a transient RPC blip; the caller's poll loop retries.
  { stellar ledger latest --network "$NETWORK" 2>/dev/null || true; } | sed -n 's/^Sequence: //p'
}

# wait_for_ledger <target> [poll_seconds]
wait_for_ledger() {
  local target="$1" poll="${2:-2}"
  CURRENT_LEDGER=""
  for _ in $(seq 1 120); do
    CURRENT_LEDGER="$(current_ledger)"
    echo "  current ledger: $CURRENT_LEDGER (waiting for $target)"
    if [[ -n "$CURRENT_LEDGER" && "$CURRENT_LEDGER" -ge "$target" ]]; then
      return 0
    fi
    sleep "$poll"
  done
  die "timed out waiting for ledger to reach $target (last seen: ${CURRENT_LEDGER:-none})"
}

new_identity() {
  local id="$1"
  CREATED_IDS+=("$id")
  stellar keys generate "$id" --network "$NETWORK" --fund --overwrite
}

# resolve_with_oracle <price> <round_start_ledger>
resolve_with_oracle() {
  local price="$1" round_id="$2"
  # Timestamp uses a small backdate margin: the RPC's simulated "current time"
  # reflects the last *closed* ledger, which can lag a locally-read wall clock
  # by a second or two on a fast-closing local network, otherwise tripping the
  # contract's "future oracle data" rejection.
  local oracle_ts=$(( $(date +%s) - 10 ))
  local payload
  payload=$(jq -nc \
    --arg price "$price" \
    --argjson timestamp "$oracle_ts" \
    --argjson round_id "$round_id" \
    --arg network_id "$NETWORK_ID_HEX" \
    --arg contract_addr "$CONTRACT_ID" \
    '{price: $price, timestamp: $timestamp, round_id: $round_id, nonce: 1, network_id: $network_id, contract_addr: $contract_addr, confidence: null}')
  echo "oracle payload: $payload" >&2
  invoke "$ORACLE_ID" resolve_round --payload "$payload"
}

# 32 random bytes as hex, re-drawn if it would fail the contract's
# `salt_has_minimum_entropy` check (all-zero or a single repeated byte).
random_salt_hex() {
  local salt repeated
  while :; do
    salt="$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')"
    repeated="$(printf "${salt:0:2}%.0s" $(seq 1 32))"
    if [[ ${#salt} -eq 64 && "$salt" != "$repeated" ]]; then
      printf '%s' "$salt"
      return 0
    fi
  done
}

# commit_hash_hex <price:u128> <salt:hex32>
#
# Mirrors `reveal_prediction`:
#   sha256(predicted_price.to_xdr() || salt.to_xdr())
# where
#   ScVal::U128  XDR = type(u32 = 9)  || hi(u64) || lo(u64)
#   ScVal::Bytes XDR = type(u32 = 13) || len(u32 = 32) || 32 bytes (no padding)
# Prices are bounded to 99_999_999 by the contract, so `hi` is always zero.
commit_hash_hex() {
  local price="$1" salt="$2"
  if ! [[ "$price" =~ ^[0-9]+$ ]] || [[ "$price" -gt 99999999 ]]; then
    die "commit_hash_hex: price out of range: $price"
  fi
  if ! [[ "$salt" =~ ^[0-9a-f]{64}$ ]]; then
    die "commit_hash_hex: salt must be 32 bytes of lowercase hex"
  fi
  printf '%08x%016x%016x%08x%08x%s' 9 0 "$price" 13 32 "$salt" | hex_to_bin | sha256_hex
}

# ── 0. Preflight ─────────────────────────────────────────────────────────
step "Preflight (mode=$MODE)"
case "$MODE" in
  updown|precision) ;;
  *) die "unknown MODE '$MODE' (expected 'updown' or 'precision')" ;;
esac
command -v stellar >/dev/null 2>&1 || die "stellar CLI not found in PATH"
command -v jq >/dev/null 2>&1 || die "jq not found in PATH"
if [[ "$MODE" == "precision" ]] && ! command -v xxd >/dev/null 2>&1 && ! command -v perl >/dev/null 2>&1; then
  die "precision mode needs xxd or perl to hash the commit preimage"
fi

if [[ "$ALLOW_NON_V1_WASM" != "1" && "$WASM_PATH" != *"/wasm32v1-none/"* ]]; then
  die "WASM_PATH must be a wasm32v1-none artifact (got $WASM_PATH); wasm32-unknown-unknown builds are rejected by the Soroban host. Set ALLOW_NON_V1_WASM=1 to override."
fi

if [[ ! -f "$WASM_PATH" ]]; then
  echo "WASM not found at $WASM_PATH — building with 'stellar contract build'..."
  (cd "$REPO_ROOT/contracts" && stellar contract build --package xelma-contract)
  [[ -f "$WASM_PATH" ]] || die "build did not produce $WASM_PATH"
fi
echo "Using WASM: $WASM_PATH ($(wc -c < "$WASM_PATH") bytes)"

# ── 1. Start local network ───────────────────────────────────────────────
if [[ "$SKIP_NETWORK_START" != "1" ]]; then
  step "Starting local Soroban network container"
  stellar container start "$NETWORK"
fi

step "Waiting for RPC health"
# The container's RPC port goes through a rough startup sequence (connection
# reset -> 502 -> "data stores are not initialized" -> healthy) and can even
# report a single spurious "Healthy" in the middle of that window before
# settling down, which is enough to break the very next real request
# (funding/deploy). A fixed warm-up delay plus several *consecutive*
# successful checks avoids racing that transient window.
sleep 15
CONSECUTIVE_OK=0
NETWORK_READY=0
for _ in $(seq 1 60); do
  if stellar network health --network "$NETWORK" >/dev/null 2>&1; then
    CONSECUTIVE_OK=$((CONSECUTIVE_OK + 1))
  else
    CONSECUTIVE_OK=0
  fi
  if [[ "$CONSECUTIVE_OK" -ge 3 ]]; then
    NETWORK_READY=1
    break
  fi
  sleep 2
done
[[ "$NETWORK_READY" == "1" ]] || die "local network did not become healthy in time"
echo "Network healthy."

# ── 2. Identities ────────────────────────────────────────────────────────
step "Generating and funding identities"
new_identity "$ADMIN_ID"
new_identity "$ORACLE_ID"
new_identity "$USER_ID"
if [[ "$MODE" == "precision" ]]; then
  new_identity "$USER2_ID"
fi

ADMIN_ADDR="$(stellar keys address "$ADMIN_ID")"
ORACLE_ADDR="$(stellar keys address "$ORACLE_ID")"
USER_ADDR="$(stellar keys address "$USER_ID")"
echo "admin=$ADMIN_ADDR"
echo "oracle=$ORACLE_ADDR"
echo "user=$USER_ADDR"
if [[ "$MODE" == "precision" ]]; then
  USER2_ADDR="$(stellar keys address "$USER2_ID")"
  echo "user2=$USER2_ADDR"
fi

NETWORK_PASSPHRASE="$(stellar network ls --long | awk -v RS='' '/Name: local/' | sed -n 's/^Network passphrase: //p')"
[[ -n "$NETWORK_PASSPHRASE" ]] || die "could not resolve passphrase for network '$NETWORK'"
NETWORK_ID_HEX="$(printf '%s' "$NETWORK_PASSPHRASE" | sha256_hex)"
echo "network passphrase: $NETWORK_PASSPHRASE"
echo "network_id (sha256): $NETWORK_ID_HEX"

# ── 3. Deploy ────────────────────────────────────────────────────────────
step "Deploying contract"
# The container reports RPC health before its soroban network resource-config
# upgrade has necessarily finished applying, which can make this first
# on-chain write fail with a transient `Budget/ExceededLimit` error. Retry
# this specific step a few times rather than chasing longer fixed sleeps.
CONTRACT_ID=""
DEPLOY_LOG="$WORK_DIR/deploy.log"
for attempt in $(seq 1 5); do
  if CONTRACT_ID="$(stellar contract deploy --wasm "$WASM_PATH" --source "$ADMIN_ID" --network "$NETWORK" -- 2>"$DEPLOY_LOG" | tail -n1)" \
      && [[ "$CONTRACT_ID" =~ ^C[A-Z0-9]{55}$ ]]; then
    break
  fi
  echo "Deploy attempt $attempt failed (got: '$CONTRACT_ID'), retrying in 5s..."
  tail -n 5 "$DEPLOY_LOG" 2>/dev/null | sed 's/^/  | /' || true
  CONTRACT_ID=""
  sleep 5
done
if [[ -z "$CONTRACT_ID" ]]; then
  echo "--- last deploy error ---" >&2
  cat "$DEPLOY_LOG" >&2 2>/dev/null || true
  if grep -qiE 'reference-types|wasm' "$DEPLOY_LOG" 2>/dev/null; then
    die "contract deploy rejected the WASM — is it a wasm32v1-none build?"
  fi
  die "could not deploy contract after retries"
fi
echo "Contract ID: $CONTRACT_ID"

# ── 4. initialize ────────────────────────────────────────────────────────
step "initialize"
invoke "$ADMIN_ID" initialize --admin "$ADMIN_ADDR" --oracle "$ORACLE_ADDR"

# mint_and_check <identity> <address> -> prints the post-mint balance
mint_and_check() {
  local id="$1" addr="$2" out bal
  out="$(invoke "$id" mint_initial --user "$addr")"
  printf '%s\n' "$out" >&2
  grep -qF -- '"symbol":"mint"' <<<"$out" || die "expected mint event not found for $id"
  bal="$(read_only "$id" balance --user "$addr" | tr -d '"')"
  [[ "$bal" -gt 0 ]] || die "expected positive balance after mint_initial for $id (got $bal)"
  printf '%s' "$bal"
}

# ── UpDown: create_round(0) -> place_bet -> resolve -> claim ─────────────
run_updown() {
  step "mint_initial"
  BALANCE_AFTER_MINT="$(mint_and_check "$USER_ID" "$USER_ADDR")"
  echo "balance after mint: $BALANCE_AFTER_MINT"

  step "create_round (mode 0 = UpDown)"
  invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 0

  ROUND_JSON="$(read_only "$ADMIN_ID" get_active_round)"
  echo "active round: $ROUND_JSON"
  ROUND_START_LEDGER="$(echo "$ROUND_JSON" | jq -r '.start_ledger')"
  ROUND_END_LEDGER="$(echo "$ROUND_JSON" | jq -r '.end_ledger')"
  if [[ -z "$ROUND_START_LEDGER" || "$ROUND_START_LEDGER" == "null" ]]; then
    die "no active round found after create_round"
  fi
  echo "round start_ledger=$ROUND_START_LEDGER end_ledger=$ROUND_END_LEDGER"

  step "place_bet"
  BET_OUT="$(invoke "$USER_ID" place_bet --user "$USER_ADDR" --amount "$BET_AMOUNT" --side Up)"
  echo "$BET_OUT"
  assert_event "$BET_OUT" '"symbol":"bet"' "bet"

  step "Waiting for round to reach end_ledger=$ROUND_END_LEDGER"
  wait_for_ledger "$ROUND_END_LEDGER" 2

  step "resolve_round"
  RESOLVE_OUT="$(resolve_with_oracle "$RESOLVE_PRICE" "$ROUND_START_LEDGER")"
  echo "$RESOLVE_OUT"
  assert_event "$RESOLVE_OUT" '"round"},{"symbol":"summary"' "canonical (round, summary)"
  assert_event "$RESOLVE_OUT" '"round"},{"symbol":"resolved"' "(round, resolved)"

  step "claim_winnings"
  PENDING="$(read_only "$USER_ID" get_pending_winnings --user "$USER_ADDR" | tr -d '"')"
  echo "pending winnings: $PENDING"
  [[ "$PENDING" -gt 0 ]] || die "expected positive pending winnings for the winning Up bet"

  CLAIM_OUT="$(invoke "$USER_ID" claim_winnings --user "$USER_ADDR")"
  echo "$CLAIM_OUT"
  assert_event "$CLAIM_OUT" '"claim"},{"symbol":"winnings"' "(claim, winnings)"

  FINAL_BALANCE="$(read_only "$USER_ID" balance --user "$USER_ADDR" | tr -d '"')"
  echo "final balance: $FINAL_BALANCE"
  if [[ "$FINAL_BALANCE" -lt "$BALANCE_AFTER_MINT" ]]; then
    die "final balance ($FINAL_BALANCE) is lower than post-mint balance ($BALANCE_AFTER_MINT) after a winning claim"
  fi

  step "SUCCESS"
  echo "UpDown lifecycle (initialize -> mint -> create_round -> place_bet -> resolve_round -> claim_winnings)"
  echo "completed against a real local Soroban RPC. Contract ID: $CONTRACT_ID"
}

# ── Precision: direct prediction + commit/reveal -> resolve -> claim ─────
run_precision() {
  local alice_id="$USER_ID" alice_addr="$USER_ADDR"
  local bob_id="$USER2_ID" bob_addr="$USER2_ADDR"

  step "mint_initial (alice, bob)"
  local alice_minted bob_minted
  alice_minted="$(mint_and_check "$alice_id" "$alice_addr")"
  bob_minted="$(mint_and_check "$bob_id" "$bob_addr")"
  echo "alice balance after mint: $alice_minted"
  echo "bob balance after mint:   $bob_minted"

  # Everything bob needs is prepared *before* the round opens: the default
  # bet window is only a handful of ledgers, so nothing slow may sit between
  # create_round and the two submissions.
  step "Preparing bob's sealed commitment"
  local salt commit_hash
  salt="$(random_salt_hex)"
  commit_hash="$(commit_hash_hex "$BOB_PREDICTED_PRICE" "$salt")"
  [[ "$commit_hash" =~ ^[0-9a-f]{64}$ ]] || die "failed to compute commit hash (got '$commit_hash')"
  echo "bob predicted_price=$BOB_PREDICTED_PRICE"
  echo "bob salt=$salt"
  echo "bob commitment=sha256(xdr(u128) || xdr(bytes32))=$commit_hash"

  step "create_round (mode 1 = Precision)"
  invoke "$ADMIN_ID" create_round --start_price "$START_PRICE" --mode 1

  # Submit both positions concurrently (distinct source accounts, so no
  # sequence-number contention) to stay well inside the bet window.
  step "alice: place_precision_prediction  |  bob: commit_prediction"
  local alice_out="$WORK_DIR/alice_predict.out" bob_out="$WORK_DIR/bob_commit.out"
  invoke "$alice_id" place_precision_prediction \
    --user "$alice_addr" \
    --amount "$ALICE_STAKE" \
    --predicted_price "$ALICE_PREDICTED_PRICE" >"$alice_out" &
  local alice_pid=$!
  invoke "$bob_id" commit_prediction \
    --user "$bob_addr" \
    --hash "$commit_hash" \
    --amount "$BOB_STAKE" >"$bob_out" &
  local bob_pid=$!

  local alice_status=0 bob_status=0
  wait "$alice_pid" || alice_status=$?
  wait "$bob_pid" || bob_status=$?
  cat "$alice_out" "$bob_out"
  [[ $alice_status -eq 0 ]] || die "place_precision_prediction (alice) failed"
  [[ $bob_status -eq 0 ]] || die "commit_prediction (bob) failed"
  assert_event "$(cat "$alice_out")" '"predict"},{"symbol":"price"' "(predict, price)"
  assert_event "$(cat "$bob_out")" '"commit"},{"symbol":"predict"' "(commit, predict)"

  local round_json round_mode round_start bet_end round_end
  round_json="$(read_only "$ADMIN_ID" get_active_round)"
  echo "active round: $round_json"
  round_mode="$(echo "$round_json" | jq -r '.mode')"
  round_start="$(echo "$round_json" | jq -r '.start_ledger')"
  bet_end="$(echo "$round_json" | jq -r '.bet_end_ledger')"
  round_end="$(echo "$round_json" | jq -r '.end_ledger')"
  [[ "$round_mode" == "Precision" ]] || die "expected Precision round, got mode=$round_mode"
  for v in "$round_start" "$bet_end" "$round_end"; do
    [[ "$v" =~ ^[0-9]+$ ]] || die "malformed round ledgers in get_active_round: $round_json"
  done
  echo "round start_ledger=$round_start bet_end_ledger=$bet_end end_ledger=$round_end"

  step "Checking positions before reveal"
  local alice_pred alice_pred_price bob_pred
  alice_pred="$(read_only "$alice_id" get_user_precision_prediction --user "$alice_addr")"
  alice_pred_price="$(jq -r '.predicted_price // empty' <<<"$alice_pred" 2>/dev/null || true)"
  [[ "$alice_pred_price" == "$ALICE_PREDICTED_PRICE" ]] \
    || die "alice's stored prediction mismatch: $alice_pred"
  echo "  ✓ alice prediction stored ($alice_pred_price)"
  bob_pred="$(read_only "$bob_id" get_user_precision_prediction --user "$bob_addr")"
  [[ -z "$bob_pred" || "$bob_pred" == "null" ]] \
    || die "bob's sealed commitment must not expose a prediction before reveal, got: $bob_pred"
  echo "  ✓ bob prediction sealed until reveal"

  # Reveal is accepted only in [bet_end_ledger, end_ledger).
  step "Waiting for reveal window [$bet_end, $round_end)"
  wait_for_ledger "$bet_end" 1
  if [[ "$CURRENT_LEDGER" -ge "$round_end" ]]; then
    die "missed the reveal window: ledger $CURRENT_LEDGER >= end_ledger $round_end"
  fi

  step "bob: reveal_prediction"
  local reveal_out
  reveal_out="$(invoke "$bob_id" reveal_prediction \
    --user "$bob_addr" \
    --predicted_price "$BOB_PREDICTED_PRICE" \
    --salt "$salt")"
  echo "$reveal_out"
  assert_event "$reveal_out" '"reveal"},{"symbol":"predict"' "(reveal, predict)"

  local bob_pred_price
  local bob_pred_json
  bob_pred_json="$(read_only "$bob_id" get_user_precision_prediction --user "$bob_addr")"
  bob_pred_price="$(jq -r '.predicted_price // empty' <<<"$bob_pred_json" 2>/dev/null || true)"
  [[ "$bob_pred_price" == "$BOB_PREDICTED_PRICE" ]] \
    || die "bob's revealed prediction mismatch (got '$bob_pred_price')"
  echo "  ✓ bob prediction revealed ($bob_pred_price)"

  step "Waiting for round to reach end_ledger=$round_end"
  wait_for_ledger "$round_end" 2

  step "resolve_round (settles at $PRECISION_RESOLVE_PRICE)"
  local resolve_out
  resolve_out="$(resolve_with_oracle "$PRECISION_RESOLVE_PRICE" "$round_start")"
  echo "$resolve_out"
  assert_event "$resolve_out" '"round"},{"symbol":"summary"' "canonical (round, summary)"
  assert_event "$resolve_out" '"round"},{"symbol":"resolved"' "(round, resolved)"

  step "Settlement assertions"
  local alice_pending bob_pending
  alice_pending="$(read_only "$alice_id" get_pending_winnings --user "$alice_addr" | tr -d '"')"
  bob_pending="$(read_only "$bob_id" get_pending_winnings --user "$bob_addr" | tr -d '"')"
  echo "alice pending=$alice_pending  bob pending=$bob_pending"
  [[ "$alice_pending" -gt 0 ]] || die "alice (exact prediction) expected positive pending winnings"
  [[ "$bob_pending" -eq 0 ]] || die "bob (further prediction) expected no winnings, got $bob_pending"
  echo "  ✓ closest prediction wins"

  step "alice: claim_winnings"
  local before_claim claim_out final_balance
  before_claim="$(read_only "$alice_id" balance --user "$alice_addr" | tr -d '"')"
  claim_out="$(invoke "$alice_id" claim_winnings --user "$alice_addr")"
  echo "$claim_out"
  assert_event "$claim_out" '"claim"},{"symbol":"winnings"' "(claim, winnings)"

  final_balance="$(read_only "$alice_id" balance --user "$alice_addr" | tr -d '"')"
  echo "alice balance: before claim=$before_claim after claim=$final_balance"
  [[ "$final_balance" -gt "$before_claim" ]] \
    || die "alice's balance did not increase after claim ($before_claim -> $final_balance)"

  local alice_left
  alice_left="$(read_only "$alice_id" get_pending_winnings --user "$alice_addr" | tr -d '"')"
  [[ "$alice_left" -eq 0 ]] || die "pending winnings not cleared after claim (still $alice_left)"
  echo "  ✓ winnings credited and pending cleared"

  step "SUCCESS"
  echo "Precision lifecycle (initialize -> mint -> create_round(1) -> place_precision_prediction"
  echo "+ commit_prediction -> reveal_prediction -> resolve_round -> claim_winnings)"
  echo "completed against a real local Soroban RPC. Contract ID: $CONTRACT_ID"
}

case "$MODE" in
  updown) run_updown ;;
  precision) run_precision ;;
esac
