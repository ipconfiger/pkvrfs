# NIXL stub handoff (EN-21)

`crates/kvs3-nixl-stub` is a workspace member built as the `libnixl_capi.so`
cdylib (20 exported C ABI symbols, plan-file fault injection, call log with
paired register/deregister entries, `process_vm_writev`-compatible metadata).

- `deploy/nixl/symbols.txt`: all 20 symbols loaded by `crates/kvs3-engine/src/rdma.rs`
  (checked by `tests/contract/test_en18_29_handoff.py` and the stub exports).
- `deploy/nixl/delivery-rules.toml`: six delivery simulation rules (deliver,
  ignore, refuse, late_write, partial_500, short) implemented by
  `crates/kvs3-mocks3/src/rdma_sim.rs` and selectable through the mocks3
  `/_mock/rdma_sim` admin endpoint or a fault rule's `"rdma"` field.

## Running the engine dlopen path

`tests/e2e/matrix/test_matrix.py` runs `transport=rdma-stub` cases in a
subprocess with `LD_LIBRARY_PATH` pointing at the workspace debug directory
containing `libnixl_capi.so`. The test builds the stub automatically when the
library is missing (`tests/support/nixl_stub.py`):

    cargo build -p kvs3-nixl-stub
    python -m pytest tests/e2e/matrix -q

The worker creates a real `RustFSKVTier` with `rdma.mode=rdma` and
`features.rdma_unsafe=true`; the engine `dlopen`s the stub, registers the slot
region, sends signed `x-rustfs-nixl-*` headers, and mocks3 writes/reads the
payload through `process_vm_writev`/`process_vm_readv`. The test asserts the
stub call log contains `create_configured_agent`, `register_mem` and
`deregister_mem`.
