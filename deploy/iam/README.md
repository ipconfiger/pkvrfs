# IAM policy templates

These are least-privilege JSON templates for the two RustFS/S3 accounts used by
kvs3 (the vLLM instance account and the kvcat account). They are valid IAM
policy documents as-is for the default naming scheme (`kv-*` data/temp buckets
and the `kvcat-meta` metadata bucket).

`deploy/rustfs/iam-init.sh` renders the `kv-*` placeholders to concrete data and
temp bucket names, creates/updates the policies and users, and writes account
credentials (mode 0600) without echoing secrets. Re-running it updates policies
but preserves existing keys; `--rotate` replaces them. `--migrate-epoch` adds
the temporary legacy `_epoch.json` read grant, and `--policy-dir DIR` switches
to another template directory such as `deploy/iam/archive` for emergency
rollback.

## Object key families and grants (R5_DEV_PLAN §3.1)

| Key family (key inside bucket) | Bucket | Instance account | kvcat account |
|---|---|---|---|
| `kv/{ns16}/{h0h1}/{h2h3}/{hash64}-g{group}.kv` | data / temp | Get, Put, Abort | Get, Delete |
| `kv/_kvs3_probe/{inst16}` | data | Get, Put | Get, Delete |
| `_ns/{ns16}.json` | data | Get, Put | Get |
| `_epoch/{bucket}.json` | meta | — (engine uses kvcat `GET /v1/epoch`) | Get, Put |
| `_epoch.json` (legacy) | meta | — | Get only during migration (`--migrate-epoch`) |
| `kvcat-meta/{bucket}/{ns16}/state-latest.zst`, `.../wal/*.zst` | meta | — | Get, Put, Delete |
| `kvcat-meta/{bucket}/{ns16}/snap-latest` (v1) | meta | Get | Get, Put, Delete |
| `kvcat-meta/{bucket}/{ns16}/v2/*` | meta | only `v2/snap-latest` Get | Get, Put, Delete |
| `kvcat-meta/{bucket}/LEASE` | meta | — | Get, Put (Delete explicitly denied) |
| `kvcat-meta/{bucket}/RULES` | meta | — | Get, Put (Delete explicitly denied) |
| `kvcat-meta/{bucket}/_probe/{nonce16}` | meta | — | Get, Put, Delete |
| `kvcat-meta/{bucket}/v1-frozen/{ns16}/*` | meta | — | Get, Put, Delete |
| `seg2/...` | data | not granted until R5.5 | not granted until R5.5 |
| `seg/*` (v1) | data | Put, Delete (opt-in `features.segment_v1_unsafe`) | — |

Both accounts retain unconditional `ListBucket` on data buckets (so a missing
object returns 404 rather than 403); only kvcat has `ListBucket` on the
metadata bucket. ListBucket must not carry an `s3:prefix` condition.

Notes:

- `kvcat-meta/{bucket}/*` contains `LEASE` and `RULES`, which must not be
  deletable. `kvcat-policy.json` therefore adds an explicit `Deny` on
  `s3:DeleteObject` for `kvcat-meta/kvcat-meta/*/LEASE` and `.../RULES`
  (RustFS evaluates Deny before Allow).
- kvcat no longer has `PutObject` on `kv/*` or `_ns/*` (production code does
  not write there); the instance account no longer has access to `_epoch/*` or
  the pre-R3 `????????????????/snap-latest` layout.
- The metadata bucket must not be configured as a lockless bucket.

## Template placeholders

| Placeholder | Meaning | Template value |
|---|---|---|
| `kvcat-meta` (bucket part of ARN) | kvcat metadata bucket (must equal `kvcat_meta_bucket`/`catalog_meta_bucket`) | `kvcat-meta` |
| `kvcat-meta/` (key prefix) | metadata object key prefix (fixed layout) | `kvcat-meta/` |
| `kv-*` | data and temp bucket names; `iam-init.sh` replaces with each concrete bucket | `kv-*` |

## Parameterizing manually

`iam-init.sh` performs these substitutions automatically. For manual policy
editing, replace each `kv-*` bucket component with the concrete bucket name(s)
(keeping object prefixes `kv/*`, `_ns/*`, `kvcat-meta/` intact), and if the
metadata bucket is renamed replace only the bucket component of
`arn:aws:s3:::kvcat-meta`, not the `kvcat-meta/` key prefix.

## Rollback and migration

- Old R5.0-baseline policies are archived as
  `deploy/iam/archive/{instance,kvcat}-policy-7cf9893e36.json`. After
  tightening, a 403 can be rolled back within a minute with
  `deploy/rustfs/iam-init.sh --policy-dir deploy/iam/archive`.
- Before switching to the tightened policies, run the old layout once through a
  full persist so no state remains only at `kvcat-meta/{ns}/state-latest.zst`.
  During the legacy epoch migration window, add `--migrate-epoch` to
  `iam-init.sh` (temporary Get on `_epoch.json`), then rerun without the flag to
  revoke it.
- Never commit real access keys; account credentials are written by
  `iam-init.sh` to 0600 files (default `/etc/kvs3/creds.json` and
  `/etc/kvs3/kvcat.env`).