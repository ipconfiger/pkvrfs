# mocks3 fidelity fixtures

These fixtures pin the mock S3 error response shape (MS-06).

- `sample_404.xml` and `sample_bad_name.xml` are mocks3 golden samples used by
  unit tests in `crates/kvs3-mocks3/src/rustfs_rules.rs`. They are **not**
  recordings from RustFS.
- `recorded/` is populated by `tests/mocks3/record_fixtures.py` against a real
  RustFS 1.1.0 endpoint. The recorder creates the bucket and the If-Match target
  object first, uses a real low-privilege account for `access_denied`, records
  status/headers/normalized body plus `manifest.json`, and validates the
  expected status/code for every case (404/403/400/412). It exits 78 when no
  endpoint/credentials are configured.
- `tests/mocks3/test_recorded_fixtures.py` replays the recorded manifest
  against mocks3 and compares status/code/body, and skips explicitly when no
  recording is present. Run the recorder on a machine with RustFS and commit
  `fixtures/recorded/` to replace the skipped parity check with real evidence.
