#!/usr/bin/env bash
# Generate a deterministic Keep-a-Changelog draft from merged PR metadata.
# Used by .github/workflows/changelog.yml (Issue #1042).
set -euo pipefail

VERSION="${1:-Unreleased}"

if ! command -v gh >/dev/null 2>&1; then
  echo "gh CLI is required" >&2
  exit 1
fi

# Fetch merged PRs and sort by PR number so repeated runs produce identical output.
mapfile -t PR_LINES < <(
  gh pr list \
    --state merged \
    --limit 500 \
    --json number,title,labels \
    --jq 'sort_by(.number) | .[] | [.number, .title, ([.labels[].name] | join(","))] | @tsv'
)

added=()
fixed=()
security=()

for line in "${PR_LINES[@]}"; do
  IFS=$'\t' read -r num title labels <<< "$line"
  labels_lower="$(printf '%s' "$labels" | tr '[:upper:]' '[:lower:]')"
  entry="- ${title} (#${num})"

  # Security takes precedence when a PR has labels from multiple buckets.
  if [[ ",${labels_lower}," == *",security,"* ]] || [[ ",${labels_lower}," == *",changelog:security,"* ]]; then
    security+=("$entry")
  elif [[ ",${labels_lower}," == *",bug,"* ]] || [[ ",${labels_lower}," == *",fix,"* ]] || [[ ",${labels_lower}," == *",changelog:fixed,"* ]]; then
    fixed+=("$entry")
  else
    # enhancement, feature, changelog:added, and unlabeled PRs default to Added.
    added+=("$entry")
  fi
done

emit_section() {
  local heading="$1"
  shift
  local -a items=("$@")
  (("${#items[@]}" == 0)) && return 0
  echo "### ${heading}"
  echo
  printf '%s\n' "${items[@]}"
  echo
}

{
  echo "## [${VERSION}]"
  echo
  emit_section "Added" "${added[@]}"
  emit_section "Fixed" "${fixed[@]}"
  emit_section "Security" "${security[@]}"
} > CHANGELOG.draft.md

echo "Wrote CHANGELOG.draft.md (${#added[@]} added, ${#fixed[@]} fixed, ${#security[@]} security)"
