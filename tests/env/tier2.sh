#!/usr/bin/env bash
# Tier-2 environment quick check: connectivity, key names, 20 MiB GET/PUT, lockless config.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
case "${1:-check}" in
  check)
    exec python3 "$ROOT/tests/env/tier2_check.py"
    ;;
  *)
    echo "usage: tier2.sh check" >&2
    exit 2
    ;;
esac
