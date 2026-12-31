# EN-21 e2e matrix

`factors.toml` declares factors and forbid rules; `scripts/e2e_matrix.py --write`
generates the deterministic covering arrays (`cases.json`: full matrix and the
PR subset fixing backend=mocks3/version=N/N). `--check` verifies all valid pairs
are covered and cases.json matches generator output.

## Runner (implemented)

- `tests/e2e/matrix/test_matrix.py` consumes `cases.json` (`pr_subset` by
  default; `KVS3_E2E_MATRIX_FULL=1` runs `full`). Each mocks3 case runs a real
  `RustFSKVTier` against `mocks3` + `kvcat` via
  `tests/e2e/matrix/scenario.py`/`worker.py`: write (class/row_bytes/mac/groups),
  second instance readback, kvcat restart (`term`/`kill9`), delete convergence,
  and duplicate concurrent writes.
- `transport=rdma-stub` cases run in a subprocess with `LD_LIBRARY_PATH` set to
  the workspace debug directory so the engine `dlopen`s `libnixl_capi.so` from
  the workspace-member `crates/kvs3-nixl-stub` (auto-built by
  `tests/support/nixl_stub.py`). mocks3 implements `x-rustfs-nixl-*` header
  handling and the `rdma_sim` delivery rules (`deliver`, `ignore`, `refuse`,
  `late_write`, `partial_500`, `short`) via `/_mock/rdma_sim` and fault-rule
  `"rdma"` overrides; payloads move with `process_vm_readv`/`process_vm_writev`.
- rustfs cases skip with an explicit reason unless a RustFS matrix environment
  is configured; N-1 `version` cases skip because this runner has HEAD artifacts.

PR e2e workflow CLI:

    cargo build -p kvs3-nixl-stub
    python -m pytest tests/e2e/matrix -q

Long/soak deterministic short-mode runner: `tests/e2e/long/runner.py`
(`python -m tests.e2e.long.runner --short`) and `tests/e2e/long/test_long.py`
cover KPI-10 prefix reuse, KPI-48 retention boundary and KPI-11 rate-limited
replay invariants; `--full` uses the GN-11 100k-prefix/10-minute parameters.

`tests/contract/test_en21_matrix.py` still validates pairwise coverage and
generator determinism, and the README keeps the `x-rustfs-nixl`/`dlopen`
contract notes.
