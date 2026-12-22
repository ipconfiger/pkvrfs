# IAM policy templates

These are least-privilege JSON templates for the RustFS/S3 accounts used by kvs3.
They are valid IAM policy documents as-is for the default naming scheme
(`kv-*` data buckets and the `kvcat-meta` meta bucket), and can be
parameterized for other bucket names before creating the accounts.

## Template placeholders

The templates use these implicit patterns/names:

| Placeholder | Meaning | Template value |
|---|---|---|
| `__META_BUCKET__` | kvcat metadata bucket (must equal `kvcat_meta_bucket` in kvcat.toml and `catalog_meta_bucket` in every vLLM config) | `kvcat-meta` |
| `__DATA_BUCKET_GLOB__` | data bucket name pattern | `kv-*` |
| `__DATA_KEY_PREFIX__` | object key prefix for KV rows | `kv/*` |
| `__NS_KEY_PREFIX__` | per-namespace descriptor prefix | `_ns/*` |
| `__EPOCH_PREFIX__` | partitioned epoch files per data bucket | `_epoch/*` |

`kvcat-policy.json` grants the kvcat account:

- data buckets `kv-*/kv/*`: GetObject/PutObject/DeleteObject
- data buckets `kv-*`: unconditional ListBucket (no `s3:prefix` condition,
  so ListObjectsV2 on a missing key/bucket path returns 404 rather than 403)
- data buckets `kv-*/_ns/*`: GetObject/PutObject
- meta bucket `kvcat-meta`: unconditional ListBucket
- meta objects: `_epoch/*`, legacy `kvcat-meta/*`, and per-data-bucket
  `kv-*/*` prefixes (GetObject/PutObject)

`instance-policy.json` grants the vLLM instance account:

- data buckets `kv-*/kv/*`: GetObject/PutObject
- data buckets `kv-*`: unconditional ListBucket
- data buckets `kv-*/_ns/*`: GetObject/PutObject
- meta bucket read-only: `_epoch/*` plus `snap-latest` objects under
  `kvcat-meta/` and per-data-bucket prefixes

## Parameterizing a single meta bucket or concrete data bucket

To fix the meta bucket name (for example `kvcat-meta-prod`):

```bash
# Replace only the bucket name in ARNs; object key prefixes (kvcat-meta/, kv/, _ns/)
# stay unchanged unless the deployment also migrates the meta key layout.
sed 's#arn:aws:s3:::kvcat-meta#arn:aws:s3:::kvcat-meta-prod#g' \
  deploy/iam/instance-policy.json > instance-policy.prod.json
sed 's#arn:aws:s3:::kvcat-meta#arn:aws:s3:::kvcat-meta-prod#g' \
  deploy/iam/kvcat-policy.json > kvcat-policy.prod.json
```

To narrow the data-bucket wildcard to one concrete bucket (for example
`kv-llama31-70b`), replace each `kv-*` occurrence in both the bucket ARN
and object ARNs with the bucket name (keep a trailing `/*` for object
resources). If multiple models share one kvcat, each kvcat still needs its
own `s3_bucket`; use one kvcat per data bucket (or one shared kvcat only when
the meta key layout isolates per-bucket state).

## Notes

- Do not add `s3:prefix` conditions to ListBucket: with a conditional
  ListBucket, S3 returns 403 for authorization failures, breaking the
  engine's missing-object 404 detection and self-heal path.
- Grant `_ns/*` write access to instances because the engine publishes
  namespace descriptors there.
- Never commit real access keys; create accounts with your IAM tooling and
  store credentials in 0600 files.
