#!/usr/bin/env bash
# EN-28 stop sequence: drain inside the container (its /run/kvs3-serve is a
# container-private tmpfs) -> SIGTERM with 170s grace -> timeout 240s overall.
set -euo pipefail
name="${1:?usage: vllm-stop.sh <instance>}"
container="kvs3-$name"
if ! docker inspect "$container" >/dev/null 2>&1; then
  exit 0
fi
# State (including the serve port) lives only inside the container; read it via
# docker exec instead of probing the host filesystem or requiring a host kvs3.
port=""
if state="$(docker exec --user 2000:0 "$container" cat /run/kvs3-serve/state.json 2>/dev/null)"; then
  port="$(printf '%s' "$state" | sed -n 's/.*"port"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' | head -1)"
fi
: "${port:=8000}"
# Drain is best-effort and capped at 60s; an exec timeout (124) is never fatal.
timeout 60 docker exec --user 2000:0 "$container" kvs3 drain --port "$port" --timeout 60 >/dev/null 2>&1 || true
timeout 170 docker stop -t 170 "$container" >/dev/null 2>&1 || true
