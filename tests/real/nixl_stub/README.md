# NIXL stub handoff (EN-21)

The `crates/kvs3-nixl-stub` cdylib (20 exported C ABI symbols, plan-file fault
injection, `process_vm_writev` delivery simulation) is outside owned paths and
is not implemented. This directory records the contract fixtures:

- `deploy/nixl/symbols.txt`: all 20 symbols loaded by `crates/kvs3-engine/src/rdma.rs`
  (checked by `tests/contract/test_en21_nixl_fixture.py` against the read-only engine source).
- `deploy/nixl/delivery-rules.toml`: six delivery simulation rules (deliver,
  ignore, refuse, late_write, partial_500, short).

No live RDMA/NIXL test was run in this change.

## Stub crate (owned, requires root Cargo.toml member addition)

`crates/kvs3-nixl-stub/` now exists with a standalone cdylib/rlib exporting
all 20 symbols, a plan-file fault injector, call log (pairing assertions),
metadata JSON with registered regions, and unit tests. It intentionally has its
own `[workspace]` table because root `Cargo.toml` is unowned in this change;
the workspace owner should remove `[workspace]` and add
`"crates/kvs3-nixl-stub"` to `members`. Build/test standalone:

    cargo test --manifest-path crates/kvs3-nixl-stub/Cargo.toml --offline
    cargo build --release --manifest-path crates/kvs3-nixl-stub/Cargo.toml
    # produces target/release/libnixl_capi.so
