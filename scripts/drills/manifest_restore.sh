#!/usr/bin/env bash
# EN-31 drill D-1 (manifest_restore).  Use --dry-run to validate command wiring without a cluster.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$HERE/common.sh"
DRY_RUN=0
OUT=""
NS=""
EXTRA=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run) DRY_RUN=1; shift ;;
    --out) OUT="$2"; shift 2 ;;
    --ns) NS="$2"; shift 2 ;;
    -h|--help) echo "usage: manifest_restore.sh [--dry-run] [--out PATH] [--ns NS] ..."; exit 0 ;;
    *) EXTRA+=("$1"); shift ;;
  esac
done
OUT="${OUT:-proof/drills/D-1-$(date -u +%Y%m%dT%H%M%SZ).json}"
LIMIT="${LIMIT:-120}"
start="$(date +%s)"
cmds=""
status="ok"
passed="true"
run_cmd() {
  cmds+="$*"$'\n'
  if [ "$DRY_RUN" = "1" ]; then
    echo "DRY-RUN: $*"
    return 0
  fi
  timeout "$LIMIT" "$@"
}
NS="${NS:-kv-tier1}"
[ -n "${PREV_GENERATION:-}" ] || { echo "PREV_GENERATION is required" >&2; exit 2; }
command -v kvcat >/dev/null 2>&1 || [ "$DRY_RUN" = "1" ] || { echo "kvcat not found" >&2; exit 2; }
RESTORE_ARGS=(restore --ns "$NS" --generation "${PREV_GENERATION}")
if [ -n "${RESTORE_UNTIL_MS:-}" ]; then
  RESTORE_ARGS+=(--until "$RESTORE_UNTIL_MS")
fi
run_cmd kvcat "${RESTORE_ARGS[@]}"

end="$(date +%s)"
if [ "$DRY_RUN" = "1" ]; then
  write_record "$OUT" "D-1" "dry-run" "$start" "$end" "$LIMIT" "true" "$cmds"
else
  if [ "$((end - start))" -gt "$LIMIT" ]; then passed="false"; fi
  write_record "$OUT" "D-1" "$status" "$start" "$end" "$LIMIT" "$passed" "$cmds"
fi
