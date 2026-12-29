# EN-21 e2e matrix

`factors.toml` declares factors and forbid rules; `scripts/e2e_matrix.py --write`
generates the deterministic covering arrays (`cases.json`: full matrix and the
PR subset fixing backend=mocks3/version=N/N). `--check` verifies all valid pairs
are covered and cases.json matches generator output.

Not implemented here (unowned paths): `tests/e2e/matrix` runner and
`tests/e2e/long`, and `crates/kvs3-nixl-stub` (20 NIXL C ABI symbols + delivery
simulation). Those are handoff items; matrix generator only guarantees coverage.
