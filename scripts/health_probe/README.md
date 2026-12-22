# Health Probe Scorecard

> **Issue #303** — Protocol health probe with OK/WARN/CRIT exit codes for
> operator dashboards, cron jobs, and CI pipelines.

## Quick start

```bash
# Against a local e2e test instance
./scripts/health_probe/health_probe.sh CDLZFC3SYJYDZT7K67VZ...

# Against testnet
./scripts/health_probe/health_probe.sh CDLZFC3SYJYDZT7K67VZ... --network testnet

# JSON output for machine consumption
./scripts/health_probe/health_probe.sh CDLZFC3SYJYDZT7K67VZ... --json
```

## Prerequisites

- **stellar CLI** ≥ 22 (`stellar --version`)
- **jq** (any modern version)

## Arguments

| Argument              | Required | Default              | Description                          |
|-----------------------|----------|----------------------|--------------------------------------|
| `CONTRACT_ID`         | **yes**  | —                    | Stellar contract address             |
| `--network`, `-n`     | no       | `local`              | Soroban network to query             |
| `--source`, `-s`      | no       | auto-generated       | Identity alias for the source account|
| `--json`, `-j`        | no       | `false`              | Output machine-readable JSON         |
| `--help`, `-h`        | no       | —                    | Print usage help                     |

Environment variables: `NETWORK`, `SOURCE_ID` (overridden by CLI flags).

## Exit code policy

Exit codes follow Nagios conventions and map directly from the on-chain
`ProtocolHealthStatus.status_code` documented in
[`docs/STATUS_CODES.md`](../../docs/STATUS_CODES.md#get_protocol_health--protocolhealthstatus).

| Exit | Severity | `status_code`         | `health.label`    | Meaning                                                       |
|------|----------|-----------------------|-------------------|---------------------------------------------------------------|
| 0    | OK       | `0`                   | `HEALTHY`         | All subsystems nominal — oracle live, not paused.             |
| 0    | OK       | `4`                   | `NO_ACTIVE_ROUND` | No active round; oracle is live. Idle is healthy.             |
| 1    | WARN     | `2`                   | `ORACLE_STALE`    | Oracle heartbeat is stale or offline (`oracle.live == false`).|
| 1    | WARN     | `3`                   | `ROUND_STALE`     | Active round past `end_ledger`, overdue for finalize/resolve. |
| 1    | WARN     | `6`                   | `CLAIMS_ONLY`     | Protocol in `ClaimsOnly` runtime mode (round mutations blocked).|
| 2    | CRIT     | `1`                   | `PAUSED`          | Contract is emergency-paused (`FullyPaused`).                 |
| 2    | CRIT     | `5`                   | `MULTIPLE_ISSUES` | Two or more degradation conditions detected simultaneously.   |
| 3    | UNKNOWN  | —                     | —                 | CLI missing, contract unreachable, or parse failure.          |

> **Note on precedence:** Per [`docs/STATUS_CODES.md`](../../docs/STATUS_CODES.md#status-precedence),
> if `ClaimsOnly`, a stale oracle, or a stale round occur together, `status_code`
> escalates to `5` (`MULTIPLE_ISSUES`, exit `2` CRIT) so one degradation never
> masks another.

### No-round policy

`status_code = 4` (`NO_ACTIVE_ROUND`) exits **0 (OK)**. An idle protocol
with a live oracle and no pause is a normal operational state — it does not
indicate a problem. If your use case requires alerting on "no active round"
(e.g. for a live demo or hackathon), monitor the `round.active` field
(mapped from `has_active_round`) via `--json` output instead of treating the
exit code as authoritative.

### Dry-run and read-only safety

`health_probe.sh` is **always read-only**: it invokes `get_protocol_health`
with `stellar contract invoke --send=no`, which runs a Soroban RPC simulation
without submitting a transaction, mutating on-chain state, or spending fees.

- **No secrets or funded accounts required:** If `--source` is not already
  present in your local Stellar keystore, the script auto-generates an unfunded
  throwaway identity (`health-probe-<pid>`). Never pass production admin secret
  keys to the probe.
- **Offline `jq` dry-run:** To test alert filters without network access or the
  `stellar` CLI, pipe sample JSON (see [WARN-state `jq` filter examples](#warn-state-jq-filter-examples)
  below) directly into `jq`.

## JSON output schema

```json
{
  "contract_id": "CDLZ...",
  "network": "local",
  "source": "health-probe-12345",
  "paused": false,
  "oracle": {
    "live": true,
    "status_code": 0,
    "status_label": "active"
  },
  "round": {
    "active": true,
    "phase_code": 1,
    "phase_label": "betting"
  },
  "schema_version": 3,
  "ledger": {
    "sequence": 12345,
    "timestamp": 1750000000
  },
  "health": {
    "code": 0,
    "label": "HEALTHY",
    "severity": "OK"
  }
}
```

| Field                          | Type    | Description                                          |
|--------------------------------|---------|------------------------------------------------------|
| `health.code`                  | u32     | Raw `status_code` from the contract                  |
| `health.label`                 | string  | Human-readable label (HEALTHY, PAUSED, etc.)         |
| `health.severity`              | string  | OK / WARN / CRIT / UNKNOWN                           |
| `paused`                       | bool    | Contract emergency-pause state                       |
| `oracle.live`                  | bool    | Oracle heartbeat is non-stale and not offline        |
| `oracle.status_code`           | u32     | Raw oracle status: 0=active, 1=degraded, 2=offline, 3=unknown |
| `round.active`                 | bool    | Whether a round is currently active                  |
| `round.phase_code`             | u32     | 0=no_round, 1=betting, 2=running, 3=resolvable       |
| `schema_version`               | u32     | On-chain storage schema version                      |
| `ledger.sequence`              | u32     | Ledger at which this snapshot was taken              |
| `ledger.timestamp`             | u64     | Unix timestamp of the ledger                         |

## WARN-state `jq` filter examples

All filters below work on both single-object output from `health_probe.sh --json`
and newline-delimited JSON logs (such as `/var/log/xelma/health.ndjson`). See
[`docs/STATUS_CODES.md`](../../docs/STATUS_CODES.md#get_protocol_health--protocolhealthstatus)
for full status-code definitions and precedence rules.

> **Important:** `health_probe.sh` exits `1` on `WARN` and `2` on `CRIT`. In
> scripts using `set -e` / `pipefail`, guard the probe invocation (e.g.
> `JSON=$(./scripts/health_probe/health_probe.sh "$CONTRACT_ID" --json) || true`)
> before piping into `jq`.

### 1. Match any `WARN` state (`ORACLE_STALE`, `ROUND_STALE`, `CLAIMS_ONLY`)

```bash
JSON=$(./scripts/health_probe/health_probe.sh "$CONTRACT_ID" --network testnet --json) || true
echo "$JSON" | jq 'select(.health.severity == "WARN") | {
  contract_id,
  ledger: .ledger.sequence,
  code: .health.code,
  label: .health.label,
  oracle: .oracle.status_label,
  round_phase: .round.phase_label
}'
```

### 2. Filter for `ClaimsOnly` mode (`health.code == 6`)

`ClaimsOnly` does **not** set `.paused` to `true` (`.paused` is `true` only in
`FullyPaused`). Match on `.health.code == 6` or `.health.label == "CLAIMS_ONLY"`:

```bash
# Print a concise incident summary when the protocol is in ClaimsOnly mode
echo "$JSON" | jq 'select(.health.code == 6 or .health.label == "CLAIMS_ONLY") | {
  contract_id,
  ledger: .ledger.sequence,
  paused,
  health,
  round
}'

# Exit 0 if ClaimsOnly, exit 1 otherwise (useful in shell conditionals)
echo "$JSON" | jq -e '.health.code == 6' >/dev/null && echo "WARN: protocol is in ClaimsOnly mode"
```

### 3. Filter for overdue finalize / stale round (`health.code == 3`, `ROUND_STALE`)

A round past `end_ledger` awaiting oracle resolution/finalization reports
`round.active == true`, `round.phase_code == 3`, and `round.phase_label == "resolvable"`.

```bash
# Standalone ROUND_STALE warning (status_code 3)
echo "$JSON" | jq 'select(.health.code == 3) | {
  contract_id,
  ledger: .ledger.sequence,
  health,
  round
}'

# Any overdue finalize — matches both standalone ROUND_STALE (WARN) and
# MULTIPLE_ISSUES (CRIT) when a round is stuck in the resolvable phase
echo "$JSON" | jq 'select(.round.active and .round.phase_code == 3) | {
  contract_id,
  ledger: .ledger.sequence,
  severity: .health.severity,
  label: .health.label,
  phase: .round.phase_label
}'
```

### 4. Filter for stale / offline oracle (`health.code == 2`, `ORACLE_STALE`)

```bash
echo "$JSON" | jq 'select(.health.code == 2 or (.oracle.live | not)) | {
  contract_id,
  ledger: .ledger.sequence,
  health,
  oracle
}'
```

### 5. Scan a cron NDJSON log for `WARN` events

```bash
jq -c 'select(.health.severity == "WARN") | {
  ts: .ledger.timestamp,
  ledger: .ledger.sequence,
  code: .health.code,
  label: .health.label
}' /var/log/xelma/health.ndjson
```

### 6. Offline dry-run with sample WARN JSON

Verify `jq` filters locally without calling `stellar` or hitting an RPC node:

```bash
# Sample ClaimsOnly (WARN, code 6)
printf '%s\n' \
  '{"contract_id":"CDLZFC3SYJYDZT7K67VZ000000000000000000000000000000000000","network":"testnet","source":"health-probe-dryrun","paused":false,"oracle":{"live":true,"status_code":0,"status_label":"active"},"round":{"active":true,"phase_code":1,"phase_label":"betting"},"schema_version":3,"ledger":{"sequence":12345,"timestamp":1750000000},"health":{"code":6,"label":"CLAIMS_ONLY","severity":"WARN"}}' \
  | jq 'select(.health.code == 6) | {label: .health.label, paused, ledger: .ledger.sequence}'

# Sample overdue finalize / ROUND_STALE (WARN, code 3)
printf '%s\n' \
  '{"contract_id":"CDLZFC3SYJYDZT7K67VZ000000000000000000000000000000000000","network":"testnet","source":"health-probe-dryrun","paused":false,"oracle":{"live":true,"status_code":0,"status_label":"active"},"round":{"active":true,"phase_code":3,"phase_label":"resolvable"},"schema_version":3,"ledger":{"sequence":12399,"timestamp":1750000270},"health":{"code":3,"label":"ROUND_STALE","severity":"WARN"}}' \
  | jq 'select(.round.active and .round.phase_code == 3) | {label: .health.label, phase: .round.phase_label, ledger: .ledger.sequence}'
```

## Integration examples

### Cron-based heartbeat

```bash
#!/usr/bin/env bash
# /etc/cron.d/xelma-health — runs every minute
CONTRACT_ID="CDLZFC3SYJYDZT7K67VZ..."
/opt/xelma/scripts/health_probe/health_probe.sh "$CONTRACT_ID" --network mainnet --json \
  | tee /var/log/xelma/health.ndjson
```

### Prometheus textfile collector

```bash
#!/usr/bin/env bash
# Writes to /var/lib/prometheus/node-exporter/xelma_health.prom
CONTRACT_ID="${1:?}"
OUTFILE="${2:-/var/lib/prometheus/node-exporter/xelma_health.prom}"

JSON=$(scripts/health_probe/health_probe.sh "$CONTRACT_ID" --json 2>/dev/null) || true
if [[ -z "$JSON" ]]; then
  echo "xelma_health_up 0" > "$OUTFILE"
  exit 0
fi

echo "xelma_health_up 1" > "$OUTFILE"
echo "xelma_health_code $(echo "$JSON" | jq '.health.code')" >> "$OUTFILE"
echo "xelma_health_oracle_live $(echo "$JSON" | jq '.oracle.live | if . then 1 else 0 end')" >> "$OUTFILE"
echo "xelma_health_has_active_round $(echo "$JSON" | jq '.round.active | if . then 1 else 0 end')" >> "$OUTFILE"
echo "xelma_health_ledger_sequence $(echo "$JSON" | jq '.ledger.sequence')" >> "$OUTFILE"
```

### CI smoke gate

```yaml
# .github/workflows/ci.yml (excerpt)
- name: Deploy & probe health
  run: |
    bash scripts/e2e_smoke.sh &
    SMOKE_PID=$!
    # ... run other tests in parallel ...
    wait $SMOKE_PID

- name: Health probe
  run: |
    # CONTRACT_ID is printed by the deploy step; capture it from the log
    CONTRACT_ID=$(grep -oP 'Contract ID: \K.*' <(bash scripts/e2e_smoke.sh))
    scripts/health_probe/health_probe.sh "$CONTRACT_ID" --network local
```

### Sample alert rules (Prometheus / Alertmanager)

```yaml
groups:
  - name: xelma
    rules:
      - alert: XelmaContractPaused
        expr: xelma_health_code == 1
        for: 1m
        labels:
          severity: critical
        annotations:
          summary: "Xelma contract {{ $labels.instance }} is paused"
          description: "Contract emergency-pause is active. Mutations are blocked."

      - alert: XelmaMultipleIssues
        expr: xelma_health_code == 5
        for: 1m
        labels:
          severity: critical
        annotations:
          summary: "Xelma contract {{ $labels.instance }} has multiple issues"

      - alert: XelmaOracleStale
        expr: xelma_health_code == 2
        for: 5m
        labels:
          severity: warning
        annotations:
          summary: "Xelma oracle heartbeat is stale for {{ $labels.instance }}"
          description: "Oracle has not reported a heartbeat within the configured threshold."

      - alert: XelmaRoundStale
        expr: xelma_health_code == 3
        for: 10m
        labels:
          severity: warning
        annotations:
          summary: "Xelma round is stale for {{ $labels.instance }}"
          description: "Round has passed its end-ledger but has not been resolved."

      - alert: XelmaHealthProbeDown
        expr: xelma_health_up == 0
        for: 2m
        labels:
          severity: critical
        annotations:
          summary: "Xelma health probe failed for {{ $labels.instance }}"
```

## Related

- [`contracts/src/admin.rs`](../../contracts/src/admin.rs) — `get_protocol_health()` implementation
- [`contracts/src/types.rs`](../../contracts/src/types.rs) — `ProtocolHealthStatus` struct definition
- [`docs/STATUS_CODES.md`](../../docs/STATUS_CODES.md) — Canonical status code reference
- [`docs/DEPLOYMENT_RUNBOOK.md`](../../docs/DEPLOYMENT_RUNBOOK.md) — Deployment & monitoring signals
- [`docs/ORACLE_OPERATOR_RUNBOOK.md`](../../docs/ORACLE_OPERATOR_RUNBOOK.md) — Oracle heartbeat management
