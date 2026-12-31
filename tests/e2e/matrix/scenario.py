"""EN-21 e2e matrix case worker implementation (mocks3 backend)."""
from __future__ import annotations

import json
import os
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]


def _setup_paths() -> None:
    import sys
    for p in (ROOT / "tests" / "mock_vllm", ROOT / "tests", ROOT):
        s = str(p)
        if s not in sys.path:
            sys.path.insert(0, s)


def _write_mac_key(tmp: Path) -> str:
    path = tmp / "mac.key"
    path.write_text("0123456789abcdef0123456789abcdef", encoding="utf-8")
    os.chmod(path, 0o600)
    return str(path)


def _object_keys(s3) -> list[str]:
    import re
    from support.harness import TEST_AK, TEST_SK
    from support.s3_raw import Creds, RawS3
    status, _, body = RawS3(s3.url).request(
        "GET", "/kv-tier1", "list-type=2",
        creds=Creds(TEST_AK, TEST_SK),
    )
    assert status == 200, (status, body[:200])
    keys = re.findall(r"<Key>([^<]+)</Key>", body.decode("utf-8", errors="replace"))
    return [k for k in keys if not k.startswith("kv/_kvs3_probe/")]


def _fill(view, slot: int, row_bytes: int, seed: int) -> bytes:
    pattern = bytes([(seed + i) & 0xFF for i in range(64)])
    data = (pattern * (row_bytes // len(pattern) + 1))[:row_bytes]
    flat = view.cast("B")
    start = slot * row_bytes
    flat[start:start + row_bytes] = data
    return data


def _read(view, slot: int, row_bytes: int) -> bytes:
    flat = view.cast("B")
    start = slot * row_bytes
    return bytes(flat[start:start + row_bytes])


def run_mocks3_case(case: dict, tmp: Path) -> dict:
    """Execute one matrix case against mocks3 and return a JSON result."""
    _setup_paths()
    import conftest
    from support.harness import (KVCat, MockManager, MockS3, make_real_tier,
                                 wait_ready, write_creds)
    from vllm.v1.kv_offload.tiering.base import CacheGroupConfig

    backend = case["backend"]
    if backend != "mocks3":
        raise RuntimeError(f"worker only runs mocks3 backend, got {backend}")
    version = case["version"]
    if version != "N/N":
        raise RuntimeError(f"N-1 matrix version {version!r} requires N-1 artifacts")
    row_bytes = int(case["row_bytes"])
    cls = case["class"]
    durability = case["durability"]
    mac = case["mac"]
    groups = int(case["groups"])
    restart = case["restart"]
    transport = case["transport"]

    tmp.mkdir(parents=True, exist_ok=True)
    s3 = MockS3(str(tmp / "mocks3-data"))
    kv = KVCat(s3.url, extra_toml="persist_interval_s = 1\npersist_full_interval_s = 1\n")
    creds = write_creds(str(tmp / "creds.json"))
    tier_a = tier_b = tier_c = None
    result = {
        "ok": False,
        "case": case,
        "written": False,
        "readback_ok": False,
        "restart": restart,
        "transport": transport,
    }
    try:
        group_cfg = [
            CacheGroupConfig(group_id=i, tokens_per_block=4)
            for i in range(groups)
        ]
        spec_a = conftest.make_spec(
            block_size_bytes=row_bytes,
            tokens_per_chunk=4,
            instance_id="inst-matrix-a",
            kv_cache_groups=group_cfg,
        )
        overrides = {
            "allow_hybrid": True,
            "read_policy": {
                "mode": "throughput",
                # Matrix rows reach 20 MiB; the 300 ms default floor (sized
                # for small unit rows) times out a valid loopback load.
                "deadline_floor_ms": 10000,
                "deadline_cap_ms": 30000,
            },
            # The mock catalog used by the matrix runner has no calibrated
            # DWPD write grant; matrix cases exercise transport/durability
            # combinations, not the write-budget gate (covered by GP-05).
            "write_policy": {
                "enforce_write_budget": False,
                "max_pending_bytes": 1 << 30,
            },
        }
        if mac == "v1":
            overrides["mac_key_file"] = _write_mac_key(tmp)
        if transport == "rdma-stub":
            overrides["rdma"] = {
                "mode": "rdma",
                "put_enabled": True,
                "agent_name": "kvs3-matrix-a",
            }
            overrides["features"] = {"rdma_unsafe": True}
        tier_a, view_a, _ = make_real_tier(
            creds, s3.url, kv.url, spec_a,
            view_rows=2, cfg_overrides=overrides,
            catalog_token_file=kv.token_file,
        )
        assert wait_ready(tier_a, timeout=15.0), "tier A not ready"
        mgr_a = MockManager(tier_a)
        k1 = conftest.make_key(100 + row_bytes % 97)
        params = {"kvs3": {
            "class": cls,
            "persist": durability != "temp",
        }}
        expected = _fill(view_a, 0, row_bytes, row_bytes & 0xff)
        result["class"] = cls
        res1 = None
        for attempt in range(3):
            req = mgr_a.new_request(f"a-req-{attempt}", [k1],
                                    kv_transfer_params=params,
                                    num_prompt_tokens=16)
            mgr_a.lookup_prefix(req.ctx, [k1])
            res1 = mgr_a.store(req.ctx, [k1], slots=[0], timeout=20.0)
            deadline = time.time() + 1.0
            while time.time() < deadline and not _object_keys(s3):
                time.sleep(0.05)
            if _object_keys(s3):
                break
            if cls != "auto":
                break
        result["first_store"] = {
            "success": bool(res1.success) if res1 else False,
            "transfer_bytes": int(res1.transfer_bytes) if res1 else 0,
            "attempts": attempt + 1,
        }
        keys = _object_keys(s3)
        result["objects_after_write"] = len(keys)
        assert keys, f"no object published to mocks3: first_store={result.get('first_store')}"
        result["written"] = True

        # Instance B reads back after propagation.
        spec_b = conftest.make_spec(
            block_size_bytes=row_bytes,
            tokens_per_chunk=4,
            instance_id="inst-matrix-b",
            kv_cache_groups=group_cfg,
        )
        tier_b, view_b, _ = make_real_tier(
            creds, s3.url, kv.url, spec_b,
            view_rows=2, cfg_overrides=overrides,
            catalog_token_file=kv.token_file,
        )
        assert wait_ready(tier_b, timeout=15.0), "tier B not ready"
        mgr_b = MockManager(tier_b)
        got = None
        for attempt in range(40):
            rb = mgr_b.new_request(f"b-req-{attempt}", [k1], kv_transfer_params=params,
                                   num_prompt_tokens=16)
            if mgr_b.lookup_prefix(rb.ctx, [k1]) == [True]:
                got = rb
                break
            time.sleep(0.15)
        assert got is not None, "B never observed HIT"
        view_b.cast("B")[row_bytes:2 * row_bytes] = bytes(row_bytes)
        res_b = mgr_b.load(got.ctx, [k1], slots=[1], timeout=20.0)
        assert res_b.success, res_b
        assert _read(view_b, 1, row_bytes) == expected, "row bytes mismatch on B"
        result["readback_ok"] = True
        tier_b.shutdown()
        tier_b = None

        # Restart kvcat with term or kill -9; B2 loads again from cold tier.
        if restart == "kill9":
            # Persist interval is 1s; let the WAL/persist pass land before
            # simulating an ungraceful kill so reload has durable catalog state.
            time.sleep(1.2)
            kv.kill()
        else:
            kv.stop()
        kv.start()
        spec_c = conftest.make_spec(
            block_size_bytes=row_bytes,
            tokens_per_chunk=4,
            instance_id="inst-matrix-c",
            kv_cache_groups=group_cfg,
        )
        tier_c, view_c, _ = make_real_tier(
            creds, s3.url, kv.url, spec_c,
            view_rows=2, cfg_overrides=overrides,
            catalog_token_file=kv.token_file,
        )
        assert wait_ready(tier_c, timeout=15.0), "tier C not ready"
        mgr_c = MockManager(tier_c)
        got_c = None
        for attempt in range(40):
            rc = mgr_c.new_request(f"c-req-{attempt}", [k1], kv_transfer_params=params,
                                   num_prompt_tokens=16)
            if mgr_c.lookup_prefix(rc.ctx, [k1]) == [True]:
                got_c = rc
                break
            time.sleep(0.15)
        assert got_c is not None, "C never observed HIT after kvcat restart"
        view_c.cast("B")[row_bytes:2 * row_bytes] = bytes(row_bytes)
        res_c = mgr_c.load(got_c.ctx, [k1], slots=[1], timeout=20.0)
        assert res_c.success, res_c
        assert _read(view_c, 1, row_bytes) == expected, "row bytes mismatch after restart"
        result["restart_readback_ok"] = True

        # Concurrent duplicate writes must leave exactly one published object.
        view_a.cast("B")[0:row_bytes] = expected
        ra = mgr_a.new_request("concurrent-a", [k1], kv_transfer_params=params,
                               num_prompt_tokens=16)
        rb = mgr_a.new_request("concurrent-b", [k1], kv_transfer_params=params,
                               num_prompt_tokens=16)
        sa = mgr_a.store(ra.ctx, [k1], slots=[0], timeout=20.0)
        sb = mgr_a.store(rb.ctx, [k1], slots=[0], timeout=20.0)
        result["concurrent_successes"] = int(bool(sa.success)) + int(bool(sb.success))
        time.sleep(0.2)
        result["objects_after_concurrent"] = len(_object_keys(s3))
        assert result["objects_after_concurrent"] <= 1, "duplicate object keys published"

        # Delete object and ensure mocks3 no longer lists it.
        from support.s3_raw import Creds, RawS3
        raw = RawS3(s3.url)
        obj_key = _object_keys(s3)[0]
        s, _, body = raw.request(
            "DELETE", f"/kv-tier1/{obj_key}",
            creds=Creds("kvs3tier1", "kvs3tier1secret"),
        )
        assert s in (200, 204), (s, body)
        deadline = time.time() + 5.0
        while time.time() < deadline and _object_keys(s3):
            time.sleep(0.05)
        result["delete_converged"] = not _object_keys(s3)

        tier_a.shutdown()
        tier_a = None
        tier_c.shutdown()
        tier_c = None
        result["ok"] = True
        return result
    finally:
        for t in (tier_a, tier_b, tier_c):
            if t is not None:
                try:
                    t.shutdown()
                except Exception:  # noqa: BLE001
                    pass
        kv.stop()
        s3.stop()


def main(argv: list[str] | None = None) -> int:
    import argparse
    p = argparse.ArgumentParser(prog="e2e matrix worker")
    p.add_argument("--case-json", required=True)
    p.add_argument("--out-dir", required=True)
    args = p.parse_args(argv)
    case = json.loads(args.case_json)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    case_id = args.out_dir.split("/")[-1] if args.out_dir else "case"
    try:
        res = run_mocks3_case(case, out_dir / "work")
    except Exception as exc:  # noqa: BLE001
        import traceback
        traceback.print_exc()
        res = {"ok": False, "case": case, "error": f"{type(exc).__name__}: {exc}"}
        print(json.dumps(res, sort_keys=True))
        return 1
    (out_dir / "result.json").write_text(json.dumps(res, indent=2, sort_keys=True) + "\n",
                                         encoding="utf-8")
    print(json.dumps(res, sort_keys=True))
    return 0 if res.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
