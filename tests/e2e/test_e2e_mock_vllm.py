import json
import time
import urllib.request
from pathlib import Path

import pytest

from conftest import make_key, make_spec, ROW_BYTES, TOKENS_PER_CHUNK
from support.harness import (KVCat, MockManager, MockS3, free_port, make_real_tier, tier_kwargs,
                             wait_ready, write_creds)


@pytest.fixture
def env(tmp_path):
    data_dir = tmp_path / "mocks3-data"
    s3 = MockS3(str(data_dir))
    kv = KVCat(s3.url)
    creds = write_creds(str(tmp_path / "creds.json"))
    try:
        yield SimpleEnv(s3=s3, kv=kv, creds=creds, tmp=tmp_path)
    finally:
        kv.stop()
        s3.stop()


class SimpleEnv:
    def __init__(self, s3, kv, creds, tmp):
        self.s3 = s3
        self.kv = kv
        self.creds = creds
        self.tmp = tmp

    def tier(self, instance_id="inst-a", **overrides):
        spec = make_spec(instance_id=instance_id)
        overrides.setdefault("catalog_token_file", self.kv.token_file)
        return make_real_tier(self.creds, self.s3.url, self.kv.url, spec, **overrides)


def fill_row(view, slot, byte, row_bytes=ROW_BYTES):
    for i in range(row_bytes):
        view[slot, i] = byte


def row_bytes(view, slot, n=ROW_BYTES):
    return bytes(int(view[slot, i]) for i in range(n))


def zero_rows(view, slots, n=ROW_BYTES):
    for slot in slots:
        assert row_bytes(view, slot, n) == bytes(n)


def test_e2e_01_write_read_same_bytes(env):
    tier_a, view_a, _ = env.tier("inst-a")
    assert wait_ready(tier_a), "instance A not ready"
    mgr_a = MockManager(tier_a)
    k1, k2 = make_key(1), make_key(2)
    req = mgr_a.new_request("a-req", [k1, k2], kv_transfer_params={"kvs3": {"class": "shared"}},
                            num_prompt_tokens=16)
    assert req.rc.receives_stores is True
    fill_row(view_a, 0, 0x11)
    fill_row(view_a, 1, 0x22)
    res = mgr_a.store(req.ctx, [k1, k2], slots=[0, 1])
    assert res.success is True, res
    assert res.transfer_bytes == 2 * ROW_BYTES
    # Objects were published and visible in mocks3.
    time.sleep(0.2)
    objs = env.s3.admin_get("/_mock/objects?bucket=kv-tier1")
    keys = [o["key"] for o in objs["objects"] if not o["key"].startswith("kv/_kvs3_probe/")]
    assert len(keys) == 2
    assert all(k.startswith("kv/") and "//" not in k for k in keys)

    # Second instance, same model_fp, reads back from the cold tier.
    tier_b, view_b, _ = env.tier("inst-b")
    assert wait_ready(tier_b), "instance B not ready"
    mgr_b = MockManager(tier_b)
    got = None
    for attempt in range(40):
        rb = mgr_b.new_request(f"b-req-{attempt}", [k1, k2],
                               kv_transfer_params={"kvs3": {"class": "shared"}},
                               num_prompt_tokens=16)
        hits = mgr_b.lookup_prefix(rb.ctx, [k1, k2])
        if hits == [True, True]:
            got = rb
            break
        time.sleep(0.25)
    assert got is not None, "instance B never observed HIT after delta propagation"
    zero_rows(view_b, [0, 1])
    res_b = mgr_b.load(got.ctx, [k1, k2], slots=[0, 1])
    assert res_b.success is True, res_b
    assert res_b.transfer_bytes == 2 * ROW_BYTES
    assert row_bytes(view_b, 0) == row_bytes(view_a, 0)
    assert row_bytes(view_b, 1) == row_bytes(view_a, 1)
    # Metrics report bytes for both instances.
    assert tier_a.get_stats().metrics.get("filter_keys") is not None
    tier_a.shutdown()
    tier_b.shutdown()


def wait_prefix_hits(mgr, keys, params, max_attempts=40, npt=16):
    for attempt in range(max_attempts):
        r = mgr.new_request(f"probe-{attempt}-{time.monotonic_ns()}", keys,
                            kv_transfer_params=params, num_prompt_tokens=npt)
        hits = mgr.lookup_prefix(r.ctx, keys)
        if hits == [True] * len(keys):
            return r
        time.sleep(0.15)
    return None


def test_e2e_03_namespace_isolation(env):
    tier_a, view_a, _ = env.tier("inst-a")
    assert wait_ready(tier_a)
    mgr_a = MockManager(tier_a)
    k1 = make_key(7)
    req = mgr_a.new_request("a1", [k1], kv_transfer_params={"kvs3": {"class": "shared"}},
                            num_prompt_tokens=16)
    fill_row(view_a, 0, 0x33)
    assert mgr_a.store(req.ctx, [k1], slots=[0]).success is True
    time.sleep(0.2)
    # Different model_fp -> different ns_id, never observes HITs.
    tier_c, view_c, _ = env.tier("inst-c", cfg_overrides={"namespace": {"model_fp": "fedcba9876543210"}})
    assert wait_ready(tier_c)
    assert tier_c.ns_id != tier_a.ns_id
    mgr_c = MockManager(tier_c)
    probe = mgr_c.new_request("c1", [k1], kv_transfer_params={"kvs3": {"class": "shared"}},
                              num_prompt_tokens=16)
    assert mgr_c.lookup_prefix(probe.ctx, [k1]) == [False]
    snap = env.kv.get_json(f"/v1/ns/{tier_c.ns_id}/snapshot?format=json")
    assert snap["keys"] == 0
    # Same ns but TP=8 differs in ns fields -> still isolated.
    tier_tp, _, _ = env.tier("inst-tp", cfg_overrides={"io": {"threads": 2}})
    spec_tp = make_spec(instance_id="inst-tp8", tp_size=8)
    tier_tp2, _, _ = make_real_tier(env.creds, env.s3.url, env.kv.url, spec_tp,
                                      catalog_token_file=env.kv.token_file)
    assert wait_ready(tier_tp2)
    assert tier_tp2.ns_id != tier_a.ns_id
    tier_a.shutdown(); tier_c.shutdown(); tier_tp.shutdown(); tier_tp2.shutdown()


def test_e2e_04_corruption_detected_as_miss(env):
    tier_a, view_a, _ = env.tier("inst-a")
    assert wait_ready(tier_a)
    mgr_a = MockManager(tier_a)
    k1, k2 = make_key(11), make_key(12)
    req = mgr_a.new_request("a1", [k1, k2], kv_transfer_params={"kvs3": {"class": "shared"}},
                            num_prompt_tokens=16)
    fill_row(view_a, 0, 0x44)
    fill_row(view_a, 1, 0x55)
    assert mgr_a.store(req.ctx, [k1, k2], slots=[0, 1]).success is True
    time.sleep(0.2)
    objs = [
        o for o in env.s3.admin_get("/_mock/objects?bucket=kv-tier1")["objects"]
        if not o["key"].startswith("kv/_kvs3_probe/")
    ]
    obj_for = {o["meta"]["kv-key"]: o["key"] for o in objs}
    kid1 = k1[:-4].hex() + "-g0"
    kid2 = k2[:-4].hex() + "-g0"
    env.s3.set_faults([
        {"id": "corrupt", "op": "GET", "key": obj_for[kid1], "corrupt_at": 0},
        {"id": "wrongkey", "op": "GET", "key": obj_for[kid2], "meta_override": {"kv-parent": "wrong-parent"}},
    ])
    tier_b, view_b, _ = env.tier("inst-b")
    assert wait_ready(tier_b)
    mgr_b = MockManager(tier_b)
    got = wait_prefix_hits(mgr_b, [k1, k2], {"kvs3": {"class": "shared"}})
    assert got is not None
    res = mgr_b.load(got.ctx, [k1, k2], slots=[0, 1])
    assert res.success is False
    assert res.successful_keys is None
    assert res.transfer_bytes == 0
    # Header mismatch (wrong parent) never touches its slot; a body-corrupt
    # zero-copy target slot may hold discarded bytes but is not reported ok.
    zero_rows(view_b, [1])
    time.sleep(0.3)
    st = tier_b._eng.stats()
    # Corrupt body is marked absent; parent-chain mismatch is a local miss only.
    assert st["absent_keys"] == 1
    # Fresh request now sees MISS (absent set takes precedence over cached HIT).
    probe = mgr_b.new_request("b2", [k1, k2], kv_transfer_params={"kvs3": {"class": "shared"}},
                              num_prompt_tokens=16)
    assert mgr_b.lookup_prefix(probe.ctx, [k1, k2]) == [False]
    env.s3.clear_faults()
    tier_a.shutdown(); tier_b.shutdown()


def test_e2e_06_restart_reuses_cold_tier(env):
    tier_a, view_a, _ = env.tier("inst-a")
    assert wait_ready(tier_a)
    mgr_a = MockManager(tier_a)
    k1 = make_key(21)
    req = mgr_a.new_request("a1", [k1], kv_transfer_params={"kvs3": {"class": "shared"}},
                            num_prompt_tokens=16)
    fill_row(view_a, 0, 0x66)
    assert mgr_a.store(req.ctx, [k1], slots=[0]).success is True
    tier_a.shutdown()
    time.sleep(0.05)
    # Restart the instance with the same namespace.
    tier_a2, view_a2, _ = env.tier("inst-a2")
    assert wait_ready(tier_a2)
    mgr2 = MockManager(tier_a2)
    got = wait_prefix_hits(mgr2, [k1], {"kvs3": {"class": "shared"}})
    assert got is not None
    res = mgr2.load(got.ctx, [k1], slots=[2])
    assert res.success is True
    assert row_bytes(view_a2, 2) == bytes([0x66] * ROW_BYTES)
    tier_a2.shutdown()


def test_e2e_08_storage_and_catalog_down_starts(env):
    dead = free_port()
    tier, view, _ = env.tier("inst-down", cfg_overrides={
        "endpoints": [f"http://127.0.0.1:{dead}"],
        "catalog_url": f"http://127.0.0.1:{dead}",
    })
    # Construction must not raise and the tier must remain unready.
    time.sleep(0.5)
    assert tier.is_ready() is False
    mgr = MockManager(tier)
    k1 = make_key(31)
    req = mgr.new_request("d1", [k1], kv_transfer_params={"kvs3": {"class": "shared"}},
                          num_prompt_tokens=16)
    assert mgr.lookup_prefix(req.ctx, [k1]) == [False]
    res = mgr.store(req.ctx, [k1], slots=[0])
    assert res.success is True and res.transfer_bytes == 0
    tier.shutdown()


def wait_probe_object(env, timeout=5.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        objs = env.s3.admin_get("/_mock/objects?bucket=kv-tier1")["objects"]
        if any(o["key"].startswith("kv/_kvs3_probe/") for o in objs):
            return True
        time.sleep(0.05)
    return False


def test_e2e_09_crash_visibility_and_recovery(env):
    tier_a, view_a, _ = env.tier("inst-a")
    assert wait_ready(tier_a)
    # Wait for the engine's one-shot background probe PUT so the KV write
    # below is deterministically the most recent store mutation.
    assert wait_probe_object(env)
    mgr_a = MockManager(tier_a)
    k1 = make_key(41)
    req = mgr_a.new_request("a1", [k1], kv_transfer_params={"kvs3": {"class": "shared"}},
                            num_prompt_tokens=16)
    fill_row(view_a, 0, 0x77)
    assert mgr_a.store(req.ctx, [k1], slots=[0]).success is True
    time.sleep(0.2)
    # Simulate power loss losing the most recent write name in the store.
    env.s3.crash(1)
    assert [
        o for o in env.s3.admin_get("/_mock/objects?bucket=kv-tier1")["objects"]
        if not o["key"].startswith("kv/_kvs3_probe/")
    ] == []
    tier_b, view_b, _ = env.tier("inst-b")
    assert wait_ready(tier_b)
    mgr_b = MockManager(tier_b)
    got = wait_prefix_hits(mgr_b, [k1], {"kvs3": {"class": "shared"}})
    assert got is not None
    res = mgr_b.load(got.ctx, [k1], slots=[0])
    assert res.success is False
    assert mgr_b.failed_requests == 0
    zero_rows(view_b, [0])
    # kvcat learns about the 404 and tombstones the stale key.
    deadline = time.time() + 5.0
    snap = None
    while time.time() < deadline:
        snap = env.kv.get_json(f"/v1/ns/{tier_a.ns_id}/snapshot?format=json")
        if snap["keys"] == 0:
            break
        time.sleep(0.2)
    assert snap is not None and snap["keys"] == 0
    probe = mgr_b.new_request("b2", [k1], kv_transfer_params={"kvs3": {"class": "shared"}},
                              num_prompt_tokens=16)
    assert mgr_b.lookup_prefix(probe.ctx, [k1]) == [False]
    tier_a.shutdown(); tier_b.shutdown()
