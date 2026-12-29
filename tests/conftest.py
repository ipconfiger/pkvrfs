import json
import os
import sys
import warnings
from pathlib import Path
from types import SimpleNamespace

import pytest

ROOT = Path(__file__).resolve().parents[1]
# Local development uses the source tree's python/ (with a maturin-built
# _native.abi3.so).  CI installs the wheel produced by the artifacts job and
# sets KVS3_USE_INSTALLED=1 so the installed package must be tested instead of
# silently shadowing it with source files.  When the source .so is absent we
# also prefer the installed package (design verification.md EN-01 §4).
_USE_INSTALLED = os.environ.get("KVS3_USE_INSTALLED", "").strip().lower() in (
    "1", "true", "yes", "on",
)
_SOURCE_NATIVE = ROOT / "python" / "kvs3" / "_native.abi3.so"
_PREFER_INSTALLED = _USE_INSTALLED or not _SOURCE_NATIVE.exists()
_PATH_ENTRIES = [ROOT / "tests" / "mock_vllm", ROOT / "tests"]
if not _PREFER_INSTALLED:
    _PATH_ENTRIES.insert(0, ROOT / "python")
for p in _PATH_ENTRIES:
    s = str(p)
    if s not in sys.path:
        sys.path.insert(0, s)

pytest_plugins = ["support.redlist"]

from support.fake_engine import (  # noqa: E402, F401
    FakeEngine, FakePackedEngine, FakeTypedEngine, FakePackedGetEngine, FakeRunEngine,
    unpack_keys,
)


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
        if status.get("strict"):
            raise RuntimeError(f"kvs3 native extension is stale: {status['reason']}")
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
    ctx = ReqContext(req_id, kv_transfer_params=kv_transfer_params)
    for key, value in pos.items():
        ctx.set_offload_key_position(key, value)
    ctx._state["num_prompt_tokens"] = num_prompt_tokens
    return ctx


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
    dp_index = int(kw.pop("data_parallel_index", 0))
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
        parallel=ParallelConfig(tp_size=tp_size, data_parallel_index=dp_index),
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
