#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Add or check SPDX license headers in workspace Rust sources.
set -euo pipefail

usage() {
    echo "Usage: bash scripts/add_spdx_headers.sh [--check|--help]"
    echo "Default: add missing MIT headers. --check: report missing headers without editing files."
}

check=false
case "${1:-}" in
    '') ;;
    --check) check=true ;;
    --help|-h) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac
if (( $# > 1 )); then
    usage >&2
    exit 2
fi

HEADER='// SPDX-License-Identifier: MIT'
PATTERN='^[[:space:]]*//[[:space:]]*SPDX-License-Identifier:[[:space:]]*[^[:space:]]'
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
list="$(mktemp)"
tmp=''
trap 'rm -f -- "$list"; if [[ -n "$tmp" ]]; then rm -f -- "$tmp"; fi' EXIT

# Scan both workspace crates, excluding generated output and snapshots.
find "$repo_root/contracts" "$repo_root/replay-engine" \
    -type d \( -name target -o -name test_snapshots -o -name proptest-regressions \) -prune -o \
    -type f -name '*.rs' -print0 > "$list"

added=0
present=0
missing=0
while IFS= read -r -d '' file; do
    relative="${file#"$repo_root/"}"
    first_lines="$(head -n 5 "$file")"
    if grep -Eq "$PATTERN" <<< "$first_lines"; then
        present=$((present + 1))
        continue
    fi
    if [[ "$check" == true ]]; then
        echo "Missing SPDX header: $relative" >&2
        missing=$((missing + 1))
        continue
    fi
    tmp="$(mktemp "${file}.spdx.XXXXXX")"
    cp -p -- "$file" "$tmp"
    { printf '%s\n' "$HEADER"; cat -- "$file"; } > "$tmp"
    mv -- "$tmp" "$file"
    tmp=''
    added=$((added + 1))
    echo "Added SPDX header: $relative"
done < "$list"

if [[ "$check" == true ]]; then
    echo "SPDX check: $present present, $missing missing."
    if (( missing > 0 )); then
        echo "Run bash scripts/add_spdx_headers.sh to add missing headers." >&2
        exit 1
    fi
else
    echo "SPDX update: $added added, $present already present."
fi
