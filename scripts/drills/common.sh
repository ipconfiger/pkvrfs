#!/usr/bin/env bash
# Shared helpers for EN-31 recovery/rollback drill scripts.
set -euo pipefail
now_iso() { date -u +%Y-%m-%dT%H:%M:%SZ; }
write_record() {
  local out="$1" id="$2" status="$3" start="$4" end="$5" limit="$6" passed="$7" cmds="$8"
  mkdir -p "$(dirname "$out")"
  python3 - "$out" "$id" "$status" "$start" "$end" "$limit" "$passed" "$cmds" <<'PY'
import json, sys
out, did, status, start, end, limit, passed, cmds = sys.argv[1:9]
try:
    seconds = max(0, int(end) - int(start))
except ValueError:
    seconds = 0
doc = {
    "schema": "kvs3-drill/1",
    "id": did,
    "status": status,
    "seconds": seconds,
    "limit_seconds": int(limit),
    "passed": passed == "true",
    "commands": [c for c in cmds.split("\n") if c],
}
open(out, "w", encoding="utf-8").write(json.dumps(doc, indent=2, sort_keys=True) + "\n")
print(f"{did}: {status} ({seconds}s / limit {limit}s) -> {out}")
PY
}
