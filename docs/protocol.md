# Protocol

kvcat HTTP/1.1 JSON routes (all also implemented by the test fake):

- `GET /v1/ns/{ns}/snapshot` → seq, keys, fuse16 filter snapshot.
- `GET /v1/ns/{ns}/delta?since=seq` → adds/removes; 410 too_far_behind.
- `POST /v1/ns/{ns}/claim` → granted | exists | busy | tombstoned.
- `POST /v1/ns/{ns}/publish` → published/skipped.
- `POST /v1/ns/{ns}/report` → access/absent/corrupt/frontier, returns frontier counts.
- `POST /v1/ns/{ns}/register` → ok | 409 mismatch{fields}.
- `POST /v1/instances/{id}/heartbeat` → grants, enabled flags, epoch, epoch_ok.
- `GET /v1/healthz`, `GET /metrics`, admin flags/epoch bump/ns retire.

Object metadata headers: `x-amz-meta-kv-fmt/ns/key/len/xxh3/pos/parent/writer/class[/mac]`.

mocks3 admin routes under `/_mock/`: healthz, reset, faults (POST/GET/DELETE),
crash, usage, write_bytes, objects, stats, snapshot. Fault rules may be combined; all matching
rules are merged.
