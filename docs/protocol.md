# Protocol

Transport: all control-plane (kvcat) protocols run over HTTP/1.1 on TCP. The S3 data path is
switchable via `rdma.mode` / `KVS3_TRANSPORT_MODE` (`http` default / `get` / `rdma`). HTTP GET
streams directly into the vLLM slot after header validation (single kernel socket→user copy,
streaming xxh3, no user-space body buffer).

Optional RDMA GET (RustFS NIXL wire protocol, default off via `rdma.enabled`): client adds
signed headers `x-rustfs-nixl-agent`, `x-rustfs-nixl-metadata` (base64 of NIXL local metadata)
and `x-rustfs-nixl-buffer` (`<dram|vram>:<device>:<address>:<length>`, host slots use
`dram:0:0x<addr>:<len>`). On success RustFS replies with empty body (`Content-Length: 0`),
`x-amz-rdma-reply: 200` (or `206` for ranged GET), `x-amz-rdma-bytes-transferred: <n>` and the
normal `x-amz-meta-kv-*` metadata; bytes are already in the slot, so the client verifies
`bytes-transferred == row_bytes` and recomputes xxh3/MAC over the slot. If `x-amz-rdma-reply`
is omitted the server streamed a normal HTTP body and the client validates it as usual; if the
server declines (`x-amz-rdma-reply: 501` or S3 error) the engine retries once over plain HTTP.
Uncertain RDMA outcomes (timeout/connection/5xx after headers were sent) fail the key and return
a `release_token`, delivered through `deferred_release` only after the transfer timeout + margin
(`released_tokens()`) and awaited by `await_releases()` on drain/shutdown.

Safe RDMA PUT (`rdma.mode=rdma`): direct RDMA PutObject is never used (a declined/empty-body
PutObject would become a 0-byte object). Instead each object is staged with
`CreateMultipartUpload` over HTTP (carrying `x-amz-meta-kv-*`), then one empty-body
`UploadPart?partNumber=1&uploadId=...` carrying the signed `x-rustfs-nixl-*` headers
(source = slot region, object size = buffer length) and NIXL READ from the slot, verifying
`x-amz-rdma-reply: 200`, `x-amz-rdma-bytes-transferred == row_bytes` and an ETag, then
`CompleteMultipartUpload` over HTTP. Missing reply/501/bytes mismatch/missing ETag/4xx →
best-effort AbortMultipartUpload + normal HTTP PutObject fallback (object key never sees a 0-byte
write). Uncertain UploadPart (timeout/IO/5xx) waits `transfer_timeout_ms + release_margin_ms`
inside the job (slot kept alive) before abort/fallback or cancellation; Complete 5xx/timeout is
treated as uncertain and not retried (returns FAIL_TRANSIENT) to avoid duplicate writes. PUT
never carries `release_token`.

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
