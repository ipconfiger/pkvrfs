#!/usr/bin/env bash
# Tier-1 environment: mocks3 + kvcat + generated credentials/config snippet.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DIR="$ROOT/tests/env/tier1"
MOCKS3="${KVS3_MOCKS3:-$ROOT/target/debug/mocks3}"
KVCAT="${KVS3_KVCAT:-$ROOT/target/debug/kvcat}"
MOCKS3_LISTEN="${KVS3_MOCKS3_LISTEN:-127.0.0.1:9100}"
KVCAT_LISTEN="${KVS3_KVCAT_LISTEN:-127.0.0.1:7070}"
MOCKS3_URL="http://$MOCKS3_LISTEN"
KVCAT_URL="http://$KVCAT_LISTEN"
AK="kvs3tier1"
SK="kvs3tier1secret"

alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

wait_http() {
  local url="$1" tries=100
  while [ $tries -gt 0 ]; do
    if curl -fsS "$url" >/dev/null 2>&1; then return 0; fi
    sleep 0.1; tries=$((tries-1))
  done
  echo "timeout waiting for $url" >&2; return 1
}

cmd_up() {
  [ -x "$MOCKS3" ] || { echo "missing mocks3 binary at $MOCKS3 (cargo build -p kvs3-mocks3)" >&2; exit 1; }
  [ -x "$KVCAT" ] || { echo "missing kvcat binary at $KVCAT (cargo build -p kvs3-kvcat)" >&2; exit 1; }
  mkdir -p "$DIR/data"
  cat > "$DIR/creds.json" <<EOF
{"access_key_id":"$AK","secret_access_key":"$SK","session_token":null}
EOF
  chmod 0600 "$DIR/creds.json"
  cat > "$DIR/kvcat.toml" <<EOF
listen = "$KVCAT_LISTEN"
s3_endpoint = "$MOCKS3_URL"
s3_bucket = "kv-tier1"
kvcat_meta_bucket = "kvcat-meta"
usage_source = "mock"
write_meter_source = "mock"
access_key = "$AK"
secret_key = "$SK"
hw = 0.85
lw = 0.75
ew = 0.92
grace_s = 60
link_bytes_per_s = 11500000000
insecure = true
EOF
  cat > "$DIR/tier1-keys.json" <<EOF
{
  "endpoints": ["$MOCKS3_URL"],
  "bucket": "kv-tier1",
  "catalog_url": "$KVCAT_URL",
  "credentials_file": "$DIR/creds.json"
}
EOF
  if ! alive "$DIR/mocks3.pid"; then
    nohup "$MOCKS3" --listen "$MOCKS3_LISTEN" --data-dir "$DIR/data" --access-key "$AK" --secret-key "$SK" >"$DIR/mocks3.log" 2>&1 &
    echo $! > "$DIR/mocks3.pid"
  fi
  wait_http "$MOCKS3_URL/_mock/healthz"
  if ! alive "$DIR/kvcat.pid"; then
    nohup "$KVCAT" --config "$DIR/kvcat.toml" >"$DIR/kvcat.log" 2>&1 &
    echo $! > "$DIR/kvcat.pid"
  fi
  wait_http "$KVCAT_URL/v1/healthz"
  echo "tier1 up: mocks3=$MOCKS3_URL kvcat=$KVCAT_URL config=$DIR/tier1-keys.json"
}

cmd_status() {
  for name in mocks3 kvcat; do
    if alive "$DIR/$name.pid"; then
      echo "$name: running pid=$(cat "$DIR/$name.pid")"
    else
      echo "$name: stopped"
    fi
  done
  echo "mocks3: $MOCKS3_URL  kvcat: $KVCAT_URL"
  curl -fsS "$MOCKS3_URL/_mock/faults" || echo "mocks3 unreachable"
  echo
  curl -fsS "$KVCAT_URL/v1/healthz" || echo "kvcat unreachable"
  echo
}

cmd_fault() {
  [ $# -ge 1 ] || { echo "usage: tier1.sh fault <rules.json>" >&2; exit 2; }
  curl -fsS -X POST -H 'Content-Type: application/json' --data-binary "@$1" "$MOCKS3_URL/_mock/faults"
  echo
}

cmd_reset_faults() {
  curl -fsS -X DELETE "$MOCKS3_URL/_mock/faults"
  echo
}

cmd_down() {
  for name in kvcat mocks3; do
    if alive "$DIR/$name.pid"; then
      kill "$(cat "$DIR/$name.pid")" 2>/dev/null || true
      sleep 0.2
    fi
  done
  rm -rf "$DIR"
  echo "tier1 down"
}

case "${1:-}" in
  up) cmd_up ;;
  status) cmd_status ;;
  fault) shift; cmd_fault "$@" ;;
  reset-faults) cmd_reset_faults ;;
  down) cmd_down ;;
  *) echo "usage: tier1.sh {up|status|fault <file>|reset-faults|down}" >&2; exit 2 ;;
esac
