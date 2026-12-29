import json
import os
import sys
import warnings
from pathlib import Path
from types import SimpleNamespace

import pytest

ROOT = Path(__file__).resolve().parents[1]
for p in [ROOT / "python", ROOT / "tests" / "mock_vllm", ROOT / "tests"]:
    s = str(p)
    if s not in sys.path:
        sys.path.insert(0, s)


def pytest_configure(config):
    config.addinivalue_line("markers", "real_vllm: real vLLM 0.35 component gate (env KVS3_REAL_VLLM)")


def pytest_sessionstart(session):
    from support.harness import native_build_status
    status = native_build_status()
    if not status["exists"]:
        raise RuntimeError(
            f"kvs3 native extension missing at {status['path']}; build it with maturin develop --release"
        )
    if status["stale"]:
        warnings.warn(f"kvs3 native extension freshness warning: {status['reason']}")

from vllm.v1.kv_offload.tiering.base import (  # noqa: E402
    CacheConfig, CacheGroupConfig, Completion, KvEventsConfig, OffloadingConfig,
    ParallelConfig, TieringOffloadingSpec,
)
import kvs3.vllm_tier as vllm_tier_mod  # noqa: E402
from kvs3.config import TierConfig  # noqa: E402


ROW_BYTES = 64
TOKENS_PER_CHUNK = 4


def make_key(n: int, group: int = 0) -> bytes:
    return bytes([n & 0xFF]) * 32 + group.to_bytes(4, "big")


def tier_cfg_dict(creds_path: str, **overrides) -> dict:
    cfg = {
        "type": "RustFSKVTier",
        "module_path": "kvs3.vllm_tier",
        "locality": "REMOTE",
        "access_mode": "readwrite",
        "enable_kv_events": False,
        "backpressure": {
            "backpressure_cls": "EMABackpressureDetector",
            "policy_cls": "ThrottledDropPolicy",
            "high_water_s": 0.05,
            "low_water_s": 0.025,
        },
        "endpoints": ["http://127.0.0.1:9100"],
        "bucket": "kv-tier1",
        "credentials_file": creds_path,
        "catalog_url": "http://127.0.0.1:7070",
        "startup_probe": "warn",
        "namespace": {
            "model_fp": "a1b2c3d4e5f60718",
            "hash_algo": "sha256_cbor",
            "weights_epoch": "static",
            "tenant_partition": None,
        },
        "io": {"threads": 10, "cpu_list": None, "connections": 48,
               "max_inflight_reads": 32, "max_inflight_puts": 3,
               "get_timeout_ms": 5000, "put_timeout_ms": 20000,
               "link_bytes_per_s": 11500000000, "fleet_size": 1},
        "breaker": {"error_rate": 0.05, "p99_s": 2.0, "open_s": 30},
        "read_policy": {
            "mode": "ttft", "gamma": 1.2, "min_load_tokens": 8,
            "deadline_beta": 1.0, "deadline_floor_ms": 300, "deadline_cap_ms": 20000,
            "ttft_budget_s": 10.0, "t_fixed_s": 0.05,
            "h2d_bytes_per_s_per_gpu": 25000000000,
            "prefill_cost": {"a_s_per_tok": 5e-5, "b_s_per_tok2": 5e-10},
        },
        "write_policy": {
            "admission": "second_hit", "min_store_prompt_tokens": 8,
            "frontier_window_tokens": 64, "session_decode_blocks": False,
            "prefix_closed": True, "static_rate_bytes_s": 125000000,
            "max_pending_bytes": 1000000,
        },
    }
    for k, v in overrides.items():
        if isinstance(v, dict) and isinstance(cfg.get(k), dict):
            cfg[k] = {**cfg[k], **v}
        else:
            cfg[k] = v
    return cfg


def make_cfg(creds_path: str, **overrides) -> TierConfig:
    cfg = TierConfig.parse(tier_cfg_dict(creds_path, **overrides))
    cfg.row_bytes = ROW_BYTES
    cfg.tokens_per_chunk = TOKENS_PER_CHUNK
    cfg.tp_size = 1
    cfg.instance_id = "inst-test"
    return cfg


class FakeEngine:
    def __init__(self, cfg=None, ns=None, row_bytes=0):
        self.cfg = cfg
        self.ns = ns
        self.row_bytes = row_bytes
        self.ready = True
        self.write_ready_ok = True
        self.present = set()
        self.pending = set()
        self.pending_jobs = {}
        self.absent = set()
        self.stats_data = {"breaker_state": 0, "fenced": 0}
        self.frontier_counts = {}
        self.frontiers = []
        self.contiguous_map = {}
        self.inflight_read = 0
        self.b_share = 1e9
        self.inflight_write = 0
        self.write_tokens_ok = True
        self.gets = []
        self.puts = []
        self.polled = []
        self.released = []
        self.drained = []
        self.awaited = 0
        self.fenced = False
        self.closed = 0
        self.nonehash_checked = []
        self.started = []
        self.taken_absent = []
        self.blocks = {}

    def set_block(self, reason, on):
        self.blocks[reason] = bool(on)

    def start(self, addr, rows, region_len=None):
        self.started.append((addr, rows, region_len))

    def read_ready(self):
        return self.ready

    def write_ready_fn(self):
        return self.write_ready_ok

    # Real tier uses engine.write_ready() as a method; allow callable attribute style:
    def __getattr__(self, name):
        if name == "maybe_present":
            return lambda key: key in self.present
        if name == "maybe_present_for_write":
            return lambda key: key in self.present or key in self.pending
        if name == "is_absent":
            return lambda key: key in self.absent
        if name == "contiguous_present":
            def f(keys, start):
                n = 0
                for k in keys[start:]:
                    if self.contiguous_map.get(k, k in self.present):
                        n += 1
                    else:
                        break
                return n
            return f
        if name == "inflight_read_bytes":
            return lambda: self.inflight_read
        if name == "b_share_bytes_per_s":
            return lambda: self.b_share
        if name == "inflight_write_bytes":
            return lambda: self.inflight_write
        if name == "try_take_write_bytes":
            def f(n):
                if not self.write_tokens_ok:
                    return False
                return True
            return f
        if name == "note_frontier":
            return lambda keys, tag: self.frontiers.append((list(keys), tag))
        if name == "frontier_count":
            return lambda key: self.frontier_counts.get(key, 0)
        if name == "mark_absent":
            return lambda keys: self.taken_absent.extend(keys) or self.absent.update(keys)
        raise AttributeError(name)

    def write_ready(self):
        return self.write_ready_ok

    def verify_nonehash(self, nh):
        self.nonehash_checked.append(nh)

    def submit_get(self, job_id, slots, keys, pos, parents, prio, deadline):
        self.gets.append(SimpleNamespace(job_id=job_id, slots=list(slots), keys=list(keys), pos=list(pos),
                                         parents=list(parents), prio=prio, deadline=deadline))

    def submit_put(self, job_id, slots, keys, meta):
        self.puts.append(SimpleNamespace(job_id=job_id, slots=list(slots), keys=list(keys), meta=meta))
        self.pending.update(keys)
        self.pending_jobs[job_id] = list(keys)

    def poll(self):
        out, self.polled = self.polled, []
        for c in out:
            for key in self.pending_jobs.pop(getattr(c, "job_id", None), []):
                self.pending.discard(key)
        return out

    def released_tokens(self):
        out, self.released = self.released, []
        return out

    def drain(self, cancel_queued=True):
        self.drained.append(cancel_queued)

    def await_releases(self):
        self.awaited += 1

    def fence(self):
        self.fenced = True

    def stats(self):
        return dict(self.stats_data)

    def close(self):
        self.closed += 1


def unpack_keys(blob: bytes, offsets) -> list[bytes]:
    vals = list(offsets)
    return [blob[vals[i]:vals[i + 1]] for i in range(len(vals) - 1)]


class FakePackedEngine(FakeEngine):
    """FakeEngine exposing the packed FFI API for ZC-7 packed-path tests."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.packed_calls = []

    def present_flags_packed(self, blob, offsets):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("present", keys))
        return bytes(1 if k in self.present else 0 for k in keys)

    def maybe_present_for_write_packed(self, blob, offsets):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("present_write", keys))
        return bytes(1 if (k in self.present or k in self.pending) else 0 for k in keys)

    def is_absent_packed(self, blob, offsets):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("absent", keys))
        return bytes(1 if k in self.absent else 0 for k in keys)

    def contiguous_present_packed(self, blob, offsets, start):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("contiguous", keys, start))
        n = 0
        for k in keys[start:]:
            if self.contiguous_map.get(k, k in self.present):
                n += 1
            else:
                break
        return n

    def mark_absent_packed(self, blob, offsets):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("mark_absent", keys))
        self.taken_absent.extend(keys)
        self.absent.update(keys)

    def note_frontier_packed(self, blob, offsets, req_tag):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("note_frontier", keys, req_tag))
        self.frontiers.append((list(keys), req_tag))


class FakeTypedEngine(FakeEngine):
    """FakeEngine exposing the typed PUT metadata FFI."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.puts_typed = []

    def submit_put_typed(self, job_id, slots, keys, pos, parents, cls):
        self.puts_typed.append(SimpleNamespace(
            job_id=job_id, slots=list(slots), keys=list(keys), pos=list(pos),
            parents=list(parents), cls=cls))
        self.pending.update(keys)
        self.pending_jobs[job_id] = list(keys)


class FakePackedGetEngine(FakeEngine):
    """FakeEngine exposing the packed GET FFI (arena blobs + offsets)."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.packed_gets = []

    def submit_get_packed(self, job_id, slots, keys_blob, keys_offsets, pos,
                          parents_blob, parents_offsets, prio, deadline):
        keys = unpack_keys(keys_blob, keys_offsets)
        parents = unpack_keys(parents_blob, parents_offsets)
        self.packed_gets.append(SimpleNamespace(
            job_id=job_id, slots=list(slots), keys=keys, keys_blob=keys_blob,
            key_offsets=list(keys_offsets), pos=list(pos), parents=parents,
            parents_blob=parents_blob, parent_offsets=list(parents_offsets),
            prio=prio, deadline=deadline))


@pytest.fixture
def creds_file(tmp_path):
    p = tmp_path / "creds.json"
    p.write_text(json.dumps({"access_key_id": "ak", "secret_access_key": "sk", "session_token": None}))
    os.chmod(p, 0o600)
    return str(p)


@pytest.fixture
def cfg(creds_file):
    return make_cfg(creds_file)


@pytest.fixture
def fake_engine():
    return FakeEngine()


class EngineFactory:
    def __init__(self):
        self.instances = []

    def __call__(self, cfg_json, ns_json, row_bytes):
        e = FakeEngine(cfg_json, ns_json, row_bytes)
        self.instances.append(e)
        return e


@pytest.fixture
def engine_factory(monkeypatch):
    factory = EngineFactory()
    monkeypatch.setattr(vllm_tier_mod._native, "Engine", factory)
    return factory


def make_req_ctx(req_id, positions=None, kv_transfer_params=None, num_prompt_tokens=None,
                 keys_positions=None):
    from vllm.v1.kv_offload.tiering.base import ReqContext
    pos = dict(positions if positions is not None else (keys_positions or {}))
    return ReqContext(req_id, positions=pos, kv_transfer_params=kv_transfer_params,
                      num_prompt_tokens=num_prompt_tokens)


def make_job(job_id, keys, chunk_ids=None, ctx=None, materialized=True):
    from vllm.v1.kv_offload.tiering.base import TransferJob
    if chunk_ids is None:
        chunk_ids = list(range(100, 100 + len(keys)))
    job = TransferJob(job_id=job_id, keys=list(keys), chunk_ids=list(chunk_ids), req_context=ctx)
    job._materialized = materialized
    return job


def make_view(rows=4, row_bytes=ROW_BYTES):
    return memoryview(bytearray(rows * row_bytes)).cast("B", shape=(rows, row_bytes))


def make_spec(**kw):
    blocks_per_chunk = int(kw.pop("blocks_per_chunk", 1))
    row_bytes = int(kw.pop("block_size_bytes", ROW_BYTES))
    tokens_per_chunk = int(kw.pop("tokens_per_chunk", TOKENS_PER_CHUNK))
    tp_size = int(kw.pop("tp_size", 1))
    model_name = kw.pop("model_name", "mock-model")
    kv_cache_layout = kw.pop("kv_cache_layout", "direct")
    canonical_layout = bool(kw.pop("canonical_layout", False))
    replicated_layout = bool(kw.pop("replicated_layout", False))
    instance_id = kw.pop("instance_id", "inst-test")
    enable_events = bool(kw.pop("enable_kv_cache_events", False))
    async_init = bool(kw.pop("async_init", False))
    kv_cache_groups = kw.pop("kv_cache_groups", None)
    tokens_per_block = int(kw.pop("tokens_per_block", max(1, tokens_per_chunk // blocks_per_chunk)))
    if kv_cache_groups is None:
        groups = [CacheGroupConfig(group_id=0, tokens_per_block=tokens_per_block)]
    else:
        groups = kv_cache_groups
    cache = CacheConfig(tokens_per_hash=tokens_per_block, groups=groups)
    config = OffloadingConfig(
        parallel=ParallelConfig(tp_size=tp_size),
        engine_id=instance_id,
        worker_kv_bytes_per_block=row_bytes,
        kv_cache_layout=kv_cache_layout,
        cache=cache,
        model_name=model_name,
        canonical_layout=canonical_layout,
    )
    return TieringOffloadingSpec(
        config, blocks_per_chunk=blocks_per_chunk, replicated_layout=replicated_layout,
        async_init=async_init, kv_events_config=KvEventsConfig(enable_kv_cache_events=enable_events),
    )


def build_tier(monkeypatch, creds_file, cfg_overrides=None, spec=None, view_rows=4,
               access_mode="readwrite", locality="REMOTE", enable_kv_events=False,
               with_view=True, parent_ctx=None, bp_detector=None, extra_cfg=None,
               engine_cls=FakeEngine):
    factory_instances = []
    def factory(cfg_json, ns_json, row_bytes):
        e = engine_cls(cfg_json, ns_json, row_bytes)
        factory_instances.append(e)
        return e
    monkeypatch.setattr(vllm_tier_mod._native, "Engine", factory)
    over = dict(cfg_overrides or {})
    if "trust_client_hints" not in over:
        over["trust_client_hints"] = "all"
    full = tier_cfg_dict(creds_file, **over)
    kwargs = {k: v for k, v in full.items()
              if k not in ("type", "module_path", "locality", "access_mode", "enable_kv_events", "backpressure")}
    if extra_cfg:
        kwargs.update(extra_cfg)
    spec = spec or make_spec()
    cfg_obj = getattr(spec, "config", None)
    row_bytes = int(getattr(cfg_obj, "worker_kv_bytes_per_block", ROW_BYTES) or ROW_BYTES)
    view = make_view(view_rows, row_bytes)
    bp = bp_detector if bp_detector is not None else SimpleNamespace(
        high_water_s=0.05, low_water_s=0.025, failure_threshold=3)
    kw = {}
    if with_view and parent_ctx is None:
        kw["primary_kv_view"] = view
    if parent_ctx is not None:
        kw["parent_ctx"] = parent_ctx
    tier = vllm_tier_mod.RustFSKVTier(spec, "RustFSKVTier", backpressure_detector=bp, access_mode=access_mode,
                                      locality=locality, enable_kv_events=enable_kv_events, **kw, **kwargs)
    return tier, factory_instances[0], view
