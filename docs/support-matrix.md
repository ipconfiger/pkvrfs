# kvs3 support matrix (EN-30)

Generated from ci/support.toml by ci/gen_support_matrix.py. Cells marked
"not-run" have no recorded nightly green result yet; do not read them as
evidence of support.

| Component | Version/layout | Gate | Last green | Note |
|---|---|---|---|---|
| vLLM | 0.35.0 | GN-01 | not-run | real manager contract suite |
| RustFS | 1.1.0 | GN-02 | not-run | baseline release; least-privilege gate |
| RustFS | 1.0.7 | GN-02 | not-run | compat mode (KVS3_RUSTFS_COMPAT_1_0=1) |
| Python | 3.12 | GP-03 | not-run | manylinux abi3 wheel build/readback |
| Python | 3.14 | GP-02 | not-run | CI test interpreter (vLLM runtime) |
| kvcat/engine protocol | N/N-1 | GN-10 | not-run | upgrade compatibility matrix (EN-31) |
| kvcat state format | v1/v2 | GN-10 | not-run | export-v1 / shadow migration |
