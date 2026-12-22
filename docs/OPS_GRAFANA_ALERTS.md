# Sample Grafana Alerts for Protocol Health (`health_probe.sh`)

> **Issue #1007** — Sample Grafana Unified Alerting rules for `health_probe.sh`
> WARN / CRIT / UNKNOWN exits so keepers and operators detect `ClaimsOnly`
> restrictions, `FullyPaused` emergencies, and stale oracles/rounds promptly.

> [!IMPORTANT]
> **Environment Disclaimer:** The alert definitions in
> [`scripts/health_probe/grafana-alerts.sample.yaml`](../scripts/health_probe/grafana-alerts.sample.yaml)
> are **environment-agnostic templates**. They intentionally contain **no**
> secrets, API tokens, webhook URLs, contact points, or real contract IDs.
> Before importing or provisioning into Grafana:
> 1. Replace `<PROMETHEUS_DATASOURCE_UID>` with your Prometheus datasource UID.
> 2. Attach your own Grafana notification policies and contact points (Slack,
>    PagerDuty, Opsgenie, email, etc.).
> 3. Tune evaluation intervals and `for` windows for your environment
>    (`local`, `testnet`, or `mainnet`) and keeper SLOs.

---

## Status Code & Runtime Mode Mapping

Every alert maps directly to the canonical `ProtocolHealthStatus.status_code`
and `RuntimeMode` matrix defined in [`docs/STATUS_CODES.md`](./STATUS_CODES.md)
and the Nagios-compatible exit codes of
[`scripts/health_probe/health_probe.sh`](../scripts/health_probe/health_probe.sh):

| `RuntimeMode` | `status_code` | Label | `health_probe.sh` exit | Severity | Sample Grafana Alert | PromQL Expression |
|---|:---:|---|:---:|:---:|---|---|
| `Normal` (0) | `0` | `HEALTHY` | `0` (OK) | — | *(none)* | — |
| `Normal` (0) | `4` | `NO_ACTIVE_ROUND` | `0` (OK) | — | *(none; idle is normal)* | — |
| `Normal` (0) | `7` | `ACCESS_RESTRICTED` | `3` / INFO¹ | — | *(optional info monitor)* | `xelma_health_code == 7` |
| `ClaimsOnly` (1) | `6` | `CLAIMS_ONLY` | `1` (WARN) | `warning` | `XelmaProtocolClaimsOnly` | `xelma_health_code == 6` |
| `Normal` (0) | `2` | `ORACLE_STALE` | `1` (WARN) | `warning` | `XelmaOracleStale` | `xelma_health_code == 2` |
| `Normal` (0) | `3` | `ROUND_STALE` | `1` (WARN) | `warning` | `XelmaRoundStale` | `xelma_health_code == 3` |
| *(any WARN)* | `2, 3, 6` | `ORACLE_STALE` / `ROUND_STALE` / `CLAIMS_ONLY` | `1` (WARN) | `warning` | `XelmaHealthProbeWarnExit` | `xelma_health_exit_code == 1` |
| `FullyPaused` (2) | `1` | `PAUSED` | `2` (CRIT) | `critical` | `XelmaProtocolFullyPaused` | `xelma_health_code == 1` |
| `ClaimsOnly` or `Normal` | `5` | `MULTIPLE_ISSUES` | `2` (CRIT) | `critical` | `XelmaMultipleHealthIssues` | `xelma_health_code == 5` |
| *(unreachable)* | — | `UNKNOWN` | `3` (UNKNOWN) | `critical` | `XelmaHealthProbeUnknownOrDown` | `(xelma_health_up == 0) or (xelma_health_exit_code == 3)` |

¹ `status_code = 7` (`ACCESS_RESTRICTED`) indicates allowlist mode is enabled
while all subsystems are healthy; see [`docs/STATUS_CODES.md`](./STATUS_CODES.md#health-status-codes-status_code).

### `ClaimsOnly` vs. `FullyPaused` Keeper Response

- **`ClaimsOnly` (`status_code == 6`, WARN / exit `1`)**:
  - `place_bet`, `commit_prediction`, `reveal_prediction`, `mint_initial`, and `cash_out_early` are blocked.
  - `claim_winnings`, `resolve_round`, and `cancel_round` remain **allowed**.
  - **Keeper action**: Pause betting/round-creation bots; keep settlement and claim-monitoring workers running; check if an incident drill or maintenance window is active.
  - Note: If `ClaimsOnly` coincides with a stale oracle or stale round, `get_protocol_health()` escalates to `status_code == 5` (`MULTIPLE_ISSUES`, CRIT / exit `2`).
- **`FullyPaused` (`status_code == 1`, CRIT / exit `2`)**:
  - **All** state-changing entrypoints (including `claim_winnings` and settlement) are blocked; only admin mode-control and read-only queries work.
  - **Keeper action**: Page the incident lead immediately, halt all write transactions, and follow [`docs/EMERGENCY_DRILL.md`](./EMERGENCY_DRILL.md) / [`docs/DEPLOYMENT_RUNBOOK.md`](./DEPLOYMENT_RUNBOOK.md).

---

## Exporting Metrics for Grafana / Prometheus

Run `health_probe.sh` via cron or systemd timer and write metrics for
`node_exporter`'s textfile collector:

```bash
#!/usr/bin/env bash
set -euo pipefail

CONTRACT_ID="${1:?Usage: $0 <CONTRACT_ID> [OUTFILE]}"
OUTFILE="${2:-/var/lib/prometheus/node-exporter/xelma_health.prom}"
TMPFILE="${OUTFILE}.tmp"

set +e
JSON=$(./scripts/health_probe/health_probe.sh "$CONTRACT_ID" --network "${NETWORK:-testnet}" --json 2>/dev/null)
EXIT_CODE=$?
set -e

{
  echo "xelma_health_exit_code ${EXIT_CODE}"
  if [[ -z "$JSON" ]]; then
    echo "xelma_health_up 0"
  else
    echo "xelma_health_up 1"
    echo "xelma_health_code $(echo "$JSON" | jq '.health.code')"
    echo "xelma_health_paused $(echo "$JSON" | jq '.paused | if . then 1 else 0 end')"
    echo "xelma_health_oracle_live $(echo "$JSON" | jq '.oracle.live | if . then 1 else 0 end')"
    echo "xelma_health_has_active_round $(echo "$JSON" | jq '.round.active | if . then 1 else 0 end')"
    echo "xelma_health_ledger_sequence $(echo "$JSON" | jq '.ledger.sequence')"
  fi
} > "$TMPFILE"

mv "$TMPFILE" "$OUTFILE"
```

---

## Provisioning in Grafana

Copy [`scripts/health_probe/grafana-alerts.sample.yaml`](../scripts/health_probe/grafana-alerts.sample.yaml)
into your Grafana provisioning directory (typically `/etc/grafana/provisioning/alerting/`),
replace `<PROMETHEUS_DATASOURCE_UID>` with your Prometheus datasource UID, and
reload Grafana (or import the rules via the Grafana Alerting UI).

---

## Related

- [`scripts/health_probe/grafana-alerts.sample.yaml`](../scripts/health_probe/grafana-alerts.sample.yaml) — Provisioning-ready sample Grafana alert rules
- [`scripts/health_probe/README.md`](../scripts/health_probe/README.md) — Health probe scorecard CLI, exit codes, and collector examples
- [`docs/STATUS_CODES.md`](./STATUS_CODES.md) — Canonical `RuntimeMode` and `ProtocolHealthStatus` reference
- [`docs/DEPLOYMENT_RUNBOOK.md`](./DEPLOYMENT_RUNBOOK.md) — Deployment and incident response runbook
- [`docs/EMERGENCY_DRILL.md`](./EMERGENCY_DRILL.md) — Emergency pause & claims-only drill guide
