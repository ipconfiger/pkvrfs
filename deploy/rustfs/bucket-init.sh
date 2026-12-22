#!/usr/bin/env bash
# Idempotent bucket setup for the KV cold tier. Run as the storage admin account.
set -euo pipefail
ENDPOINT="${RUSTFS_ENDPOINT:-http://10.10.0.10:9000}"
: "${RUSTFS_ADMIN_AK:?set RUSTFS_ADMIN_AK}"
: "${RUSTFS_ADMIN_SK:?set RUSTFS_ADMIN_SK}"
ADMIN_AK="$RUSTFS_ADMIN_AK"
ADMIN_SK="$RUSTFS_ADMIN_SK"
S3=(aws --endpoint-url "$ENDPOINT" s3api)
ADM=(--aws-sigv4 "aws:amz:us-east-1:s3" --user "${ADMIN_AK}:${ADMIN_SK}")
curl_ver="$(curl --version | head -1 | awk '{print $2}')"
if ! printf '%s\n' "$curl_ver" | awk -F. '{exit !($1 > 8 || ($1 == 8 && $2 >= 0))}'; then
  echo "curl >= 8.0.0 is required for --aws-sigv4 with s3 payload hashing (found $curl_ver)" >&2
  exit 1
fi
check_admin() {
  local path="$1" method="${2:-GET}"
  local code
  code="$(curl -sS -o /tmp/bucket-init.out -w '%{http_code}' "${ADM[@]}" -X "$method" "$ENDPOINT$path")"
  if [ "$code" != "200" ]; then
    echo "admin request $method $path failed: HTTP $code $(cat /tmp/bucket-init.out)" >&2
    return 1
  fi
}
for bucket in ${KVS3_BUCKETS:-kv-tier1 kv-baseline kv-llama31-8b kv-llama31-70b kv-qwen3-32b kv-dsv3}; do
  "${S3[@]}" create-bucket --bucket "$bucket" >/dev/null 2>&1 || true
  check_admin "/rustfs/admin/v3/bucket-durability/$bucket" PUT
  check_admin "/rustfs/admin/v3/bucket-etag/$bucket" PUT
  check_admin "/rustfs/admin/v3/bucket-durability/$bucket" GET
  check_admin "/rustfs/admin/v3/bucket-etag/$bucket" GET
  "${S3[@]}" put-bucket-lifecycle-configuration --bucket "$bucket" --lifecycle-configuration '{"Rules":[{"ID":"abort-multipart","Status":"Enabled","Filter":{"Prefix":"kv/"},"AbortIncompleteMultipartUpload":{"DaysAfterInitiation":1}}]}' >/dev/null
done
"${S3[@]}" create-bucket --bucket kvcat-meta >/dev/null 2>&1 || true
echo "buckets initialized"
