#!/usr/bin/env bash
# Run the EN-12 dual-backend S3 semantics suite against a real RustFS container
# (GN-02).  Starts RustFS with dedicated credentials/data dirs, creates the
# kv-tier1 + kvcat-meta buckets, provisions the least-privilege instance/kvcat
# accounts via deploy/rustfs/iam-init.sh, then runs
# tests/mocks3/test_semantics.py with KVS3_SEMANTICS_BACKEND=rustfs.
#
# Secrets are written to mode-0600/0444 files and passed to child processes via
# the environment; they are never echoed or placed on command lines.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT_DIR="${1:-artifacts/semantics}"
mkdir -p "$OUT_DIR"

export KVS3_SEMANTICS_BACKEND="${KVS3_SEMANTICS_BACKEND:-rustfs}"
if [ "$KVS3_SEMANTICS_BACKEND" != "rustfs" ]; then
  echo "rustfs_semantics: expected KVS3_SEMANTICS_BACKEND=rustfs, got $KVS3_SEMANTICS_BACKEND" >&2
  exit 2
fi

set -a
# shellcheck disable=SC1091
. "$ROOT/tests/real/least_privilege/versions.env"
set +a

image="${KVS3_RUSTFS_IMAGE:-$RUSTFS_IMAGE}"
digest="${KVS3_RUSTFS_IMAGE_DIGEST:-$RUSTFS_IMAGE_DIGEST}"
if [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]]; then
  image_ref="${image}@${digest}"
else
  image_ref="$image"
fi

command -v docker >/dev/null 2>&1 || { echo "rustfs_semantics: docker is required" >&2; exit 78; }
command -v python3 >/dev/null 2>&1 || { echo "rustfs_semantics: python3 is required" >&2; exit 78; }

if ! docker image inspect "$image_ref" >/dev/null 2>&1; then
  if [ "${KVS3_RUSTFS_PULL:-0}" = "1" ]; then
    docker pull "$image_ref"
  else
    echo "rustfs_semantics: RustFS image $image_ref is not present (set KVS3_RUSTFS_PULL=1)" >&2
    exit 78
  fi
fi

TMP_BASE="${KVS3_SEMANTICS_TMP:-${TMPDIR:-/tmp}}"
TMP_ROOT="$(mktemp -d "$TMP_BASE/kvs3-semantics.XXXXXX")"
creds_dir="$TMP_ROOT/creds"
data_dir="$TMP_ROOT/data"
acct_dir="$TMP_ROOT/accounts"
mkdir -p "$creds_dir" "$data_dir" "$acct_dir"
chmod 0755 "$TMP_ROOT" "$creds_dir" "$acct_dir"
# RustFS runs as UID 10001 inside the container.
chmod 0777 "$data_dir"

admin_ak="semadmin$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
admin_sk="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
printf '%s\n' "$admin_ak" > "$creds_dir/access-key"
printf '%s\n' "$admin_sk" > "$creds_dir/secret-key"
chmod 0444 "$creds_dir/access-key" "$creds_dir/secret-key"

port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
endpoint="http://127.0.0.1:$port"
container="kvs3-semantics-${GITHUB_RUN_ID:-$$}-$port"
container_started=0

cleanup() {
  local rc=$?
  trap - EXIT
  if [ "$container_started" = "1" ]; then
    docker logs "$container" > "$OUT_DIR/rustfs.log" 2>&1 || true
    docker rm -f "$container" >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP_ROOT"
  exit "$rc"
}
trap cleanup EXIT

docker_args=(
  run -d --name "$container"
  --user 10001:10001
  -p "127.0.0.1:$port:9000"
  -v "$creds_dir:/creds:ro"
  -v "$data_dir:/data"
  -e RUSTFS_ACCESS_KEY_FILE=/creds/access-key
  -e RUSTFS_SECRET_KEY_FILE=/creds/secret-key
  -e RUSTFS_VOLUMES=/data
  -e RUSTFS_ADDRESS=0.0.0.0:9000
  -e RUSTFS_CONSOLE_ENABLE=false
  -e RUSTFS_LOCKLESS_CACHE_BUCKETS=
  "$image_ref"
)
if [ -n "${KVS3_RUSTFS_DOCKER_CMD:-}" ]; then
  read -r -a extra_args <<< "$KVS3_RUSTFS_DOCKER_CMD"
  docker_args+=("${extra_args[@]}")
fi
docker "${docker_args[@]}" >/dev/null
container_started=1

ready=0
for _ in $(seq 1 360); do
  if curl -fsS "$endpoint/health/ready" >/dev/null 2>&1; then
    ready=1
    break
  fi
  if [ "$(docker inspect -f '{{.State.Running}}' "$container" 2>/dev/null || true)" = "false" ]; then
    docker logs "$container" >&2 || true
    echo "rustfs_semantics: RustFS container exited before ready" >&2
    exit 1
  fi
  sleep 0.25
done
if [ "$ready" != "1" ]; then
  docker logs "$container" >&2 || true
  echo "rustfs_semantics: RustFS not ready at $endpoint/health/ready within 90s" >&2
  exit 1
fi

PYTHONPATH="$ROOT/tests" \
RUSTFS_SEMANTICS_ADMIN_AK="$admin_ak" \
RUSTFS_SEMANTICS_ADMIN_SK="$admin_sk" \
python3 - "$endpoint" <<'PY'
import os
import sys
from real.least_privilege.s3_client import create_bucket

endpoint = sys.argv[1]
ak = os.environ["RUSTFS_SEMANTICS_ADMIN_AK"]
sk = os.environ["RUSTFS_SEMANTICS_ADMIN_SK"]
for bucket in ("kv-tier1", "kvcat-meta"):
    res = create_bucket(endpoint, bucket, ak=ak, sk=sk)
    if res.status not in (200, 204, 409):
        sys.exit(f"rustfs_semantics: create bucket {bucket} failed: HTTP {res.status} {res.text[:300]}")
PY

env -u KVS3_TEMP_BUCKET -u KVS3_TEMP_BUCKETS \
  RUSTFS_ENDPOINT="$endpoint" \
  RUSTFS_ADMIN_AK="$admin_ak" \
  RUSTFS_ADMIN_SK="$admin_sk" \
  KVS3_BUCKETS="kv-tier1" \
  KVS3_META_BUCKET="kvcat-meta" \
  KVS3_CREDS_DIR="$acct_dir" \
  KVS3_IAM_OUT_DIR="$acct_dir/iam" \
  KVS3_CHECK_CREDENTIALS="$ROOT/deploy/rustfs/check-credentials.sh" \
  "$ROOT/deploy/rustfs/iam-init.sh"

mapfile -t instance_creds < <(python3 - "$acct_dir/creds.json" <<'PY'
import json
import sys
doc = json.load(open(sys.argv[1], encoding="utf-8"))
print(doc["access_key_id"])
print(doc["secret_access_key"])
PY
)
mapfile -t kvcat_creds < <(python3 - "$acct_dir/kvcat.env" <<'PY'
import sys
vals = {}
for line in open(sys.argv[1], encoding="utf-8"):
    line = line.strip()
    if "=" in line:
        k, v = line.split("=", 1)
        vals[k.strip()] = v.strip().strip('"').strip("'")
print(vals["AWS_ACCESS_KEY_ID"])
print(vals["AWS_SECRET_ACCESS_KEY"])
PY
)
if [ "${#instance_creds[@]}" -lt 2 ] || [ "${#kvcat_creds[@]}" -lt 2 ]; then
  echo "rustfs_semantics: iam-init.sh did not write account credentials" >&2
  exit 1
fi

export KVS3_SEMANTICS_BACKEND=rustfs
export KVS3_SEMANTICS_ENDPOINT="$endpoint"
export KVS3_SEMANTICS_INSTANCE_AK="${instance_creds[0]}"
export KVS3_SEMANTICS_INSTANCE_SK="${instance_creds[1]}"
export KVS3_SEMANTICS_KVCAT_AK="${kvcat_creds[0]}"
export KVS3_SEMANTICS_KVCAT_SK="${kvcat_creds[1]}"
export KVS3_SEMANTICS_ADMIN_AK="$admin_ak"
export KVS3_SEMANTICS_ADMIN_SK="$admin_sk"
export KVS3_SEMANTICS_BUCKET="${KVS3_SEMANTICS_BUCKET:-kv-tier1}"
export KVS3_SEMANTICS_META_BUCKET="${KVS3_SEMANTICS_META_BUCKET:-kvcat-meta}"

cd "$ROOT"
python3 -m pytest tests/mocks3/test_semantics.py -v \
  --junitxml="$OUT_DIR/junit.xml" 2>&1 | tee "$OUT_DIR/pytest.log"
