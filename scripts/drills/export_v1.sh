#!/usr/bin/env bash
# EN-31 drill D-2 (export_v1).  Use --dry-run to validate command wiring without a cluster.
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
    -h|--help) echo "usage: export_v1.sh [--dry-run] [--out PATH] [--ns NS] ..."; exit 0 ;;
    *) EXTRA+=("$1"); shift ;;
  esac
done
OUT="${OUT:-proof/drills/D-2-$(date -u +%Y%m%dT%H%M%SZ).json}"
LIMIT="${LIMIT:-600}"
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
TARGET="${TARGET:-r5.1}"
TMP="${V1_DIR:-/tmp/kvs3-export-v1}"
mkdir -p "$TMP"
command -v kvcat >/dev/null 2>&1 || [ "$DRY_RUN" = "1" ] || { echo "kvcat not found" >&2; exit 2; }
run_cmd kvcat export-v1 --ns "$NS" --target "$TARGET"

end="$(date +%s)"
if [ "$DRY_RUN" = "1" ]; then
  write_record "$OUT" "D-2" "dry-run" "$start" "$end" "$LIMIT" "true" "$cmds"
else
  if [ "$((end - start))" -gt "$LIMIT" ]; then passed="false"; fi
  write_record "$OUT" "D-2" "$status" "$start" "$end" "$LIMIT" "$passed" "$cmds"
fi
