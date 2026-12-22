#!/usr/bin/env bash
# Idempotent bucket setup for the KV cold tier. Run as the storage admin account.
set -euo pipefail
ENDPOINT="${RUSTFS_ENDPOINT:-http://10.10.0.10:9000}"
ADMIN_AK="${RUSTFS_ADMIN_AK:-admin}"
ADMIN_SK="${RUSTFS_ADMIN_SK:-admin-secret}"
S3=(aws --endpoint-url "$ENDPOINT" s3api)
ADM=(--aws-sigv4 "aws:amz:us-east-1:s3" --user "${ADMIN_AK}:${ADMIN_SK}")
for bucket in ${KVS3_BUCKETS:-kv-tier1 kv-llama31-8b kv-llama31-70b kv-qwen3-32b kv-dsv3}; do
  "${S3[@]}" create-bucket --bucket "$bucket" >/dev/null 2>&1 || true
  curl -fsS "${ADM[@]}" -X PUT "$ENDPOINT/rustfs/admin/v3/bucket-durability/$bucket" -d '{"mode":"file-sync"}' >/dev/null || true
  curl -fsS "${ADM[@]}" -X PUT "$ENDPOINT/rustfs/admin/v3/bucket-etag/$bucket" -d '{"algorithm":"xxh3"}' >/dev/null || true
  "${S3[@]}" put-bucket-lifecycle-configuration --bucket "$bucket" --lifecycle-configuration '{"Rules":[{"ID":"leak-guard","Status":"Enabled","Filter":{"Prefix":"kv/"},"Expiration":{"Days":30},"AbortIncompleteMultipartUpload":{"DaysAfterInitiation":1}}]}' >/dev/null || true
done
"${S3[@]}" create-bucket --bucket kvcat-meta >/dev/null 2>&1 || true
echo "buckets initialized"
