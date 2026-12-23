# Protocol

Transport: all data-plane (S3) and control-plane (kvcat) protocols below run over HTTP/1.1
on TCP. The RDMA data path (ST-4) is not implemented; `release_token` is always 0 and
`await_releases` is a no-op today. A GET streams the response body directly into the vLLM
slot after header validation (single kernel socket→user copy, streaming xxh3, no user-space
body buffer).

kvcat HTTP/1.1 JSON routes (all also implemented by the test fake). Unless noted,
routes require `Authorization: Bearer <data token>` (admin routes use the admin token);
`/v1/healthz` and `/metrics` are unauthenticated.

- `GET /v1/ns/{ns}/snapshot` → seq, keys, fuse16 filter snapshot.
- `GET /v1/ns/{ns}/delta?since=seq` → adds/removes; 410 too_far_behind.
- `POST /v1/ns/{ns}/claim` → granted | exists | busy | tombstoned (claim TTL covers write job).
- `POST /v1/ns/{ns}/claim/release` → releases previously granted claims for `owner`/`keys`;
  used on cancelled/timed-out write paths.
- `POST /v1/ns/{ns}/publish` → published/skipped.
- `POST /v1/ns/{ns}/report` → access/absent/corrupt/frontier, returns frontier counts.
- `POST /v1/ns/{ns}/register` → ok | 409 mismatch{fields}.
- `POST /v1/instances/{id}/heartbeat` → grants, enabled flags, epoch, epoch_ok.
- `GET /v1/epoch` → `{"epoch": N}` (fenced instances poll this before becoming ready).
- `GET /v1/healthz`, `GET /metrics` (no auth).
- Admin routes (admin Bearer token):
  - `POST /v1/admin/instances/{id}/flags` with `{"read_enabled": bool, "write_enabled": bool}`;
    returns status and effective flags; 404 for unknown instance.
  - `POST /v1/admin/epoch/bump` → increments and persists the epoch, returns `{"epoch": N}`
    (503 if persistence fails).
  - `POST /v1/admin/ns/{ns}/retire` → tombstones namespace objects and returns counts.

Epoch persistence uses the kvcat meta bucket: the R3 layout partitions it by data bucket
(`_epoch/<s3_bucket>.json`, with legacy `_epoch.json` migrated on upgrade; see
docs/migration-r3.md). Meta snapshots/state live under `kvcat-meta/` and per-bucket
prefixes; the kvcat IAM policy grants ListBucket on the meta bucket and read/write on
`_epoch/*`, `kvcat-meta/*`, and `kv-*/*`.

Object metadata headers: `x-amz-meta-kv-fmt/ns/key/len/xxh3/pos/parent/writer/class[/mac]`.

mocks3 admin routes under `/_mock/`: healthz, reset, faults (POST/GET/DELETE),
crash, usage, write_bytes, objects, stats, snapshot. Fault rules may be combined; all matching
rules are merged.
