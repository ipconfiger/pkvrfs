#!/usr/bin/env bash
# EN-28 stop sequence: drain -> SIGTERM with 170s grace -> timeout 240s overall.
set -euo pipefail
name="${1:?usage: vllm-stop.sh <instance>}"
container="kvs3-$name"
if ! docker inspect "$container" >/dev/null 2>&1; then
  exit 0
fi
if command -v kvs3 >/dev/null 2>&1; then
  timeout 60 kvs3 drain >/dev/null 2>&1 || true
fi
timeout 170 docker stop -t 170 "$container" >/dev/null 2>&1 || true
