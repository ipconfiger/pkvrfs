# proof/ceilings

Storage ceiling calibration results (EN-13).  Directory layout:
`proof/ceilings/<env>/ceilings.json`, where `<env>` is the 16-hex environment
fingerprint from `proof/env/<env>.json`.

**Status: no ceiling measurement has been run in this change.**  The schema and
attribution rules are recorded here; populate `ceilings.json` only from a real
five-layer run.  Do not cite placeholder values as measured.

## Layers

| Layer | Measurement | Limit factor |
|---|---|---|
| L0 | on storage host: `fio --readonly --direct=1 --rw=read --bs=2m` on existing shard files | disk + PCIe |
| L1 | on storage host: `nullrecv --s3` against loopback RustFS | RustFS + EC decode |
| L2 | client `nullrecv` against `benchpeer` on storage host | NIC/kernel/switch |
| L3 | engine against `benchpeer` | engine |
| L4 | engine against RustFS | combined |

## Attribution rules

- `L2 < 10.35 GB/s` → investigate network.
- `L1 < 10.35 GB/s` while L0 is sufficient → investigate RustFS parameters.
- `L3 < 0.92 * L2` → attribute to engine.
- `L4 < 0.92 * min(L1, L2)` → attribute to interaction (permits, concurrency, ordering).
- R-02 override: KPI-01 is judged against `0.92 * min(L1, L2)`.

## Result record (schema)

```json
{
  "schema": "kvs3-ceilings/1",
  "env": "<16-hex>",
  "build_id": "<commit>",
  "measured_at": "",
  "status": "not-run",
  "layers": {
    "L0": {"throughput_bytes_per_s": null, "runs": []},
    "L1": {"throughput_bytes_per_s": null, "runs": []},
    "L2": {"throughput_bytes_per_s": null, "runs": []},
    "L3": {"throughput_bytes_per_s": null, "runs": []},
    "L4": {"throughput_bytes_per_s": null, "runs": []}
  },
  "attribution": null
}
```

Validity: each layer measured at least 3 times with coefficient of variation <3%
and `L4 <= min(L1, L2) * 1.03`; otherwise the measurement method is invalid.

## Related

- RustFS A/B plan: `deploy/rustfs/AB.md`
- Doctor: `scripts/kvs3_doctor.py` (read-only; exits 0/1/70/78)
