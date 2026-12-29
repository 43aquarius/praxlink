#!/usr/bin/env bash
set -euo pipefail

# Enforce hard binary/artifact size budgets in CI and Release pipelines.
# Usage:
#   ./scripts/check-size-budget.sh "Label:path/to/file:max_mib" [...]
# Optional env:
#   ALLOW_SIZE_BUMP=true   Warn instead of failing (for PRs with `allow-size-bump` label)

ALLOW_BUMP="${ALLOW_SIZE_BUMP:-false}"
FAILED=0

if [ "$#" -eq 0 ]; then
  echo "Usage: $0 \"label:path:max_mib\" [...]" >&2
  exit 2
fi

SUMMARY_LINES=()
SUMMARY_LINES+=("### Binary Size Budget Check")
SUMMARY_LINES+=("")
SUMMARY_LINES+=("| Artifact | Actual | Budget | Usage | Status |")
SUMMARY_LINES+=("| :--- | ---: | ---: | ---: | :---: |")

for spec in "$@"; do
  label="${spec%%:*}"
  rest="${spec#*:}"
  file_path="${rest%%:*}"
  max_mib="${rest#*:}"

  if [ ! -f "$file_path" ]; then
    echo "ERROR: Missing artifact '$file_path' for '$label'" >&2
    SUMMARY_LINES+=("| ${label} | missing | ${max_mib} MiB | - | FAIL (missing) |")
    FAILED=1
    continue
  fi

  bytes="$(wc -c < "$file_path" | tr -d '[:space:]')"
  read -r actual_mib pct over <<< "$(awk -v b="$bytes" -v m="$max_mib" 'BEGIN {
    mib = b / 1048576.0;
    pct = (m > 0) ? (mib / m * 100.0) : 0.0;
    over = (mib > m) ? 1 : 0;
    printf "%.2f %.1f %d\n", mib, pct, over;
  }')"

  if [ "$over" -eq 1 ]; then
    if [ "$ALLOW_BUMP" = "true" ]; then
      status="WARN (override)"
      echo "WARN: ${label} is ${actual_mib} MiB (> ${max_mib} MiB budget), allowed via allow-size-bump"
    else
      status="FAIL"
      echo "FAIL: ${label} is ${actual_mib} MiB, exceeding budget of ${max_mib} MiB (${pct}%)" >&2
      FAILED=1
    fi
  else
    status="PASS"
    echo "PASS: ${label} = ${actual_mib} MiB / ${max_mib} MiB (${pct}%)"
  fi

  SUMMARY_LINES+=("| ${label} | ${actual_mib} MiB | ${max_mib} MiB | ${pct}% | ${status} |")
done

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    printf '%s\n' "${SUMMARY_LINES[@]}"
    echo ""
  } >> "$GITHUB_STEP_SUMMARY"
fi

if [ "$FAILED" -ne 0 ]; then
  echo "" >&2
  echo "Size budget gate failed. Reduce binary bloat or attach the 'allow-size-bump' PR label with justification." >&2
  exit 1
fi
