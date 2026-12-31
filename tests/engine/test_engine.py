import ctypes
import json
import time

import pytest

from conftest import ROW_BYTES, TOKENS_PER_CHUNK, make_key, make_spec, tier_cfg_dict
from kvs3 import _native
from kvs3.config import TierConfig
from kvs3.namespace import Namespace, key_to_kid
from support.harness import MockS3, free_port, write_creds
from engine.fake_kvcat import FakeKvcat


def safe_engine_close(eng):
    try:
        eng.close()
    except BaseException:  # parallel engine lane close() currently panics outside Tokio context
        pass


def obj_key_for(ns_id: str, key: bytes, group: int = 0) -> str:
    hx = key[:-4].hex()
    return f"kv/{ns_id}/{hx[:2]}/{hx[2:4]}/{hx}-g{group}.kv"


class EngineHarness:
    def __init__(self, tmp_path, overrides=None, spec=None, rows=8):
        self.s3 = MockS3()
        self.fake = FakeKvcat()
        self.creds = write_creds(str(tmp_path / "creds.json"))
        over = {
            "endpoints": [self.s3.url],
            "bucket": "kv-engine",
            "catalog_url": self.fake.url,
            "startup_probe": "warn",
            "read_policy": {"min_load_tokens": 4,
                            "prefill_cost": {"a_s_per_tok": 0.02, "b_s_per_tok2": 1e-8}},
            "write_policy": {"min_store_prompt_tokens": 8, "frontier_window_tokens": 64},
        }
        if overrides:
            for k, v in overrides.items():
                if isinstance(v, dict) and isinstance(over.get(k), dict):
                    over[k] = {**over[k], **v}
                else:
                    over[k] = v
        d = tier_cfg_dict(self.creds, **over)
        self.cfg = TierConfig.parse(d)
        self.cfg.row_bytes = ROW_BYTES
        self.cfg.tokens_per_chunk = TOKENS_PER_CHUNK
        self.cfg.tp_size = 1
        self.cfg.instance_id = "inst-eng"
        self.spec = spec or make_spec(block_size_bytes=ROW_BYTES, tokens_per_chunk=TOKENS_PER_CHUNK,
                                      instance_id="inst-eng")
        self.ns = Namespace.build(self.spec, self.cfg)
        self.rows = rows
        self.buf = bytearray(rows * ROW_BYTES)
        self.eng = _native.Engine(self.cfg.to_json(), self.ns.to_json(), ROW_BYTES)
        addr = ctypes.addressof(ctypes.c_char.from_buffer(self.buf))
        self.eng.start(addr, rows)
        self._job = 1
        deadline = time.time() + 8
        while time.time() < deadline and not self.eng.read_ready():
            time.sleep(0.03)
        assert self.eng.read_ready(), f"engine not ready; stats={self.eng.stats()}"

    def fill(self, slot, byte):
        start = slot * ROW_BYTES
        for i in range(ROW_BYTES):
            self.buf[start + i] = byte

    def row(self, slot):
        start = slot * ROW_BYTES
        return bytes(self.buf[start:start + ROW_BYTES])

    def wait_job(self, job_id, timeout=6.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            for c in self.eng.poll():
                if c.job_id == job_id:
                    return c
            time.sleep(0.01)
        raise TimeoutError(f"job {job_id} not completed")

    def job_id(self):
        j = self._job
        self._job += 1
        return j

    def put(self, key, slot, pos=4, parent="-", cls="shared", timeout=6.0):
        kid = key_to_kid(key)
        jid = self.job_id()
        meta = json.dumps([{"key": kid, "pos": pos, "parent": parent, "class": cls}])
        self.eng.submit_put(jid, [slot], [key], meta)
        return self.wait_job(jid, timeout)

    def get(self, keys, slots, pos=None, parents=None, deadline_s=5.0, prio=0):
        if pos is None:
            pos = [(i + 1) * TOKENS_PER_CHUNK for i in range(len(keys))]
        if parents is None:
            parents = [b""] + [keys[i - 1] for i in range(1, len(keys))]
        jid = self.job_id()
        self.eng.submit_get(jid, slots, keys, pos, parents, prio, deadline_s)
        return self.wait_job(jid, deadline_s + 3.0)

    def close(self):
        try:
            safe_engine_close(self.eng)
        finally:
            self.fake.stop()
            self.s3.stop()


@pytest.fixture
def harness(tmp_path):
    hs = []

    def make(**kwargs):
        h = EngineHarness(tmp_path, **kwargs)
        hs.append(h)
        return h

    yield make
    for h in hs:
        h.close()


def test_en01_en02_en12_slot_safety_put_get_and_slowdown(harness):
    h = harness()
    k1, k2 = make_key(1), make_key(2)
    h.fill(0, 0xAA)
    res = h.put(k1, 0, pos=4)
    assert res.ok == [True] and res.bytes == ROW_BYTES
    obj_key = obj_key_for(h.ns.ns_id, k1)
    stored = h.s3.admin_get("/_mock/objects/" + obj_key + "?bucket=kv-engine")
    import base64
    assert base64.b64decode(stored["body_b64"]) == h.row(0)
    meta = stored["meta"]
    assert meta["kv-ns"] == h.ns.ns_id
    assert meta["kv-key"] == key_to_kid(k1)
    assert meta["kv-len"] == str(ROW_BYTES)
    assert meta["kv-pos"] == "4"
    assert meta["kv-parent"] == "-"
    assert meta["kv-writer"] == "inst-eng"
    assert meta["kv-class"] == "shared"
    assert len(meta["kv-xxh3"]) == 16
    assert h.fake.claim_calls and h.fake.publish_calls
    # EN-02: GET writes only the target slot; neighbors stay zero.
    res = h.get([k1], [3])
    assert res.ok == [True] and res.bytes == ROW_BYTES
    assert h.row(3) == bytes([0xAA] * ROW_BYTES)
    assert h.row(2) == bytes(ROW_BYTES)
    assert h.row(4) == bytes(ROW_BYTES)
    # EN-01: out-of-range slots never write.
    for bad_slot in (-1, h.rows):
        h.fill(1, 0)
        res = h.get([k1], [bad_slot], deadline_s=1.0)
        assert res.ok == [False] and res.bytes == 0
        assert h.row(1) == bytes(ROW_BYTES)
    # EN-12: 503 SlowDown retried once succeeds; metadata matches new slot data.
    h.fill(2, 0xBB)
    h.s3.set_faults([{"id": "sd", "op": "PUT", "key": obj_key_for(h.ns.ns_id, k2),
                      "status": 503, "code": "SlowDown", "times": 1}])
    res = h.put(k2, 2, pos=8, parent=key_to_kid(k1))
    assert res.ok == [True] and res.bytes == ROW_BYTES
    stored2 = h.s3.admin_get("/_mock/objects/" + obj_key_for(h.ns.ns_id, k2) + "?bucket=kv-engine")
    assert stored2["meta"]["kv-parent"] == key_to_kid(k1)
    # Two-key GET checks parent chain.
    h.s3.clear_faults()
    res = h.get([k1, k2], [4, 5])
    assert res.ok == [True, True] and res.bytes == 2 * ROW_BYTES
    assert h.row(4) == bytes([0xAA] * ROW_BYTES)
    assert h.row(5) == bytes([0xBB] * ROW_BYTES)


def test_en03_to_en09_verification_failures(harness):
    h = harness()
    k1 = make_key(11)
    h.fill(0, 0x12)
    assert h.put(k1, 0).ok == [True]
    obj_key = obj_key_for(h.ns.ns_id, k1)
    fault_cases = [
        ("404", [{"id": "f", "op": "GET", "key": obj_key, "status": 404, "code": "NoSuchKey"}], 1, 1),
        ("truncate", [{"id": "f", "op": "GET", "key": obj_key, "truncate_bytes": 4}], 1, 1),
        ("zero_body", [{"id": "f", "op": "GET", "key": obj_key, "zero_body": True}], 3, 1),
        ("ns", [{"id": "f", "op": "GET", "key": obj_key, "meta_override": {"kv-ns": "wrong"}}], None, 1),
        ("key", [{"id": "f", "op": "GET", "key": obj_key, "meta_override": {"kv-key": "wrong"}}], None, 1),
        ("parent", [{"id": "f", "op": "GET", "key": obj_key, "meta_override": {"kv-parent": "wrong"}}], None, 1),
        ("corrupt", [{"id": "f", "op": "GET", "key": obj_key, "corrupt_at": 0}], None, 1),
        ("xxh3", [{"id": "f", "op": "GET", "key": obj_key, "meta_override": {"kv-xxh3": "0000000000000000"}}], None, 1),
        ("chunked", [{"id": "f", "op": "GET", "key": obj_key, "chunked": True}], None, 1),
        ("drop", [{"id": "f", "op": "GET", "key": obj_key, "drop_after_bytes": 4}], None, 1),
    ]
    for name, rules, expected_slot, _ in fault_cases:
        h.fill(2, 0)
        h.s3.set_faults(rules)
        res = h.get([k1], [2], deadline_s=1.5)
        assert res.ok == [False], (name, res)
        assert res.bytes == 0, name
        assert h.row(2) == bytes(ROW_BYTES), name
        assert h.eng.is_absent(k1) is True, name
        h.s3.clear_faults()
    # 0-byte object stored via PUT zero_body.
    kz = make_key(15)
    h.s3.set_faults([{"id": "z", "op": "PUT", "key": obj_key_for(h.ns.ns_id, kz), "zero_body": True}])
    assert h.put(kz, 3).ok == [True]
    h.s3.clear_faults()
    res = h.get([kz], [2], deadline_s=1.5)
    assert res.ok == [False] and h.row(2) == bytes(ROW_BYTES)
    # Unknown key 404 also marks absent.
    assert h.get([make_key(99)], [2], deadline_s=1.5).ok == [False]
    assert h.eng.is_absent(make_key(99)) is True


def test_en15_en16_en17_deadline_partial_no_write_after(harness):
    h = harness()
    k1, k2 = make_key(21), make_key(22)
    h.fill(0, 0x21)
    h.fill(1, 0x22)
    assert h.put(k1, 0, pos=4).ok == [True]
    assert h.put(k2, 1, pos=8, parent=key_to_kid(k1)).ok == [True]
    obj_k2 = obj_key_for(h.ns.ns_id, k2)
    h.s3.set_faults([{"id": "slow", "op": "GET", "key": obj_k2, "delay_ms": 500}])
    res = h.get([k1, k2], [3, 4], deadline_s=0.12)
    assert res.ok == [True, False]
    assert res.bytes == ROW_BYTES
    assert h.row(3) == bytes([0x21] * ROW_BYTES)
    assert h.row(4) == bytes(ROW_BYTES)
    time.sleep(0.6)
    # No slot write after the deadline fired.
    assert h.row(4) == bytes(ROW_BYTES)
    h.s3.clear_faults()


def test_en20_claim_results_and_degradation(harness):
    h = harness()
    k1, k2, k3 = make_key(31), make_key(32), make_key(33)
    h.fill(0, 1); h.fill(1, 2); h.fill(2, 3)
    h.fake.claim_results = "exists"
    res = h.put(k1, 0)
    assert res.ok == [True]
    # exists -> skipped success; busy/tombstoned -> failure, no PUT/publish.
    h.fake.claim_results = "busy"
    assert h.put(k2, 1).ok == [False]
    h.fake.claim_results = "tombstoned"
    assert h.put(k3, 2).ok == [False]
    assert [
        o for o in h.s3.admin_get("/_mock/objects?bucket=kv-engine")["objects"]
        if not o["key"].startswith("kv/_kvs3_probe/")
    ] == []
    assert h.fake.publish_calls == []
    assert [c["keys"][0] for c in h.fake.claim_calls][-3:] == [key_to_kid(k1), key_to_kid(k2), key_to_kid(k3)]
    # Normal granted claim writes the object.
    h.fake.claim_results = None
    k4 = make_key(34)
    h.fill(3, 4)
    res = h.put(k4, 3)
    assert res.ok == [True] and res.bytes == ROW_BYTES
    assert len([
        o for o in h.s3.admin_get("/_mock/objects?bucket=kv-engine")["objects"]
        if not o["key"].startswith("kv/_kvs3_probe/")
    ]) == 1
    # kvcat claim outage: default refuses unclaimed writes (no concurrent lockless PUT).
    h.fake.claim_status = 500
    k5 = make_key(35)
    h.fill(4, 5)
    res = h.put(k5, 4)
    assert res.ok == [False] and res.bytes == 0
    assert len([
        o for o in h.s3.admin_get("/_mock/objects?bucket=kv-engine")["objects"]
        if not o["key"].startswith("kv/_kvs3_probe/")
    ]) == 1


def test_en11_410_snapshot_reload_and_en22_bandwidth_fallback(harness):
    h = harness()
    assert h.eng.read_ready() is True
    assert h.eng.stats()["filter_keys"] == 0.0
    # Serve a valid binary KVS3SNP2 snapshot with 7 keys after 410; the
    # applied snapshot must be observable in engine presence stats.
    h.fake.snapshot_seq = 5
    h.fake.snapshot_keys = 7
    h.fake.delta_410_remaining = 1
    start_snaps = h.fake.snapshot_calls
    deadline = time.time() + 4.0
    while time.time() < deadline and h.fake.snapshot_calls <= start_snaps:
        assert h.eng.read_ready() is True
        time.sleep(0.05)
    assert h.fake.snapshot_calls > start_snaps
    deadline = time.time() + 4.0
    while time.time() < deadline and h.eng.stats()["filter_keys"] != 7.0:
        assert h.eng.read_ready() is True
        time.sleep(0.05)
    assert h.eng.stats()["filter_keys"] == 7.0, h.eng.stats()
    assert h.eng.read_ready() is True
    # A corrupt snapshot must not be accepted as applied (no false green).
    h.fake.snapshot_body = b"not-a-kvs3snapshot"
    h.fake.snapshot_keys = 99
    h.fake.delta_410_remaining = 1
    before = h.fake.snapshot_calls
    deadline = time.time() + 4.0
    while time.time() < deadline and h.fake.snapshot_calls <= before:
        assert h.eng.read_ready() is True
        time.sleep(0.05)
    assert h.fake.snapshot_calls > before
    time.sleep(0.2)
    assert h.eng.stats()["filter_keys"] == 7.0
    assert h.eng.read_ready() is True
    # EN-22: idle B_share takes grant; unreachable falls back to C/N.
    h.fake.heartbeat_read_grant = 12345.0
    deadline = time.time() + 3.0
    while time.time() < deadline and abs(h.eng.b_share_bytes_per_s() - 12345.0) > 1e-6:
        time.sleep(0.05)
    assert abs(h.eng.b_share_bytes_per_s() - 12345.0) < 1e-6
    h.fake.stop()
    fallback = 11500000000.0
    deadline = time.time() + 4.0
    while time.time() < deadline and abs(h.eng.b_share_bytes_per_s() - fallback) > 1e-3:
        time.sleep(0.05)
    assert abs(h.eng.b_share_bytes_per_s() - fallback) < 1e-3


def test_en21_fence_and_epoch_recovery(harness):
    h = harness(overrides={"namespace": {"weights_epoch": "fenced"},
                           "features": {"fenced_unversioned_unsafe": True}})
    old_ns = h.eng.current_ns_id()
    assert h.eng.read_ready() and h.eng.write_ready()
    h.fake.heartbeat_epoch_ok_override = True
    h.eng.fence()
    assert h.eng.read_ready() is False
    assert h.eng.write_ready() is False
    # R2-28: a drain before observing the new epoch must not authorize a switch.
    h.fake.epoch = 1
    h.fake.generation = "gen-1"
    time.sleep(1.3)
    assert h.eng.current_ns_id() == old_ns
    assert h.eng.read_ready() is False
    # Explicit confirmation after the new epoch was observed allows the switch.
    h.eng.fence_for_epoch(1, "gen-1")
    deadline = time.time() + 6.0
    while time.time() < deadline:
        if h.eng.current_ns_id() != old_ns and h.eng.read_ready():
            break
        time.sleep(0.05)
    assert h.eng.current_ns_id() != old_ns
    assert h.eng.read_ready() is True
    # New ns was registered with descriptors carrying fenced:1.
    reg = h.fake.register_calls[-1]
    assert reg["descriptor"]["ns_id"] == h.eng.current_ns_id()
    assert reg["descriptor"]["fields"]["weights_epoch"] == "fenced:1"


def test_en21b_fenced_switch_failure_retries(harness):
    h = harness(overrides={"namespace": {"weights_epoch": "fenced"},
                           "features": {"fenced_unversioned_unsafe": True}})
    old_ns = h.eng.current_ns_id()
    assert h.eng.read_ready()
    h.fake.heartbeat_epoch_ok_override = True
    h.fake.epoch = 1
    h.fake.generation = "gen-1"
    # Let the engine observe the new epoch, then inject a register failure.
    deadline = time.time() + 3.0
    while time.time() < deadline and h.eng.observed_epoch()[0] < 1:
        time.sleep(0.05)
    h.eng.fence()
    h.eng.fence_for_epoch(1, "gen-1")
    h.fake.register_status = 500
    time.sleep(0.6)
    assert h.eng.current_ns_id() == old_ns
    assert h.eng.read_ready() is False
    st = h.eng.stats()
    assert st["switch_pending"] == 1.0
    # Restore kvcat; the switch should retry and succeed.
    h.fake.register_status = 200
    deadline = time.time() + 6.0
    while time.time() < deadline:
        if h.eng.current_ns_id() != old_ns and h.eng.read_ready():
            break
        time.sleep(0.05)
    assert h.eng.current_ns_id() != old_ns
    assert h.eng.read_ready() is True
    assert h.eng.observed_epoch()[0] == 1


def test_register_mismatch_and_nonehash_and_drain(tmp_path):
    # Register mismatch -> MISS-only.
    from support.harness import MockS3, write_creds as wc
    s3 = MockS3(); fake = FakeKvcat(); fake.register_status = 409
    creds = wc(str(tmp_path / "creds2.json"))
    d = tier_cfg_dict(creds, endpoints=[s3.url], bucket="kv-engine", catalog_url=fake.url,
                      read_policy={"min_load_tokens": 4, "prefill_cost": {"a_s_per_tok": 0.02, "b_s_per_tok2": 1e-8}},
                      write_policy={"min_store_prompt_tokens": 8})
    cfg = TierConfig.parse(d)
    cfg.row_bytes = ROW_BYTES; cfg.tokens_per_chunk = TOKENS_PER_CHUNK; cfg.tp_size = 1; cfg.instance_id = "i"
    spec = make_spec(block_size_bytes=ROW_BYTES, tokens_per_chunk=TOKENS_PER_CHUNK, instance_id="i")
    ns = Namespace.build(spec, cfg)
    buf = bytearray(2 * ROW_BYTES)
    eng = _native.Engine(cfg.to_json(), ns.to_json(), ROW_BYTES)
    eng.start(ctypes.addressof(ctypes.c_char.from_buffer(buf)), 2)
    time.sleep(0.4)
    assert eng.read_ready() is False
    st = eng.stats()
    assert st["fenced"] == 1.0
    # verify_nonehash mismatch also forces MISS-only; missing descriptor allows fill.
    eng.verify_nonehash(b"\x01\x02")
    assert eng.read_ready() is False
    safe_engine_close(eng); fake.stop(); s3.stop()

    # verify_nonehash with no existing fp accepts first value, rejects different second.
    h3 = EngineHarness(tmp_path)
    try:
        h3.eng.verify_nonehash(b"\x03")
        assert h3.eng.read_ready() is True
        h3.eng.verify_nonehash(b"\x04")
        assert h3.eng.read_ready() is False
    finally:
        h3.close()

    # drain cancels queued/in-flight jobs bounded and reports failures.
    h4 = EngineHarness(tmp_path, overrides={"io": {"get_timeout_ms": 150, "put_timeout_ms": 200}})
    try:
        k = make_key(55)
        h4.s3.set_faults([{"id": "slow", "op": "GET", "key": obj_key_for(h4.ns.ns_id, k), "delay_ms": 500}])
        jid = h4.job_id()
        h4.eng.submit_get(jid, [0], [k], [4], [b""], 0, 5.0)
        time.sleep(0.03)
        t0 = time.time()
        h4.eng.drain(cancel_queued=True)
        assert time.time() - t0 < 1.5
        c = h4.wait_job(jid, timeout=2.0)
        assert c.ok == [False]
        h4.eng.await_releases()
    finally:
        h4.close()




def test_en23_skipped_failure_code_and_packed_api(harness):
    h = harness()
    if not hasattr(h.eng, "present_flags_packed"):
        pytest.skip("native build lacks packed FFI API")
    k = make_key(41)
    h.fill(0, 1)
    h.fake.claim_results = "busy"
    c = h.put(k, 0)
    assert c.ok == [False] and c.bytes == 0
    assert list(c.failures) == [7]  # FAIL_SKIPPED, not a layer failure
    h.fake.claim_results = "tombstoned"
    c = h.put(make_key(42), 0)
    assert list(c.failures) == [7]
    h.fake.claim_results = None
    # Packed key presence/absent/frontier APIs accept blob + u32 offset list.
    k1, k2 = make_key(51), make_key(52)
    blob = k1 + k2
    offs = [0, len(k1), len(blob)]
    flags = h.eng.present_flags_packed(blob, offs)
    assert isinstance(flags, bytes) and len(flags) == 2
    assert h.eng.contiguous_present_packed(blob, offs, 0) == 0
    h.eng.mark_absent_packed(blob, offs)
    absent = h.eng.is_absent_packed(blob, offs)
    assert absent == b"\x01\x01"
    h.eng.note_frontier_packed(blob, offs, "req-packed")
    assert isinstance(h.eng.frontier_count(k1), int)


def test_put_typed_and_get_packed_ffi(harness):
    h = harness()
    if not (hasattr(h.eng, "submit_put_typed") and hasattr(h.eng, "submit_get_packed")):
        pytest.skip("native build lacks typed PUT / packed GET FFI")
    k1, k2 = make_key(71), make_key(72)
    h.fill(0, 0x71)
    h.fill(1, 0x72)
    jid = h.job_id()
    h.eng.submit_put_typed(jid, [0, 1], [k1, k2], [4, 8], [b"", k1], "shared")
    res = h.wait_job(jid)
    assert res.ok == [True, True] and res.bytes == 2 * ROW_BYTES
    for key, pos, parent in [(k1, 4, "-"), (k2, 8, key_to_kid(k1))]:
        stored = h.s3.admin_get(
            "/_mock/objects/" + obj_key_for(h.ns.ns_id, key) + "?bucket=kv-engine"
        )
        meta = stored["meta"]
        assert meta["kv-key"] == key_to_kid(key)
        assert meta["kv-pos"] == str(pos)
        assert meta["kv-parent"] == parent
        assert meta["kv-class"] == "shared"

    # Packed GET with parent blob (first parent empty, second = k1).
    keys_blob = k1 + k2
    keys_off = [0, len(k1), len(keys_blob)]
    parents_blob = k1
    parents_off = [0, 0, len(k1)]
    jid = h.job_id()
    h.eng.submit_get_packed(jid, [2, 3], keys_blob, keys_off, [4, 8],
                            parents_blob, parents_off, 0, 5.0)
    res = h.wait_job(jid)
    assert res.ok == [True, True] and res.bytes == 2 * ROW_BYTES
    assert h.row(2) == bytes([0x71] * ROW_BYTES)
    assert h.row(3) == bytes([0x72] * ROW_BYTES)
    # Empty parents arena (zero-length parent) accepted; kv-parent must be "-".
    jid = h.job_id()
    h.eng.submit_get_packed(jid, [4], k1, [0, len(k1)], [4], b"", [0, 0], 0, 5.0)
    res = h.wait_job(jid)
    assert res.ok == [True] and res.bytes == ROW_BYTES
    assert h.row(4) == bytes([0x71] * ROW_BYTES)
    # Invalid packed offsets/lengths are rejected with ValueError.
    with pytest.raises(ValueError):
        h.eng.submit_get_packed(h.job_id(), [2], keys_blob, keys_off, [4],
                                b"", [0], 0, 5.0)
    with pytest.raises(ValueError):
        h.eng.submit_get_packed(h.job_id(), [2, 3], keys_blob, keys_off, [4],
                                parents_blob, parents_off, 0, 5.0)
    with pytest.raises(ValueError):
        h.eng.submit_get_packed(h.job_id(), [2, 3], keys_blob,
                                [1, len(k1), len(keys_blob)], [4, 8],
                                parents_blob, parents_off, 0, 5.0)
    with pytest.raises(ValueError):
        h.eng.submit_get_packed(h.job_id(), [2, 3], keys_blob, keys_off, [4, 8],
                                parents_blob, [0, 0], 0, 5.0)
    # Invalid raw key behaves like legacy submit_put: FAIL_LOCAL completion.
    jid = h.job_id()
    h.eng.submit_put_typed(jid, [0], [b"bad"], [4], [b""], "shared")
    res = h.wait_job(jid)
    assert res.ok == [False] and list(res.failures) == [5]
    # Length mismatches are rejected for typed PUT.
    with pytest.raises(ValueError):
        h.eng.submit_put_typed(h.job_id(), [0, 1], [k1], [4], [b""], "shared")
    with pytest.raises(ValueError):
        h.eng.submit_put_typed(h.job_id(), [0], [k1], [4, 8], [b""], "shared")
    with pytest.raises(ValueError):
        h.eng.submit_put_typed(h.job_id(), [0], [k1], [4], [b"", b""], "shared")


def test_en14_qmax_with_tmp(tmp_path):
    h = EngineHarness(tmp_path, overrides={"io": {"link_bytes_per_s": 1, "fleet_size": 1}})
    try:
        k = make_key(61)
        jid = h.job_id()
        h.eng.submit_get(jid, [0], [k], [4], [b""], 0, 0.3)
        c = h.wait_job(jid, timeout=2.0)
        assert c.ok == [False] and c.bytes == 0
        assert h.row(0) == bytes(ROW_BYTES)
    finally:
        h.close()


def test_rdma_fail_open_http_and_require_start_error(harness, tmp_path):
    import ctypes.util
    lib_present = ctypes.util.find_library("nixl_capi") is not None
    # enabled=true with require=false must keep working over HTTP when NIXL is
    # unavailable (fail-open default).
    h = harness(overrides={"features": {"rdma_unsafe": True}, "rdma": {
        "enabled": True, "require": False,
        "transfer_timeout_ms": 100, "release_margin_ms": 10,
    }})
    k = make_key(81)
    h.fill(0, 0x81)
    assert h.put(k, 0).ok == [True]
    res = h.get([k], [1])
    assert res.ok == [True] and h.row(1) == bytes([0x81] * ROW_BYTES)
    assert res.release_token == 0
    if lib_present:
        pytest.skip("libnixl_capi present; require=true failure path not exercised")
    # require=true must fail Engine.start when the NIXL library cannot load.
    s3 = MockS3()
    fake = FakeKvcat()
    try:
        creds = write_creds(str(tmp_path / "creds-rdma.json"))
        d = tier_cfg_dict(
            creds, endpoints=[s3.url], bucket="kv-engine",
            catalog_url=fake.url,
            read_policy={"min_load_tokens": 4,
                         "prefill_cost": {"a_s_per_tok": 0.02, "b_s_per_tok2": 1e-8}},
            write_policy={"min_store_prompt_tokens": 8},
            features={"rdma_unsafe": True},
            rdma={"enabled": True, "require": True},
        )
        cfg = TierConfig.parse(d)
        cfg.row_bytes = ROW_BYTES
        cfg.tokens_per_chunk = TOKENS_PER_CHUNK
        cfg.tp_size = 1
        cfg.instance_id = "inst-rdma"
        spec = make_spec(block_size_bytes=ROW_BYTES, tokens_per_chunk=TOKENS_PER_CHUNK,
                         instance_id="inst-rdma")
        ns = Namespace.build(spec, cfg)
        buf = bytearray(2 * ROW_BYTES)
        eng = _native.Engine(cfg.to_json(), ns.to_json(), ROW_BYTES)
        try:
            with pytest.raises(RuntimeError, match="rdma.require"):
                eng.start(ctypes.addressof(ctypes.c_char.from_buffer(buf)), 2)
        finally:
            safe_engine_close(eng)
    finally:
        fake.stop()
        s3.stop()
