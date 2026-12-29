# EN-09 least-privilege gate (RustFS 1.1.0 container)

Run the unit tests anywhere:

```
pytest tests/real/least_privilege/test_keyspace.py tests/real/least_privilege/test_s3_tap.py
```

Run LP-01..LP-10 against a real RustFS 1.1.0 container (docker required; image tag
and digest placeholders live in `versions.env`):

```
KVS3_ENABLE_REAL_RUSTFS=1 KVS3_RUSTFS_PULL=1 KVS3_REQUIRE_RUSTFS=1 \
KVS3_LP_OUT=artifacts/least_privilege \
pytest tests/real/least_privilege/test_least_privilege.py -v
```

`KVS3_REQUIRE_RUSTFS=1` (set by `.github/workflows/nightly-rustfs.yml`) makes a
missing docker daemon / image / container a failure instead of a skip.

Outputs in `KVS3_LP_OUT` (default temporary directory): `least_privilege.json`,
`calls.jsonl`, kvcat logs and `rustfs.log` (container logs copied at teardown).

## HEAD control mode

Set `KVS3_BIN_DIR` and `KVS3_IAM_DIR` to the HEAD binaries/policies and
`KVS3_HEAD_CONTROL=1` to archive `proof/red/RC-41.json` and `calls.jsonl` on
session finish.  To let LP-04/LP-05 fail on their own gaps instead of stopping at
LP-01, run a second pass with `KVS3_HEAD_PRESEED_EPOCH=1` (the fixture seeds
`_epoch/{bucket}.json`).  `proof/red/index.toml` is owned by EN-05; do not
edit it from this suite.
