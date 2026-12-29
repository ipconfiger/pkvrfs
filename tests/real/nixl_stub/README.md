# NIXL stub handoff (EN-21)

The `crates/kvs3-nixl-stub` cdylib (20 exported C ABI symbols, plan-file fault
injection, `process_vm_writev` delivery simulation) is outside owned paths and
is not implemented. This directory records the contract fixtures:

- `deploy/nixl/symbols.txt`: all 20 symbols loaded by `crates/kvs3-engine/src/rdma.rs`
  (checked by `tests/contract/test_en21_nixl_fixture.py` against the read-only engine source).
- `deploy/nixl/delivery-rules.toml`: six delivery simulation rules (deliver,
  ignore, refuse, late_write, partial_500, short).

No live RDMA/NIXL test was run in this change.
