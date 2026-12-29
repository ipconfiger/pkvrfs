# proof/env

Environment fingerprints produced by `hoststat fingerprint --out-dir proof/env`.
The file name is `<env>.json`, where `env` is the first 16 hex characters of
SHA-256 over the canonical (sorted keys, no whitespace) JSON record.

Per verification.md §2.2 the record stores CPU model/microcode, cores, NUMA
nodes, governor, turbo, kernel release/cmdline, NIC model/firmware/speed/MTU/
queues/IRQ-affinity hash, tcp_rmem/tcp_wmem/congestion control, THP,
/dev/shm capacity, RustFS version/env hash and disk models/count. Hostname,
addresses and serial numbers are intentionally excluded.

Regenerate on the measurement host:

    target/release/hoststat fingerprint --out-dir proof/env

Any fingerprint change invalidates existing baselines; re-measure under the
new `env` id.

Optional host environment tags: set `KVS3_RUSTFS_VERSION` and
`KVS3_RUSTFS_ENV_FILE` (path to the RustFS environment file) before running
`hoststat fingerprint`; the file hash is recorded as `rustfs_env_sha256`.
