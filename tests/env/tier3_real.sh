#!/usr/bin/env bash
# Real-component gate (TS-1/TS-2/TS-3). Default local runs skip all real tests.
#
# Required environment (never hardcode credentials or internal IPs here):
#   KVS3_REAL_VLLM=1                    real vllm==0.35 installed in current Python
#   KVS3_REAL_RUSTFS=http://HOST:PORT    real RustFS 1.1.0 endpoint (isolated bucket)
#   KVS3_REAL_KVCAT=http://HOST:PORT     real kvcat endpoint (minimal IAM kvcat account)
#   KVS3_REAL_CREDS=/path/creds.json     0600 S3 creds JSON (instance account)
#   KVS3_REAL_BUCKET=kv-real-ci          isolated data bucket
#   KVS3_REAL_META_BUCKET=kvcat-meta     isolated meta bucket (must match kvcat_meta_bucket)
#   KVS3_REAL_CATALOG_TOKEN_FILE=/path/token  0600 kvcat data token
# Optional:
#   KVS3_REAL_FENCED=1, KVS3_REAL_WEIGHTS_VERSION_FILE=/run/.../version,
#   KVS3_REAL_KVCAT_ADMIN_TOKEN=..., KVS3_REAL_KVCAT_RESTART_CMD="systemctl restart kvcat"
#
# Scenarios covered:
#   TS-1 real vLLM 0.35 build/store/load with memoryview primary view
#   TS-2 drain/close, L5 rejection followed by a writable next job,
#        two instances concurrently writing the same prefix,
#        fenced switch failure and kvcat restart
#   TS-3 mocks3 IAM/SigV4 matrix (tests/mocks3 runs locally without env)
#
# Usage:
#   tests/env/tier3_real.sh                 # skip unless env vars set
#   KVS3_REAL_VLLM=1 ... tests/env/tier3_real.sh
#   tests/env/tier3_real.sh --mocks3        # run mocks3 IAM contract + real suite
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PY="${KVS3_PYTHON:-python3}"
FILTER=""
if [ "${1:-}" = "--mocks3" ]; then
  FILTER="tests/mocks3"
fi
cd "$ROOT"
"$PY" - <<'PY'
import sys, os
sys.path.insert(0, os.path.join(os.getcwd(), "python"))
sys.path.insert(0, os.path.join(os.getcwd(), "tests"))
from support.harness import assert_native_build
status = assert_native_build(strict=False)
print("native build:", status.get("build_id") or "unknown", "stale=" + str(status.get("stale")))
if status.get("stale"):
    sys.exit("refusing real component run with stale native extension: " + status.get("reason", ""))
PY
if [ -n "$FILTER" ]; then
  PYTHONPATH=python "$PY" -m pytest "$FILTER" -q
fi
PYTHONPATH=python "$PY" -m pytest tests/real -q -m real_vllm
