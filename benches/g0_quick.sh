#!/usr/bin/env bash
# Quick pre-flight gate before entering the tier-2 environment (5 min budget).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
exec "$ROOT/tests/env/tier2.sh" check
