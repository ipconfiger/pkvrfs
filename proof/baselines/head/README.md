# HEAD baselines (kvcat / kvs3-loadgen)

Layout: `<env>/<scenario>.json`, where `<env>` is the 16-hex environment id from
`proof/env/<env>.json` and every result record uses the `kvs3-result/1` schema
with `build_id` equal to the HEAD commit. The local baseline environment is
`93314f00459e0b12` (loopback; values are not for external claims).

Files here produced by EN-07 (2026-12-29, HEAD `4533f842c8d1813f2e0aa644b9ba9bcb72a6bd03`,
release binaries, local loopback):

| file | scenario | measured values |
|---|---|---|
| `93314f00459e0b12/kvcat-400k-load.json` | 400k objects loaded, 100 instances, 10 s drive | claim p99 1.547 ms (n=3), snapshot success 1.000 p99 0.98 ms (n=100), kvcat VmHWM 873,738,240 B, drive startup_s 0.494, delta_visible p99 88.8 ms |
| `93314f00459e0b12/kvcat-1m-load.json` | 1M objects loaded, 100 instances, 10 s drive | kvcat snapshot-ready 7.54 s after start, claim p99 2.145 ms (n=3), snapshot success 1.000 p99 2.052 ms (n=100), kvcat VmHWM 2,250,817,536 B, drive startup_s 0.496, delta_visible p99 89.6 ms |

`kvs3-loadgen gen-state` measurements taken on the same machine (release build unless noted):

| objects | format | wall time | peak RSS | output bytes | bytes/object |
|---:|---|---:|---:|---:|---:|
| 100,000 (debug) | v1 zstd(JSON) | 2.105 s | 11,544 KiB | 10,227,003 | 102.3 |
| 1,000,000 (debug) | v1 zstd(JSON) | 21.023 s | 11,596 KiB | 102,283,403 | 102.3 |
| 10,000,000 (release) | v1 zstd(JSON) | 26.916 s | 8,208 KiB | 1,022,303,843 | 102.2 |

`gen-state --format v1` writes actual `child_count` and empty `claims`/`frontier`
through `PersistedNsState<StreamObjs, StreamChildCounts>` so memory stays
constant (EN07-2 asserts JSON equality with kvcat's own `encode_zstd_json`).

## Reproducing the scale scenarios

Generate a state object and start the virtual store:

```sh
target/release/kvs3-loadgen gen-state --format v1 --objects 400000 \
  --out /tmp/vs3/meta/kvcat-meta/kv/ns/state-latest.zst
target/release/kvs3-loadgen vs3 --listen 127.0.0.1:9100 --data-dir /tmp/vs3 \
  --capacity 450000 --present 0..400000 --ns ns
```

KVcat config for scale runs (template-compatible):

```toml
listen = "127.0.0.1:7070"
s3_endpoint = "http://127.0.0.1:9100"
s3_bucket = "kv"
kvcat_meta_bucket = "meta"
insecure = true
usage_source = "mock"
write_meter_source = "mock"
total_bytes = 1000000000000000
persist_interval_s = 1
persist_full_interval_s = 2
snapshot_build_interval_ms = 100
```

Start `kvcat`, wait for `/v1/ns/ns/snapshot?format=json` to return 200, then:

```sh
target/release/kvs3-loadgen drive --kvcat http://127.0.0.1:7070 \
  --s3 http://127.0.0.1:9100 --ns ns --instances 100 --duration-s 10 \
  --scale 1.0 --heartbeat-hz 1 --capacity 450000 --start 400000 \
  --rss-pid <kvcat-pid> --out result.json
```

For 1M use `--objects 1000000`, `--capacity 1050000`, `--present 0..1000000`,
and `--start 1000000`. Stop kvcat with SIGTERM so shutdown flushes full state,
then audit with:

```sh
target/release/kvs3-loadgen audit --s3 http://127.0.0.1:9100 --ns ns \
  --window-s 0.5 --head-sample 1.0 --out audit.json
```

`audit` exits 0 clean, 1 divergence, 2 unable to complete (e.g. LIST error).

## Red archives (EN-07, RC-25 / RC-26)

- `proof/red/RC-26.json` is a real measurement on the current HEAD binary with a
  scaled config: 1M objects (from `gen-state`), 10 publishes/s, 30 `/snapshot`
  requests over 30 s. 4/30 succeeded (13.3%), 26 returned 503, p99 2040 ms.
  Assertion `success_ratio >= 0.999` fails (red confirmed).
- `proof/red/RC-25.json` is a real 1M-object run on the current HEAD binary:
  1,000,000 durable objects published in 4,096-object batches (3.96 s), SIGTERM
  (2.56 s shutdown, 47.2 MB state object), restart snapshot serving 1M keys in
  5.22 s (healthz 200 in 0.05 s). The current tree (`4533f84`) already contains
  the CP-02 v1-state slim/read-limit changes, so the RC-25 assertion passes here;
  it is not red on this binary. To archive the true red per the EN-07 design
  ("HEAD" = pre-CP-02 artifact commit `7cf9893e36`), build `kvcat` from that
  baseline artifact and run the same publish/restart flow; the 130 MB state is
  then rejected by the old 64 MiB GET limit and the old loader retries for ~211 s
  before exiting 2.

### Full-size RC-26 on the real machine

1. Generate 3M objects with `gen-state --objects 3000000` into the vs3 meta
   state path (or publish 3M objects in batches as in RC-25) and start vs3 with
   `--capacity 3100000 --present 0..3000000`.
2. Start kvcat with the config above, wait until snapshot keys == 3,000,000.
3. Publish one new object 10 times/s for the duration of the snapshot run.
4. Request `/v1/ns/ns/snapshot` once per second for 300 samples; record HTTP 200
   ratio and p99 latency into a `kvs3-result/1` record with
   `asserts=[{"id":"RC-26","op":">=","limit":0.999,"pass":...}]`.
## Engine benchmark baselines (EN-06)

Produced by `crates/kvs3-bench/py/engine_bench.py` against the same HEAD
release wheel on this development host (`path="loopback"`; not a 100GbE
claim). Environment: `proof/env/86c3c512d3026cb6.json`.

| file | scenario | measured values |
|---|---|---|
| `86c3c512d3026cb6/get-512x20m-1job-first.json` | 512×20 MiB first pass (unpopulated /dev/shm mapping) | 2.733 GB/s, 5121.9 minflt/row |
| `86c3c512d3026cb6/get-512x20m-1job-steady.json` | 512×20 MiB steady (warmup 10 s, measure 30 s, repeat 1) | 7.290 GB/s, RC-04 ≥10.35 GB/s fails (archived in `proof/red/RC-04.json`) |
| `86c3c512d3026cb6/blackhole-1ep.json` | 128×20 MiB blackhole-1ep (8 requests after 1 s) | extra wait p99 446.9 ms vs limit 44.5 ms, RC-79 fails (archived in `proof/red/RC-79.json`) |

For a remote zero-copy peer (100GbE pair), start `benchpeer` on the peer host
(it prints a warning because it serves without authentication) and pass its
address to the driver:

    target/release/benchpeer --listen 0.0.0.0:9100 --row-bytes 20971520 --workers 8
    python3 crates/kvs3-bench/py/engine_bench.py --scenario get-512x20m-1job \
      --path 100gbe --peer-addr <peer-host>:9100 --repeat 10 ...

The remote peer's per-thread CPU is read from `GET /_peer/stats` (the peer
exposes its `/proc/self/task` counters); local loopback uses `hoststat`.

When the peer is remote, run the 5 s nullrecv self-check on the peer host
against its loopback address and pass the measured throughput to the driver:

    # on peer host
    target/release/nullrecv --target 127.0.0.1:9100 --connections 64 --seconds 5 --json
    # on client host
    python3 crates/kvs3-bench/py/engine_bench.py ... --path 100gbe \
      --peer-addr <peer-host>:9100 --peer-selfcheck-throughput <throughput_bytes_per_s>
