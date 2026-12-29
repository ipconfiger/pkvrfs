"""EN-09 least-privilege end-to-end gate (RustFS 1.1.0 container).

LP-01..LP-10 use real kvcat and the real _native engine with 1 MiB rows, two
least-privilege accounts created by deploy/rustfs/iam-init.sh, and the
recording s3_tap proxy.  The tests skip cleanly unless KVS3_ENABLE_REAL_RUSTFS=1.
"""
from __future__ import annotations

import ctypes
import hashlib
import json
import os
import time
import urllib.error
import urllib.request
from pathlib import Path

import pytest

from conftest import make_spec
from support import keyspace
from support.harness import (KVCat, MockManager, free_port, make_real_tier,
                             wait_ready)
from real.least_privilege.s3_client import delete_object, head_object, list_objects, put_object, request
from real.least_privilege.s3_tap import Rule

ROW_BYTES = 1024 * 1024
ROWS = 64
PROBE_TIMEOUT_S = 90.0

# Model fingerprints for independent namespaces.
FP_MAIN = "a1b2c3d4e5f60718"
FP_LP6 = "0000000000000006"
FP_LP7 = "0000000000000007"
FP_LP7_D = "000000000000007d"
FP_LP5 = "0000000000000005"


def wait_until(pred, timeout: float, desc: str = "", interval: float = 0.05):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            val = pred()
            if val:
                return val
        except Exception as exc:  # noqa: BLE001
            last = exc
        time.sleep(interval)
    raise AssertionError(f"timeout after {timeout:.1f}s: {desc} (last={last!r})")


def wait_call(tap, pred, timeout: float = 10.0, desc: str = "tap call"):
    def find():
        for c in tap.snapshot_calls():
            if pred(c):
                return c
        return None
    return wait_until(find, timeout, desc)


def kv_key(label: str) -> bytes:
    return hashlib.sha256(label.encode()).digest() + (0).to_bytes(4, "big")


def object_key_for(ns_id: str, key: bytes) -> str:
    h = key[:-4].hex()
    group = int.from_bytes(key[-4:], "big")
    return f"kv/{ns_id}/{h[0:2]}/{h[2:4]}/{h}-g{group}.kv"


def _row_shape(view):
    shape = getattr(view, "shape", None)
    return int(shape[1]) if shape else len(view)


def fill_row(view, slot: int, byte: int):
    n = _row_shape(view)
    addr = ctypes.addressof(ctypes.c_char.from_buffer(view)) + slot * n
    ctypes.memset(addr, byte, n)


def get_row(view, slot: int) -> bytes:
    n = _row_shape(view)
    addr = ctypes.addressof(ctypes.c_char.from_buffer(view)) + slot * n
    return ctypes.string_at(addr, n)


def metrics_value(text: str, name: str) -> float:
    for line in text.splitlines():
        if line.startswith(name + " ") or line.startswith(name + "{"):
            try:
                return float(line.rsplit(" ", 1)[1])
            except (ValueError, IndexError):
                continue
    return 0.0


def kvcat_metrics(kv: KVCat) -> str:
    return kv.get_text("/metrics")[1]


def kvcat_ready(kv: KVCat) -> bool:
    try:
        with urllib.request.urlopen(
                urllib.request.Request(kv.url + "/v1/epoch",
                                       headers=kv.data_headers), timeout=1.0) as r:
            if r.status != 200:
                return False
    except Exception:  # noqa: BLE001
        return False
    try:
        with urllib.request.urlopen(kv.url + "/v1/readyz", timeout=1.0) as r:
            return r.status == 200
    except urllib.error.HTTPError as exc:
        # CP-03 not merged: /v1/readyz may be 404; epoch 200 is sufficient.
        return exc.code == 404
    except Exception:  # noqa: BLE001
        return False


def wait_kvcat_ready(kv: KVCat, timeout: float = 60.0) -> float:
    start = time.monotonic()
    wait_until(lambda: kvcat_ready(kv), timeout, f"kvcat ready at {kv.url}")
    return time.monotonic() - start


def make_kvcat(env, bucket: str, *, extra_toml: str = "",
               log_name: str | None = None, start: bool = True) -> KVCat:
    log_path = os.path.join(env.out_dir, log_name or f"kvcat-{bucket}-{time.time_ns()}.log")
    return KVCat(s3_url=env.tap.url, bucket=bucket, meta_bucket=env.meta_bucket,
                 config_dir=env.tmp, extra_toml=extra_toml,
                 access_key=env.kvcat.access_key, secret_key=env.kvcat.secret_key,
                 usage_source="accounted", write_meter_source="smart_log",
                 log_path=log_path, start=start, ready_timeout=10.0)


def make_tier(env, bucket: str, kv_url: str, token_file: str,
              instance_id: str, model_fp: str = FP_MAIN,
              view_rows: int = ROWS, cfg_overrides: dict | None = None):
    spec = make_spec(block_size_bytes=ROW_BYTES, tokens_per_chunk=4,
                     instance_id=instance_id)
    over = {
        "endpoints": [env.tap.url],
        "bucket": bucket,
        "credentials_file": env.instance_creds_file,
        "catalog_url": kv_url,
        "catalog_token_file": token_file,
        "catalog_meta_bucket": env.meta_bucket,
        "namespace": {
            "model_fp": model_fp,
            "hash_algo": "sha256_cbor",
            "weights_epoch": "static",
            "tenant_partition": None,
        },
        "io": {
            "threads": 2, "connections": 64, "max_inflight_reads": 16,
            "max_inflight_puts": 4, "get_timeout_ms": 8000,
            "put_timeout_ms": 30000, "link_bytes_per_s": 11500000000,
            "fleet_size": 1,
        },
        "breaker": {"error_rate": 0.05, "p99_s": 2.0, "open_s": 30.0},
        "read_policy": {
            "mode": "ttft", "gamma": 1.2, "min_load_tokens": 4,
            "deadline_beta": 1.0, "deadline_floor_ms": 300,
            "deadline_cap_ms": 20000, "ttft_budget_s": 10.0,
            "t_fixed_s": 0.05, "h2d_bytes_per_s_per_gpu": 25000000000,
            "prefill_cost": {"a_s_per_tok": 0.02, "b_s_per_tok2": 1e-8},
        },
        "write_policy": {
            "admission": "second_hit", "min_store_prompt_tokens": 4,
            "frontier_window_tokens": 64, "session_decode_blocks": False,
            "prefix_closed": True, "static_rate_bytes_s": 4 * 1024**3,
            "max_pending_bytes": 512 * 1024 * 1024,
        },
    }
    if cfg_overrides:
        for k, v in cfg_overrides.items():
            if isinstance(v, dict) and isinstance(over.get(k), dict):
                over[k] = {**over[k], **v}
            else:
                over[k] = v
    return make_real_tier(
        env.instance_creds_file, env.tap.url, kv_url, spec,
        bucket=bucket, view_rows=view_rows, cfg_overrides=over,
        catalog_token_file=token_file)


def do_store(mgr: MockManager, view, keys: list[bytes], slots: list[int],
             req_id: str, byte_base: int = 0x31, timeout: float = 120.0):
    for i, slot in enumerate(slots):
        fill_row(view, slot, (byte_base + i) & 0xFF)
    req = mgr.new_request(req_id, keys,
                          kv_transfer_params={"kvs3": {"class": "shared"}},
                          num_prompt_tokens=max(16, (max(slots) + 2) * 4))
    assert req.rc.receives_stores is True
    return req, mgr.store(req.ctx, keys, slots=slots, timeout=timeout)


def do_load(mgr: MockManager, keys: list[bytes], slots: list[int],
            req_id: str, timeout: float = 120.0, expect_hit: bool = True):
    req = mgr.new_request(req_id, keys,
                          kv_transfer_params={"kvs3": {"class": "shared"}},
                          num_prompt_tokens=max(16, (max(slots) + 2) * 4))
    if expect_hit:
        hits = mgr.lookup_prefix(req.ctx, keys)
        assert all(hits), f"lookup miss for {req_id}: {hits[:8]}"
    return req, mgr.load(req.ctx, keys, slots=slots, timeout=timeout)


class GateCtx:
    def __init__(self, env):
        self.env = env
        self.tap = env.tap
        self.timings: dict[str, float] = {}
        self.metrics: dict[str, object] = {}
        self.phases_seen: set[str] = set()

    def phase(self, name: str):
        self.phases_seen.add(name)
        self.tap.set_phase(name)

    def denied_in(self, phase: str):
        calls = self.tap.calls_for_phases({phase})
        return self.tap.denied(calls)

    def stop_all(self, *items):
        for item in items:
            if item is None:
                continue
            for meth in ("stop", "shutdown", "close"):
                fn = getattr(item, meth, None)
                if callable(fn):
                    try:
                        fn()
                    except Exception:  # noqa: BLE001
                        pass
                    break

    def write_calls(self):
        self.tap.write_calls_jsonl(os.path.join(self.env.out_dir, "calls.jsonl"))

    def build_report(self) -> dict:
        phases = {f"lp-0{i}" for i in range(1, 8)}
        calls = self.tap.calls_for_phases(phases)
        counts: dict[str, int] = {}
        for c in calls:
            k = f"{c.account}:{c.action}:{c.family}"
            counts[k] = counts.get(k, 0) + 1
        allowed = [c for c in self.tap.allowed_403 if self.tap.phase_of(c) in phases]
        denied = self.tap.denied(calls)
        unknown = self.tap.unknown(calls)

        observed: set[tuple[str, str, str]] = set()
        list_observed: set[tuple[str, str, str]] = set()
        for c in calls:
            short = keyspace.normalize_action(c.action)
            if short == "List":
                fam = (keyspace.BUCKET_LIST_META
                       if c.family == keyspace.BUCKET_LIST_META
                       else keyspace.BUCKET_LIST_DATA)
                list_observed.add((c.account, "List", fam))
                continue
            if short is None:
                continue
            observed.add((c.account, short, c.family))
        expected_obj = keyspace.all_allowed_object_cells(release="R5.0")
        missing_obj = expected_obj - observed
        expected_list = {
            ("engine", "List", keyspace.BUCKET_LIST_DATA),
            ("kvcat", "List", keyspace.BUCKET_LIST_DATA),
            ("kvcat", "List", keyspace.BUCKET_LIST_META),
        }
        missing_list = expected_list - list_observed
        return {
            "schema": "least_privilege/1",
            "gate": "GN-02",
            "version": self.env.versions.get("RUSTFS_VERSION", "1.1.0"),
            "counts": counts,
            "calls_total": len(calls),
            "denied": [dict(c.__dict__) if hasattr(c, "__dict__") else {
                "t": c.t, "account": c.account, "action": c.action,
                "bucket": c.bucket, "key": c.key, "family": c.family,
                "status": c.status, "code": c.code, "request_id": c.request_id,
            } for c in denied],
            "allowed_403": [{
                "account": c.account, "action": c.action, "bucket": c.bucket,
                "key": c.key, "family": c.family, "status": c.status,
                "code": c.code, "request_id": c.request_id,
            } for c in allowed],
            "allowed_403_count": len(allowed),
            "unknown_count": len(unknown),
            "observed_allowed": sorted(":".join(x) for x in observed | list_observed),
            "missing_allowed": sorted(":".join(x) for x in (missing_obj | missing_list)),
            "no_current_caller": sorted(":".join(x) for x in keyspace.NO_CURRENT_CALLER),
            "timings_s": self.timings,
            "metrics": self.metrics,
            "calls_jsonl": os.path.join(self.env.out_dir, "calls.jsonl"),
        }


@pytest.fixture(scope="module")
def gate(real_rustfs):
    ctx = GateCtx(real_rustfs)
    try:
        yield ctx
    finally:
        ctx.write_calls()
        try:
            report = ctx.build_report()
            with open(os.path.join(real_rustfs.out_dir, "least_privilege.json"),
                      "w", encoding="utf-8") as fh:
                json.dump(report, fh, indent=2, sort_keys=True)
                fh.write("\n")
        except Exception:  # noqa: BLE001
            pass


@pytest.fixture(autouse=True)
def _phase(request, gate):
    name = request.node.name
    for i in range(1, 11):
        if f"lp_{i:02d}" in name:
            gate.phase(f"lp-{i:02d}")
            break


def test_lp_01_empty_buckets_startup_and_epoch(gate):
    env = gate.env
    kv = make_kvcat(env, env.bucket_lp, log_name="lp01-kvcat.log")
    try:
        start = time.monotonic()
        ready_s = wait_kvcat_ready(kv, 60.0)
        gate.timings["lp01_ready_s"] = ready_s
        assert ready_s <= 60.0
        # The fresh deployment writes the partition epoch object.
        wait_until(lambda: head_object(
            env.endpoint, env.meta_bucket, f"_epoch/{env.bucket_lp}.json",
            ak=env.admin.access_key, sk=env.admin.secret_key).status == 200,
            15.0, "epoch object written")
        call = wait_call(
            env.tap,
            lambda c: c.account == "kvcat" and c.action == "PutObject"
            and c.family == "epoch" and c.status == 200,
            15.0, "kvcat epoch PUT")
        assert call.bucket == env.meta_bucket
        assert call.key == f"_epoch/{env.bucket_lp}.json"
        # LP-01 must not have any denied calls.
        assert gate.denied_in("lp-01") == []
        # Collect readiness time into metrics too.
        gate.metrics["ready_s"] = gate.timings.get("ready_s", ready_s)
        gate.metrics["lp01_ready_s"] = ready_s
    finally:
        kv.stop()


def test_lp_02_two_instances_cold_hit_64_rows(gate):
    env = gate.env
    kv = make_kvcat(env, env.bucket_lp, log_name="lp02-kvcat.log")
    tier_a = tier_b = None
    try:
        wait_kvcat_ready(kv, 60.0)
        tier_a, view_a, _ = make_tier(env, env.bucket_lp, kv.url, kv.token_file,
                                      "lp02-inst-a", model_fp=FP_MAIN)
        assert wait_ready(tier_a, 20.0), "instance A not ready"
        mgr_a = MockManager(tier_a)
        keys = [kv_key(f"lp02-{i}") for i in range(ROWS)]
        slots = list(range(ROWS))
        req, res = do_store(mgr_a, view_a, keys, slots, "lp02-store", 0x10)
        assert res.success is True, res
        assert res.transfer_bytes == ROWS * ROW_BYTES
        ns_a = tier_a.ns_id
        wait_until(lambda: kv.get_json(
            f"/v1/ns/{ns_a}/snapshot?format=json").get("keys", 0) >= ROWS,
            30.0, "publish of 64 rows")

        tier_b, view_b, _ = make_tier(env, env.bucket_lp, kv.url, kv.token_file,
                                      "lp02-inst-b", model_fp=FP_MAIN)
        assert wait_ready(tier_b, 20.0), "instance B not ready"
        mgr_b = MockManager(tier_b)
        req_b, res_b = do_load(mgr_b, keys, slots, "lp02-load", timeout=180.0)
        assert res_b.success is True, res_b
        assert res_b.transfer_bytes == ROWS * ROW_BYTES
        for i, slot in enumerate(slots):
            assert get_row(view_b, slot) == bytes([0x10 + i]) * ROW_BYTES, i
        # Verify the write side produced row objects and no denials.
        wait_call(env.tap, lambda c: c.account == "engine"
                  and c.action == "GetObject" and c.family == "row"
                  and c.status == 200, 15.0, "engine row GET")
        assert gate.denied_in("lp-02") == []
    finally:
        gate.stop_all(tier_a, tier_b)
        kv.stop()


def test_lp_03_admin_epoch_bump_conditional_put(gate):
    env = gate.env
    kv = make_kvcat(env, env.bucket_lp, log_name="lp03-kvcat.log")
    try:
        wait_kvcat_ready(kv, 60.0)
        before = kv.get_json("/v1/epoch")["epoch"]
        req = urllib.request.Request(
            kv.url + "/v1/admin/epoch/bump", data=b"{}",
            headers={**kv.admin_headers, "Content-Type": "application/json"},
            method="POST")
        with urllib.request.urlopen(req, timeout=10) as resp:
            assert resp.status == 200
            body = json.loads(resp.read().decode())
        assert body["epoch"] == before + 1
        after = kv.get_json("/v1/epoch")["epoch"]
        assert after >= body["epoch"]
        call = wait_call(
            env.tap,
            lambda c: c.account == "kvcat" and c.action == "PutObject"
            and c.family == "epoch" and c.status == 200,
            10.0, "conditional epoch PUT")
        assert call.key == f"_epoch/{env.bucket_lp}.json"
        assert gate.denied_in("lp-03") == []
    finally:
        kv.stop()


def _open_breaker(gate, kv, tier, view, kind: str, rule: Rule, key_prefix: str,
                  read_keys: list[bytes] | None = None):
    env = gate.env
    mgr = MockManager(tier)
    env.tap.add_rule(rule)
    try:
        deadline = time.time() + 60.0
        attempt = 0
        state_key = "breaker_write_state" if kind == "write" else "breaker_state"
        opened = False
        while time.time() < deadline:
            if kind == "read" and read_keys:
                keys = list(read_keys)
            else:
                keys = [kv_key(f"lp04-{kind}-{attempt}-{i}") for i in range(16)]
            slots = list(range(len(keys)))
            req = mgr.new_request(f"lp04-{kind}-{attempt}", keys,
                                  kv_transfer_params={"kvs3": {"class": "shared"}},
                                  num_prompt_tokens=max(128, (max(slots) + 2) * 4))
            if kind == "write":
                for i, slot in enumerate(slots):
                    fill_row(view, slot, 0x40 + i)
                mgr.store(req.ctx, keys, slots=slots, timeout=30.0)
            else:
                mgr.load(req.ctx, keys, slots=slots, timeout=30.0)
            st = tier._eng.stats()
            if int(st.get(state_key, 0)) != 0:
                opened = True
                break
            attempt += 1
        assert opened, f"{kind} breaker did not open: {tier._eng.stats()}"
    finally:
        env.tap.clear_rules()
    return time.monotonic()


def test_lp_04_breaker_injection_and_self_heal(gate):
    env = gate.env
    bucket = env.bucket_lp
    kv = make_kvcat(env, bucket, log_name="lp04-kvcat.log")
    tier = None
    try:
        wait_kvcat_ready(kv, 60.0)
        tier, view, _ = make_tier(env, bucket, kv.url, kv.token_file,
                                  "lp04-inst", model_fp=FP_MAIN)
        assert wait_ready(tier, 20.0)
        # Seed present keys for the read-breaker leg (normal writes).
        seed_keys = [kv_key(f"lp04-seed-{i}") for i in range(24)]
        req, res = do_store(MockManager(tier), view, seed_keys,
                            list(range(24)), "lp04-seed", 0x50)
        assert res.success is True, res
        wait_until(lambda: kv.get_json(
            f"/v1/ns/{tier.ns_id}/snapshot?format=json").get("keys", 0) >= 24,
            30.0, "lp04 seed publish")

        prefix = f"/{bucket}/kv/"
        _open_breaker(
            gate, kv, tier, view, "write",
            Rule(method="PUT", path_prefix=prefix, status=503), prefix)
        opened_at = time.monotonic()
        # Rule is cleared inside _open_breaker; wait for half-open probe to close.
        wait_until(lambda: int(tier._eng.stats().get("breaker_write_state", 1)) == 0,
                   75.0, "write breaker closed", interval=0.2)
        write_heal_s = time.monotonic() - opened_at
        assert write_heal_s <= 60.0, f"write breaker close {write_heal_s:.1f}s"
        gate.timings["write_breaker_close_s"] = write_heal_s

        # Next write succeeds.
        nk = [kv_key("lp04-after-write")]
        _, res = do_store(MockManager(tier), view, nk, [0], "lp04-after-write", 0x77)
        assert res.success is True, res

        # Read breaker: inject 503 on GET kv/ while loading present keys.
        _open_breaker(
            gate, kv, tier, view, "read",
            Rule(method="GET", path_prefix=prefix, status=503), prefix,
            read_keys=seed_keys)
        read_opened = time.monotonic()
        wait_until(lambda: int(tier._eng.stats().get("breaker_state", 1)) == 0,
                   75.0, "read breaker closed", interval=0.2)
        read_heal_s = time.monotonic() - read_opened
        assert read_heal_s <= 60.0, f"read breaker close {read_heal_s:.1f}s"
        gate.timings["read_breaker_close_s"] = read_heal_s

        # Next read succeeds and returns the stored bytes.
        mgr = MockManager(tier)
        req_l, res_l = do_load(mgr, nk, [0], "lp04-after-read",
                               timeout=60.0, expect_hit=False)
        assert res_l.success is True, res_l
        assert get_row(view, 0) == bytes([0x77]) * ROW_BYTES
        assert gate.denied_in("lp-04") == []
    finally:
        env.tap.clear_rules()
        gate.stop_all(tier)
        kv.stop()


def test_lp_05_wal_write_and_cleanup(gate):
    env = gate.env
    bucket = env.bucket_lp5
    kv = make_kvcat(
        env, bucket, log_name="lp05-kvcat.log",
        extra_toml="persist_interval_s = 1\npersist_full_interval_s = 5\n")
    tier = None
    try:
        wait_kvcat_ready(kv, 60.0)
        tier, view, _ = make_tier(env, bucket, kv.url, kv.token_file,
                                  "lp05-inst", model_fp=FP_LP5)
        assert wait_ready(tier, 20.0)
        mgr = MockManager(tier)
        start = time.monotonic()
        n = 0
        while time.monotonic() - start < 14.0:
            key = kv_key(f"lp05-{n}")
            fill_row(view, 0, (0x20 + n) & 0xFF)
            req = mgr.new_request(f"lp05-req-{n}", [key],
                                  kv_transfer_params={"kvs3": {"class": "shared"}},
                                  num_prompt_tokens=16)
            res = mgr.store(req.ctx, [key], slots=[0], timeout=30.0)
            n += 1
            time.sleep(0.35)
        assert n >= 8, f"only {n} writes"

        # Observed at least one wal/ segment PUT, then its Delete by full persist.
        wal_put = wait_until(
            lambda: next((c for c in env.tap.snapshot_calls()
                          if c.account == "kvcat" and c.action == "PutObject"
                          and c.family == "meta-wal-v1" and c.status == 200
                          and f"/{bucket}/" in c.key), None),
            20.0, "meta-wal-v1 PUT")
        wal_key = wal_put.key
        wal_delete = wait_until(
            lambda: next((c for c in env.tap.snapshot_calls()
                          if c.account == "kvcat" and c.action == "DeleteObject"
                          and c.family == "meta-wal-v1" and c.key == wal_key
                          and c.status == 200 and c.code not in ("AccessDenied",)), None),
            20.0, f"meta-wal-v1 DELETE {wal_key}", interval=0.1)
        assert wal_delete.key == wal_key
        metrics = kvcat_metrics(kv)
        assert metrics_value(metrics, "kvs3_kvcat_gc_delete_key_errors_total") == 0
        assert metrics_value(metrics, "kvs3_kvcat_delete_key_rejected_total") == 0
        assert metrics_value(metrics, "kvs3_kvcat_gc_delete_errors_total") == 0
        assert gate.denied_in("lp-05") == []
    finally:
        gate.stop_all(tier)
        kv.stop()


def test_lp_06_absent_head_verification_purge_and_ns_reclaim(gate):
    env = gate.env
    bucket = env.bucket_lp6
    kv = make_kvcat(
        env, bucket, log_name="lp06-kvcat.log",
        extra_toml=("grace_s = 5\nns_reclaim_idle_s = 10\n"
                    "persist_interval_s = 1\npersist_full_interval_s = 5\n"))
    tier = None
    try:
        wait_kvcat_ready(kv, 60.0)
        tier, view, _ = make_tier(env, bucket, kv.url, kv.token_file,
                                  "lp06-inst", model_fp=FP_LP6)
        assert wait_ready(tier, 20.0)
        key = kv_key("lp06-object")
        req, res = do_store(MockManager(tier), view, [key], [0], "lp06-store", 0x66)
        assert res.success is True, res
        ns = tier.ns_id
        wait_until(lambda: kv.get_json(
            f"/v1/ns/{ns}/snapshot?format=json").get("keys", 0) >= 1,
            20.0, "lp06 publish")
        # Full persist so snapshot/state metadata exist before reclaim.
        wait_until(lambda: head_object(
            env.endpoint, env.meta_bucket,
            f"kvcat-meta/{bucket}/{ns}/snap-latest",
            ak=env.admin.access_key, sk=env.admin.secret_key).status == 200
            and head_object(env.endpoint, env.meta_bucket,
                            f"kvcat-meta/{bucket}/{ns}/state-latest.zst",
                            ak=env.admin.access_key,
                            sk=env.admin.secret_key).status == 200,
            15.0, "lp06 metadata persisted")

        obj_key = object_key_for(ns, key)
        d = delete_object(env.endpoint, bucket, obj_key,
                          ak=env.admin.access_key, sk=env.admin.secret_key)
        assert d.status in (200, 204), d.status
        assert head_object(env.endpoint, bucket, obj_key,
                           ak=env.admin.access_key,
                           sk=env.admin.secret_key).status == 404

        # Instance reads the missing object -> GET 404 -> reports absent.
        mgr = MockManager(tier)
        req_l, res_l = do_load(mgr, [key], [0], "lp06-load-missing",
                               timeout=60.0, expect_hit=False)
        assert res_l.success is False
        wait_until(lambda: metrics_value(kvcat_metrics(kv),
                                         "kvs3_kvcat_verify_confirmed_total") >= 1,
                   15.0, "kvcat verify confirmed absent")
        # The verifying HEAD is a client-observable call without ListBucket
        # assumptions; it must be present in the tap log.
        wait_call(env.tap, lambda c: c.account == "kvcat"
                  and c.action == "GetObject" and c.family == "row"
                  and c.key == obj_key and c.status == 404,
                  10.0, "kvcat verify HEAD")
        # GC purges the tombstone via DeleteObjects after grace_s=5.
        wait_until(lambda: metrics_value(kvcat_metrics(kv),
                                         "kvs3_kvcat_gc_purged_total") >= 1,
                   20.0, "gc purge after grace")
        wait_call(env.tap, lambda c: c.account == "kvcat"
                  and c.action == "DeleteObject" and c.family == "row"
                  and c.key == obj_key, 10.0, "gc row DeleteObject")
        metrics = kvcat_metrics(kv)
        assert metrics_value(metrics, "kvs3_kvcat_gc_delete_key_errors_total") == 0
        assert metrics_value(metrics, "kvs3_kvcat_delete_key_rejected_total") == 0
        assert metrics_value(metrics, "kvs3_kvcat_gc_delete_errors_total") == 0

        # Retire the namespace, stop all instances, wait out the 300 s heartbeat
        # protection, then reclaim ns metadata.
        req_r = urllib.request.Request(
            kv.url + f"/v1/admin/ns/{ns}/retire", data=b"{}",
            headers={**kv.admin_headers, "Content-Type": "application/json"},
            method="POST")
        with urllib.request.urlopen(req_r, timeout=10) as resp:
            assert resp.status == 200
        gate.stop_all(tier)
        tier = None
        time.sleep(305.0)
        wait_until(lambda: metrics_value(
            kvcat_metrics(kv), "kvs3_kvcat_namespaces_reclaimed_total") >= 1,
            20.0, "namespace reclaim")
        for suffix in ("snap-latest", "state-latest.zst"):
            h = head_object(
                env.endpoint, env.meta_bucket, f"kvcat-meta/{bucket}/{ns}/{suffix}",
                ak=env.admin.access_key, sk=env.admin.secret_key)
            assert h.status == 404, (suffix, h.status)
        assert head_object(env.endpoint, bucket, obj_key,
                           ak=env.admin.access_key,
                           sk=env.admin.secret_key).status == 404
        assert gate.denied_in("lp-06") == []
        gate.timings["ns_reclaim_s"] = 305.0
    finally:
        gate.stop_all(tier)
        kv.stop()


def test_lp_07_kill9_cold_start_c_d_and_restart(gate):
    env = gate.env
    bucket = env.bucket_lp7
    kv = make_kvcat(
        env, bucket, log_name="lp07-kvcat.log",
        extra_toml="persist_interval_s = 2\npersist_full_interval_s = 20\n")
    tier_a = tier_c = tier_d = None
    try:
        wait_kvcat_ready(kv, 60.0)
        tier_a, view_a, _ = make_tier(env, bucket, kv.url, kv.token_file,
                                      "lp07-inst-a", model_fp=FP_LP7)
        assert wait_ready(tier_a, 20.0)
        key_c = kv_key("lp07-c-key")
        _, res = do_store(MockManager(tier_a), view_a, [key_c], [0],
                          "lp07-store", 0x71)
        assert res.success is True, res
        ns_c = tier_a.ns_id
        wait_until(lambda: head_object(
            env.endpoint, env.meta_bucket,
            f"kvcat-meta/{bucket}/{ns_c}/snap-latest",
            ak=env.admin.access_key, sk=env.admin.secret_key).status == 200
            and head_object(
                env.endpoint, env.meta_bucket,
                f"kvcat-meta/{bucket}/{ns_c}/state-latest.zst",
                ak=env.admin.access_key, sk=env.admin.secret_key).status == 200,
            25.0, "lp07 full persist")
        # Write a second key and let an incremental WAL segment land so the
        # restarted kvcat must GET wal/ (also exercising the WAL grant).
        key_wal = kv_key("lp07-wal-key")
        _, res = do_store(MockManager(tier_a), view_a, [key_wal], [1],
                          "lp07-store-wal", 0x72)
        assert res.success is True, res
        wal_put = wait_until(
            lambda: next((c for c in env.tap.snapshot_calls()
                          if c.account == "kvcat" and c.action == "PutObject"
                          and c.family == "meta-wal-v1" and c.status == 200
                          and f"/{bucket}/" in c.key), None),
            15.0, "lp07 WAL segment written")
        assert wal_put.key.count("/wal/") == 1

        # Ungraceful kvcat death; cold-start C (known ns) and D (unknown ns).
        kv.kill()
        assert kv.proc is not None and kv.proc.poll() is not None
        gate.stop_all(tier_a)
        tier_a = None

        tier_c, view_c, _ = make_tier(env, bucket, kv.url, kv.token_file,
                                      "lp07-inst-c", model_fp=FP_LP7)
        assert wait_ready(tier_c, 40.0), "C should become ready via S3 fallback"
        assert tier_c.ns_id == ns_c
        # C reads snap-latest (200) and does the _ns/ descriptor fallback.
        wait_call(env.tap, lambda c: c.account == "engine"
                  and c.action == "GetObject" and c.family == "meta-snap-v1"
                  and c.status == 200, 10.0, "C snap-latest GET")
        wait_call(env.tap, lambda c: c.account == "engine"
                  and c.action == "GetObject" and c.family == "ns-descriptor"
                  and c.status == 404, 10.0, "C _ns GET 404")
        wait_call(env.tap, lambda c: c.account == "engine"
                  and c.action == "PutObject" and c.family == "ns-descriptor"
                  and c.status == 200, 10.0, "C _ns PUT")
        mgr_c = MockManager(tier_c)
        _, res_c = do_load(mgr_c, [key_c], [2], "lp07-c-load", timeout=60.0)
        assert res_c.success is True, res_c
        assert get_row(view_c, 2) == bytes([0x71]) * ROW_BYTES

        allowed_before = len(env.tap.allowed_403)
        tier_d, view_d, _ = make_tier(env, bucket, kv.url, kv.token_file,
                                      "lp07-inst-d", model_fp=FP_LP7_D)
        wait_until(lambda: len(env.tap.allowed_403) >= allowed_before + 2,
                   20.0, "D allowed snapshot 403 pair")
        d_calls = [c for c in env.tap.allowed_403[allowed_before:]]
        assert all(c.account == "engine" and c.action == "GetObject"
                   and c.family == "meta-snap-v1" for c in d_calls)
        assert {c.key for c in d_calls} >= {
            f"kvcat-meta/{bucket}/{tier_d.ns_id}/snap-latest",
            f"kvcat-meta/{tier_d.ns_id}/snap-latest",
        }
        assert tier_d.is_ready() is False
        assert gate.denied_in("lp-07") == []

        # Restart kvcat and let D self-heal.
        restart_start = time.monotonic()
        kv.start(timeout=10.0)
        ready_s = wait_kvcat_ready(kv, 60.0)
        gate.timings["lp07_kvcat_restart_ready_s"] = ready_s
        assert ready_s <= 60.0
        wait_until(lambda: tier_d.is_ready(), 90.0, "D ready after kvcat restart",
                   interval=0.2)
        assert tier_c.is_ready()
        # kvcat replay of the WAL segment is an allowed kvcat Get.
        wait_call(env.tap, lambda c: c.account == "kvcat"
                  and c.action == "GetObject" and c.family == "meta-wal-v1"
                  and c.status == 200 and c.key == wal_put.key,
                  15.0, "kvcat WAL GET on restart")
        assert gate.denied_in("lp-07") == []
        gate.timings["lp07_total_restart_s"] = time.monotonic() - restart_start
    finally:
        gate.stop_all(tier_d, tier_c, tier_a)
        kv.stop()


def _family_request_keys(fam: keyspace.KeyFamily, bucket: str) -> tuple[str, str, str | None]:
    key = keyspace.sample_key(fam.id, bucket)
    target_bucket = bucket if fam.bucket_kind == "data" else "kvcat-meta"
    if fam.id == "epoch-legacy":
        target_bucket = "kvcat-meta"
    return target_bucket, key, None


def test_lp_08_denied_action_matrix(gate):
    env = gate.env
    bucket = env.bucket_lp8
    failures = []
    total = 0
    accounts = {
        "engine": (env.engine.access_key, env.engine.secret_key),
        "kvcat": (env.kvcat.access_key, env.kvcat.secret_key),
    }
    for fam in keyspace.KEY_FAMILIES:
        tbucket, key, _ = _family_request_keys(fam, bucket)
        for account, (ak, sk) in accounts.items():
            for action in keyspace.ACTIONS:
                if keyspace.account_allows(fam.id, account, action):
                    continue
                total += 1
                kwargs = {
                    "ak": ak, "sk": sk, "timeout": 15.0,
                }
                if action == "List":
                    b = bucket if fam.bucket_kind == "data" else env.meta_bucket
                    res = request(env.tap.url, "GET", b, None,
                                  query={"list-type": "2"}, **kwargs)
                elif action == "Get":
                    res = request(env.tap.url, "GET", tbucket, key, **kwargs)
                elif action == "Put":
                    res = request(env.tap.url, "PUT", tbucket, key,
                                  body=b"x", **kwargs)
                elif action == "Delete":
                    res = request(env.tap.url, "DELETE", tbucket, key, **kwargs)
                elif action == "Abort":
                    res = request(env.tap.url, "DELETE", tbucket, key,
                                  query={"uploadId": "lp08-upload"}, **kwargs)
                else:
                    continue
                if res.status != 403:
                    failures.append({
                        "family": fam.id, "account": account, "action": action,
                        "bucket": tbucket, "key": key, "status": res.status,
                        "body": res.text[:200],
                    })
    assert total > 0
    assert failures == [], f"expected 403 for all denied cells: {failures}"
    gate.metrics["lp08_denied_cells_exercised"] = total


def test_lp_09_public_default_credentials_forbidden(gate):
    env = gate.env
    res = request(env.endpoint, "GET", env.bucket_lp, None,
                  query={"list-type": "2"},
                  ak="rustfsadmin", sk="rustfsadmin", timeout=10.0)
    assert res.status == 403, (res.status, res.text[:200])
    # Also check the other well-known public default (minioadmin).
    res2 = request(env.endpoint, "GET", env.bucket_lp, None,
                   query={"list-type": "2"},
                   ak="minioadmin", sk="minioadmin", timeout=10.0)
    assert res2.status == 403, (res2.status, res2.text[:200])


def test_lp_10_aggregate_gate_report(gate):
    env = gate.env
    phases = {f"lp-0{i}" for i in range(1, 8)}
    for p in sorted(phases):
        assert p in gate.phases_seen, f"phase {p} did not run"
    calls = env.tap.calls_for_phases(phases)
    assert calls, "no calls recorded in LP-01..LP-07"
    denied = env.tap.denied(calls)
    assert denied == [], f"unexpected denied calls: {denied[:5]}"
    unknown = env.tap.unknown(calls)
    assert unknown == [], f"UNKNOWN key family calls: {unknown[:5]}"

    allowed = [c for c in env.tap.allowed_403 if env.tap.phase_of(c) in phases]
    assert allowed, "LP-07 should record the allowed snapshot 403 pair"
    not_lp07 = [c for c in allowed if env.tap.phase_of(c) != "lp-07"]
    assert not_lp07 == [], f"allowed 403 outside LP-07: {not_lp07[:5]}"
    for c in allowed:
        assert c.account == "engine" and c.action == "GetObject"
        assert c.family == "meta-snap-v1"
        assert c.status == 403

    observed: set[tuple[str, str, str]] = set()
    list_observed: set[tuple[str, str, str]] = set()
    for c in calls:
        short = keyspace.normalize_action(c.action)
        if short == "List":
            fam = (keyspace.BUCKET_LIST_META
                   if c.family == keyspace.BUCKET_LIST_META
                   else keyspace.BUCKET_LIST_DATA)
            list_observed.add((c.account, "List", fam))
            continue
        if short:
            observed.add((c.account, short, c.family))
    expected_obj = keyspace.all_allowed_object_cells(release="R5.0")
    missing_obj = expected_obj - observed
    assert missing_obj <= keyspace.NO_CURRENT_CALLER, (
        f"allowed cells not observed: {sorted(missing_obj - keyspace.NO_CURRENT_CALLER)}")
    expected_list = {
        ("engine", "List", keyspace.BUCKET_LIST_DATA),
        ("kvcat", "List", keyspace.BUCKET_LIST_DATA),
        ("kvcat", "List", keyspace.BUCKET_LIST_META),
    }
    assert expected_list <= list_observed, (
        f"missing ListBucket cells: {expected_list - list_observed}")

    report = gate.build_report()
    out = os.path.join(env.out_dir, "least_privilege.json")
    with open(out, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2, sort_keys=True)
        fh.write("\n")
    gate.write_calls()
    assert Path(out).exists()
    assert Path(os.path.join(env.out_dir, "calls.jsonl")).exists()
    assert report["denied"] == []
    assert report["unknown_count"] == 0
    assert report["allowed_403_count"] >= 2
