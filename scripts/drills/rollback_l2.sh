#!/usr/bin/env bash
# EN-31 drill D-4 (rollback_l2).  Use --dry-run to validate command wiring without a cluster.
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
    -h|--help) echo "usage: rollback_l2.sh [--dry-run] [--out PATH] [--ns NS] ..."; exit 0 ;;
    *) EXTRA+=("$1"); shift ;;
  esac
done
OUT="${OUT:-proof/drills/D-4-$(date -u +%Y%m%dT%H%M%SZ).json}"
LIMIT="${LIMIT:-1800}"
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
CANDIDATE="${CANDIDATE_TAG:?CANDIDATE_TAG required}"
PREVIOUS="${PREVIOUS_TAG:?PREVIOUS_TAG required}"
if [ "$DRY_RUN" = "1" ]; then
  run_cmd docker tag "$CANDIDATE" kvs3:rollback-target
  run_cmd docker tag "$PREVIOUS" kvs3:rollback-previous
  cmds+="docker compose/upgrade switch to kvs3:rollback-previous; kvs3-loadgen audit"$'\n'
elif [ "\${KVS3_ALLOW_DEPLOY:-0}" != "1" ]; then
  echo "rollback_l2: live deployment switch disabled (set KVS3_ALLOW_DEPLOY=1); recording not-run" >&2
  status="not-run"; passed="false"
else
  run_cmd docker tag "$CANDIDATE" kvs3:rollback-target
  run_cmd docker tag "$PREVIOUS" kvs3:rollback-previous
  echo "rollback_l2: switch deployment to $PREVIOUS and run kvs3-loadgen audit" >&2
  status="not-run"; passed="false"
fi

end="$(date +%s)"
if [ "$DRY_RUN" = "1" ]; then
  write_record "$OUT" "D-4" "dry-run" "$start" "$end" "$LIMIT" "true" "$cmds"
else
  if [ "$((end - start))" -gt "$LIMIT" ]; then passed="false"; fi
  write_record "$OUT" "D-4" "$status" "$start" "$end" "$LIMIT" "$passed" "$cmds"
  [ "$status" != "not-run" ] || exit 1
fi
