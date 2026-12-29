# pyo3 upgrade plan (EN-15 handoff; not implemented)

Current workspace constraint is pyo3 0.23 (locked 0.23.5), affected by
RUSTSEC-2025-0020; the affected function is not called. Target: lowest minor
release with no unexempted advisory (>= 0.24.1) and keep `abi3-py312`.

## Steps for the Rust owner (unowned in this change)
1. Merge DP-01 first so `failures` is an integer tuple (independent of pyo3's
   default Vec<u8> conversion).
2. Bump `pyo3` in root `Cargo.toml`, run `cargo update -p pyo3` (locked), and
   migrate `allow_threads` (4 sites in `crates/kvs3-engine/src/lib.rs`),
   `downcast` (2 sites), `PyObject`, plus test `with_gil` /
   `prepare_freethreaded_python` usages.
3. Keep `extension-module` / `abi3-py312`; rebuild wheel; compare exported
   `_native` types field-by-field against §3.3.
4. Run `cargo deny --locked check advisories licenses bans sources` (GP-08) and
   `ci/hot_icount.py` per-key FFI check (<2% instruction increase). <!-- no-claim: 升级门槛说明，尚未执行 -->
5. If the upgrade is blocked, add a time-boxed exception in
   `ci/exceptions.toml` (scope cargo, owner, expires <=90 days) instead of a
   permanent ignore.

## Related delivered tooling
- `deny.toml`, `ci/exceptions.toml`, `ci/gen_exceptions.py`,
  `ci/check_sbom.py`, `scripts/generate_sbom.py`, `scripts/generate_legal.py`,
  `.github/dependabot.yml`, `.github/workflows/dependency-gate.yml`.
- Root `LICENSE`/`NOTICE`/`CHANGELOG.md` and `pyproject.toml` license fields
  are outside owned paths; release workflow attaches generated NOTICE and SBOM.
