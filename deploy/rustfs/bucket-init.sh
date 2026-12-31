#!/usr/bin/env bash
# Idempotent bucket setup for the KV cold tier. Run as the storage admin account.
set -euo pipefail
ENDPOINT="${RUSTFS_ENDPOINT:-http://10.10.0.10:9000}"
: "${RUSTFS_ADMIN_AK:?set RUSTFS_ADMIN_AK}"
: "${RUSTFS_ADMIN_SK:?set RUSTFS_ADMIN_SK}"
if [ -z "$RUSTFS_ADMIN_AK" ] || [ -z "$RUSTFS_ADMIN_SK" ]; then
  echo "RUSTFS_ADMIN_AK and RUSTFS_ADMIN_SK must be non-empty" >&2
  exit 1
fi
ADMIN_AK="$RUSTFS_ADMIN_AK"
ADMIN_SK="$RUSTFS_ADMIN_SK"
META_BUCKET="${KVS3_META_BUCKET:-kvcat-meta}"
DURABILITY_MODE="${KVS3_DURABILITY_MODE:-file-sync}"
ETAG_ALGORITHM="${KVS3_ETAG_ALGORITHM:-xxh3}"
COMPAT_1_0="${KVS3_RUSTFS_COMPAT_1_0:-0}"
case "$DURABILITY_MODE" in
  ''|*[!A-Za-z0-9._-]*)
    echo "KVS3_DURABILITY_MODE is empty or contains unsupported characters: $DURABILITY_MODE" >&2
    exit 1
    ;;
esac
case "$ETAG_ALGORITHM" in
  ''|*[!A-Za-z0-9._-]*)
    echo "KVS3_ETAG_ALGORITHM is empty or contains unsupported characters: $ETAG_ALGORITHM" >&2
    exit 1
    ;;
esac
if ! command -v curl >/dev/null 2>&1; then
  echo "curl is required" >&2
  exit 1
fi
if ! command -v aws >/dev/null 2>&1; then
  echo "aws CLI is required" >&2
  exit 1
fi
if ! command -v python3 >/dev/null 2>&1 && ! command -v jq >/dev/null 2>&1; then
  echo "python3 (preferred) or jq is required to validate admin JSON responses" >&2
  exit 1
fi
curl_ver="$(curl --version | head -1 | awk '{print $2}')"
if ! printf '%s\n' "$curl_ver" | awk -F. '{exit !($1 > 8 || ($1 == 8 && $2 >= 0))}'; then
  echo "curl >= 8.0.0 is required for --aws-sigv4 with s3 payload hashing (found $curl_ver)" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
CHECK_CRED="${KVS3_CHECK_CREDENTIALS:-}"
if [ -z "$CHECK_CRED" ]; then
  if [ -x "$SCRIPT_DIR/check-credentials.sh" ]; then
    CHECK_CRED="$SCRIPT_DIR/check-credentials.sh"
  elif [ -x /usr/local/lib/kvs3/check-credentials.sh ]; then
    CHECK_CRED=/usr/local/lib/kvs3/check-credentials.sh
  else
    echo "check-credentials.sh not found (set KVS3_CHECK_CREDENTIALS)" >&2
    exit 78
  fi
fi
# Probe first: the endpoint must reject public default credentials with 403.
"$CHECK_CRED" probe "$ENDPOINT"

TMP_OUT="$(umask 077 && mktemp)"
trap 'rm -f "$TMP_OUT"' EXIT

# Credentials never appear on a command line: curl reads them via -K - stdin,
# and aws gets them from a subshell environment export.
s3_api() {
  (
    export AWS_ACCESS_KEY_ID="$ADMIN_AK"
    export AWS_SECRET_ACCESS_KEY="$ADMIN_SK"
    export AWS_DEFAULT_REGION=us-east-1
    unset AWS_SESSION_TOKEN
    aws --endpoint-url "$ENDPOINT" s3api "$@"
  )
}

# Perform an admin request and print the HTTP status code; body is saved in TMP_OUT.
request_admin() {
  local path="$1" method="$2" body="${3:-}"
  local args=(-sS -o "$TMP_OUT" -w '%{http_code}' -K - --aws-sigv4 "aws:amz:us-east-1:s3" -X "$method")
  if [ -n "$body" ]; then
    args+=(-H 'content-type: application/json' --data-binary "$body")
  fi
  printf 'user = "%s:%s"\n' "$ADMIN_AK" "$ADMIN_SK" | curl "${args[@]}" "$ENDPOINT$path"
}

check_admin() {
  local path="$1" method="${2:-GET}" body="${3:-}"
  local code
  code="$(request_admin "$path" "$method" "$body")"
  if [ "$code" != "200" ]; then
    echo "admin request $method $path failed: HTTP $code $(cat "$TMP_OUT")" >&2
    return 1
  fi
}

json_valid_file() {
  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import json,sys; json.load(open(sys.argv[1], encoding="utf-8"))' "$TMP_OUT" >/dev/null 2>&1
  else
    jq -e . "$TMP_OUT" >/dev/null 2>&1
  fi
}

# Assert a non-empty string field in the last admin JSON response equals expected.
assert_admin_json_field() {
  local field="$1" expected="$2"
  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import json, sys
path, field, expected = sys.argv[1], sys.argv[2], sys.argv[3]
with open(path, "r", encoding="utf-8") as f:
    data = json.load(f)
def find(obj):
    if isinstance(obj, dict):
        if field in obj:
            return obj[field]
        for value in obj.values():
            found = find(value)
            if found is not None:
                return found
    elif isinstance(obj, list):
        for value in obj:
            found = find(value)
            if found is not None:
                return found
    return None
val = find(data)
if not isinstance(val, str) or not val.strip():
    sys.exit(f"admin response missing non-empty {field!r}: {data!r}")
if val != expected:
    sys.exit(f"admin {field} mismatch: expected {expected!r}, got {val!r}")' "$TMP_OUT" "$field" "$expected"
  else
    jq -e --arg f "$field" --arg e "$expected" '
      [.. | objects | .[$f]? | select(type == "string" and length > 0)]
      | if length == 0 then error("missing/empty \($f)")
        elif .[0] != $e then error("\($f) mismatch: expected \($e), got \(.[0])")
        else true end' "$TMP_OUT" >/dev/null
  fi
}

create_bucket() {
  local bucket="$1" out
  if out="$(s3_api create-bucket --bucket "$bucket" 2>&1)"; then
    return 0
  fi
  if printf '%s\n' "$out" | grep -q 'BucketAlreadyOwnedByYou'; then
    return 0
  fi
  echo "create-bucket $bucket failed: $out" >&2
  return 1
}

ADMIN_CAPABILITY=""

# Probe admin API capability before touching durability/etag. RustFS 1.0.7 lacks
# these 1.1.0 admin routes: skip them with an explicit WARN while still creating
# buckets and lifecycle config. Any error other than missing/unparseable routes fails.
detect_admin_capability() {
  local bucket="$1" code
  if [ "$COMPAT_1_0" = "1" ]; then
    echo "WARN: KVS3_RUSTFS_COMPAT_1_0=1: skipping RustFS admin bucket durability/etag configuration for RustFS 1.0.7 compatibility (buckets and lifecycle are still configured)" >&2
    ADMIN_CAPABILITY="unsupported"
    return 0
  fi
  code="$(request_admin "/rustfs/admin/v3/bucket-durability/$bucket" GET)"
  case "$code" in
    200)
      if json_valid_file; then
        ADMIN_CAPABILITY="supported"
      else
        echo "admin capability probe GET /rustfs/admin/v3/bucket-durability/$bucket returned HTTP 200 with non-JSON body: refusing to skip RustFS 1.1.0 durability/etag checks (misrouted/proxy response?); only set KVS3_RUSTFS_COMPAT_1_0=1 explicitly for RustFS 1.0.7" >&2
        return 1
      fi
      ;;
    404|405|501)
      echo "WARN: RustFS admin durability/etag routes unavailable (HTTP $code); auto-detected old/unsupported RustFS and skipping durability/etag configuration (buckets and lifecycle are still configured)" >&2
      ADMIN_CAPABILITY="unsupported"
      ;;
    *)
      echo "admin capability probe GET /rustfs/admin/v3/bucket-durability/$bucket failed: HTTP $code $(cat "$TMP_OUT")" >&2
      return 1
      ;;
  esac
}

configure_bucket_admin() {
  local bucket="$1"
  check_admin "/rustfs/admin/v3/bucket-durability/$bucket" PUT "{\"mode\":\"$DURABILITY_MODE\"}"
  check_admin "/rustfs/admin/v3/bucket-etag/$bucket" PUT "{\"algorithm\":\"$ETAG_ALGORITHM\"}"
  check_admin "/rustfs/admin/v3/bucket-durability/$bucket" GET
  assert_admin_json_field "mode" "$DURABILITY_MODE"
  check_admin "/rustfs/admin/v3/bucket-etag/$bucket" GET
  assert_admin_json_field "algorithm" "$ETAG_ALGORITHM"
}

# kvcat-meta must be created before the bucket loop and stays on the default
# RustFS strict durability: never send durability/etag admin calls for it and
# never apply the data-bucket lifecycle rule to it.
create_bucket "$META_BUCKET"

for bucket in ${KVS3_BUCKETS:-kv-tier1 kv-baseline kv-llama31-8b kv-llama31-70b kv-qwen3-32b kv-dsv3}; do
  if [ "$bucket" = "$META_BUCKET" ]; then
    echo "WARN: skipping data-bucket setup for meta bucket $bucket (kept strict, no lifecycle)" >&2
    continue
  fi
  create_bucket "$bucket"
  if [ -z "$ADMIN_CAPABILITY" ]; then
    detect_admin_capability "$bucket"
  fi
  if [ "$ADMIN_CAPABILITY" = "supported" ]; then
    configure_bucket_admin "$bucket"
  fi
  # This PUT replaces the full lifecycle config, removing any legacy 30-day
  # Expiration rule; only abort-incomplete-multipart remains.
  s3_api put-bucket-lifecycle-configuration --bucket "$bucket" --lifecycle-configuration '{"Rules":[{"ID":"abort-multipart","Status":"Enabled","Filter":{"Prefix":"kv/"},"AbortIncompleteMultipartUpload":{"DaysAfterInitiation":1}}]}' >/dev/null
done
echo "buckets initialized (durability/etag admin: ${ADMIN_CAPABILITY:-not-checked})"
