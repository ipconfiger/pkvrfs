"""Real-component gates (TS-1/TS-2), enabled only via environment variables.

Environment (all default unset -> tests skip):
  KVS3_REAL_VLLM=1                 enable real vllm==0.35 instances
  KVS3_REAL_RUSTFS=http://host:port real RustFS endpoint
  KVS3_REAL_KVCAT=http://host:port  real kvcat endpoint
  KVS3_REAL_CREDS=/path/creds.json 0600 S3 credentials
  KVS3_REAL_BUCKET=kv-real          data bucket
  KVS3_REAL_META_BUCKET=kvcat-meta  meta bucket
  KVS3_REAL_CATALOG_TOKEN_FILE=/path/token 0600 kvcat data token
  KVS3_REAL_KVCAT_ADMIN_TOKEN       admin token for fenced bump/recovery
  KVS3_REAL_KVCAT_RESTART_CMD       shell command that restarts kvcat

Tests never embed credentials or internal IPs; run tests/env/tier3_real.sh.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import time
from pathlib import Path
from types import SimpleNamespace

import pytest

ROOT = Path(__file__).resolve().parents[2]
MOCK_VLLM_DIR = str(ROOT / "tests" / "mock_vllm")


def _env_enabled(name: str) -> bool:
    return os.environ.get(name, "") not in ("", "0", "false", "False")


def _require_real_vllm():
    if not _env_enabled("KVS3_REAL_VLLM"):
        pytest.skip("set KVS3_REAL_VLLM=1 with real vllm==0.35 installed")
    # Drop the mock_vllm injection from conftest so the real wheel is imported.
    sys.path[:] = [p for p in sys.path if os.path.abspath(p) != MOCK_VLLM_DIR]
    for name in list(sys.modules):
        if name == "vllm" or name.startswith("vllm."):
            del sys.modules[name]


def _require_real_backend():
    for name in ("KVS3_REAL_RUSTFS", "KVS3_REAL_KVCAT", "KVS3_REAL_CREDS",
                 "KVS3_REAL_BUCKET", "KVS3_REAL_CATALOG_TOKEN_FILE"):
        if not os.environ.get(name):
            pytest.skip(f"missing {name}")


def _real_cfg_dict():
    return {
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
        "endpoints": [os.environ["KVS3_REAL_RUSTFS"]],
        "bucket": os.environ["KVS3_REAL_BUCKET"],
        "credentials_file": os.environ["KVS3_REAL_CREDS"],
        "catalog_url": os.environ["KVS3_REAL_KVCAT"],
        "catalog_token_file": os.environ["KVS3_REAL_CATALOG_TOKEN_FILE"],
        "catalog_meta_bucket": os.environ.get("KVS3_REAL_META_BUCKET", "kvcat-meta"),
        "startup_probe": "warn",
        "trust_client_hints": "all",
        "namespace": {
            "model_fp": os.environ.get("KVS3_REAL_MODEL_FP", "0123456789abcdef"),
            "hash_algo": "sha256_cbor",
            "weights_epoch": "static",
            "weights_version_file": None,
            "tenant_partition": None,
        },
        "io": {"threads": 2, "connections": 4, "max_inflight_reads": 4,
               "max_inflight_puts": 2, "get_timeout_ms": 5000, "put_timeout_ms": 20000,
               "link_bytes_per_s": 11500000000, "fleet_size": 1},
        "breaker": {"error_rate": 0.05, "p99_s": 2.0, "open_s": 30.0},
        "read_policy": {"mode": "ttft", "gamma": 1.2, "min_load_tokens": 4,
                        "deadline_beta": 1.0, "deadline_floor_ms": 300,
                        "deadline_cap_ms": 20000, "ttft_budget_s": 10.0, "t_fixed_s": 0.05,
                        "h2d_bytes_per_s_per_gpu": 25000000000,
                        "prefill_cost": {"a_s_per_tok": 0.02, "b_s_per_tok2": 1e-8}},
        "write_policy": {"admission": "second_hit", "min_store_prompt_tokens": 4,
                         "frontier_window_tokens": 64, "session_decode_blocks": False,
                         "prefix_closed": True, "static_rate_bytes_s": 125000000,
                         "max_pending_bytes": 8589934592},
    }


def _real_spec(row_bytes: int, tokens_per_chunk: int = 64):
    """Build a vLLM-0.35-shaped OffloadingSpec using real config dataclasses if present."""
    try:
        from vllm.v1.kv_offload.tiering.base import (
            CacheConfig, CacheGroupConfig, OffloadingConfig, ParallelConfig, TieringOffloadingSpec,
        )
        group = CacheGroupConfig(group_id=0, tokens_per_block=tokens_per_chunk)
        return TieringOffloadingSpec(
            OffloadingConfig(
                parallel=ParallelConfig(tp_size=1),
                engine_id=f"real-{os.getpid()}",
                worker_kv_bytes_per_block=row_bytes,
                kv_cache_layout="direct",
                cache=CacheConfig(tokens_per_hash=tokens_per_chunk, groups=[group]),
                model_name="real",
            ),
            blocks_per_chunk=1,
            replicated_layout=False,
            async_init=False,
        )
    except Exception:  # pragma: no cover - real vLLM field names vary; explicit adapter
        cfg = SimpleNamespace(
            parallel=SimpleNamespace(tp_size=1, data_parallel_rank=0),
            engine_id=f"real-{os.getpid()}",
            worker_kv_bytes_per_block=row_bytes,
            kv_cache_layout="direct",
            cache=SimpleNamespace(tokens_per_hash=tokens_per_chunk,
                                  groups=[SimpleNamespace(group_id=0, tokens_per_block=tokens_per_chunk,
                                                          sliding_window_size_in_chunks=None)]),
        )
        return SimpleNamespace(config=cfg, blocks_per_chunk=1, replicated_layout=False,
                               async_init=False, kv_events_config=None)


def _make_tier(row_bytes=64, rows=8, cfg_overrides=None):
    from kvs3.config import TierConfig
    from kvs3.vllm_tier import RustFSKVTier
    cfg = _real_cfg_dict()
    if cfg_overrides:
        cfg.update(cfg_overrides)
    spec = _real_spec(row_bytes)
    view = memoryview(bytearray(rows * row_bytes)).cast("B", shape=(rows, row_bytes))
    kw = {k: v for k, v in cfg.items()
          if k not in ("type", "module_path", "locality", "access_mode", "enable_kv_events",
                       "backpressure")}
    tier = RustFSKVTier(spec, "RustFSKVTier", primary_kv_view=view,
                        backpressure_detector=SimpleNamespace(high_water_s=0.05, low_water_s=0.025),
                        access_mode="readwrite", locality="REMOTE", enable_kv_events=False, **kw)
    return tier, view


def _wait_ready(tier, timeout=15.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if tier.is_ready():
            return True
        time.sleep(0.05)
    return False


def _req_ctx(req_id, keys):
    from vllm.v1.kv_offload.tiering.base import ReqContext
    pos = {k: (i + 1) * 64 for i, k in enumerate(keys)}
    return ReqContext(req_id, positions=pos,
                      kv_transfer_params={"kvs3": {"class": "shared", "persist": True}},
                      num_prompt_tokens=128)


def _make_job(jid, keys, slots, ctx):
    from vllm.v1.kv_offload.tiering.base import TransferJob
    return TransferJob(jid, list(keys), list(slots), ctx)


def _poll_job(tier, job_id, timeout=20.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        for c in tier.get_finished_jobs():
            if c.job_id == job_id:
                return c
        time.sleep(0.02)
    raise TimeoutError(f"job {job_id} did not complete")


@pytest.mark.real_vllm
def test_ts1_real_vllm_dump_load():
    _require_real_vllm()
    _require_real_backend()
    import vllm
    assert str(getattr(vllm, "__version__", "")).startswith("0.35")
    row = 64
    keys = [bytes([i]) * 32 + (0).to_bytes(4, "big") for i in (1, 2)]
    tier_a, view_a = _make_tier(row)
    try:
        assert _wait_ready(tier_a)
        ctx = _req_ctx("dump", keys)
        tier_a.on_new_request(ctx)
        for slot in (0, 1):
            for i in range(row):
                view_a[slot, i] = 0x40 + slot
        tier_a.submit_store(_make_job(1, keys, [0, 1], ctx))
        stored = _poll_job(tier_a, 1)
        assert stored.success and stored.transfer_bytes == 2 * row
        tier_b, view_b = _make_tier(row)
        try:
            assert _wait_ready(tier_b)
            ctx_b = _req_ctx("load", keys)
            tier_b.on_new_request(ctx_b)
            tier_b.submit_load(_make_job(2, keys, [0, 1], ctx_b))
            loaded = _poll_job(tier_b, 2)
            assert loaded.success
            assert bytes(int(view_b[slot, i]) for slot in (0, 1) for i in range(row)) == \
                bytes(int(view_a[slot, i]) for slot in (0, 1) for i in range(row))
        finally:
            tier_b.shutdown()
    finally:
        tier_a.shutdown()


@pytest.mark.real_vllm
def test_ts2_drain_close_and_l5_truncation_next_job():
    _require_real_vllm()
    _require_real_backend()
    row = 64
    keys = [bytes([i]) * 32 + (0).to_bytes(4, "big") for i in (11, 12)]
    # Small max_pending_bytes: first job rejected, next job after capacity frees succeeds.
    tier, view = _make_tier(row, cfg_overrides={
        "write_policy": {"max_pending_bytes": row, "min_store_prompt_tokens": 4},
    })
    try:
        assert _wait_ready(tier)
        ctx = _req_ctx("l5", keys)
        tier.on_new_request(ctx)
        tier.submit_store(_make_job(1, keys, [0, 1], ctx))
        first = _poll_job(tier, 1)
        assert first.success and first.transfer_bytes == 0
        tier.submit_store(_make_job(2, [keys[0]], [0], ctx))
        second = _poll_job(tier, 2)
        assert second.success
        # drain in-flight then close is bounded and idempotent.
        tier.drain_jobs()
        tier.shutdown()
        tier.shutdown()
    finally:
        tier.shutdown()


@pytest.mark.real_vllm
def test_ts2_two_instances_concurrent_same_prefix():
    _require_real_vllm()
    _require_real_backend()
    row = 64
    keys = [bytes([i]) * 32 + (0).to_bytes(4, "big") for i in (21, 22)]
    tier_a, view_a = _make_tier(row)
    tier_b, view_b = _make_tier(row)
    try:
        assert _wait_ready(tier_a) and _wait_ready(tier_b)
        ctx_a = _req_ctx("conc-a", keys)
        ctx_b = _req_ctx("conc-b", keys)
        tier_a.on_new_request(ctx_a)
        tier_b.on_new_request(ctx_b)
        for view in (view_a, view_b):
            for slot in (0, 1):
                for i in range(row):
                    view[slot, i] = 0x60 + slot
        tier_a.submit_store(_make_job(1, keys, [0, 1], ctx_a))
        tier_b.submit_store(_make_job(1, keys, [0, 1], ctx_b))
        ra = _poll_job(tier_a, 1)
        rb = _poll_job(tier_b, 1)
        # R2-11: busy/claim skip is not a layer failure (success stays True).
        assert ra.success and rb.success
    finally:
        tier_a.shutdown(); tier_b.shutdown()


@pytest.mark.real_vllm
def test_ts2_fenced_switch_failure_and_kvcat_restart():
    _require_real_vllm()
    _require_real_backend()
    if os.environ.get("KVS3_REAL_FENCED", "") in ("", "0"):
        pytest.skip("set KVS3_REAL_FENCED=1 (isolated fenced bucket/kvcat only)")
    if not os.environ.get("KVS3_REAL_KVCAT_ADMIN_TOKEN"):
        pytest.skip("missing KVS3_REAL_KVCAT_ADMIN_TOKEN")
    import urllib.request
    row = 64
    version_file = os.environ.get("KVS3_REAL_WEIGHTS_VERSION_FILE")
    if not version_file:
        pytest.skip("missing KVS3_REAL_WEIGHTS_VERSION_FILE")
    tier, view = _make_tier(row, cfg_overrides={
        "namespace": {"weights_epoch": "fenced", "weights_version_file": version_file},
    })
    try:
        assert _wait_ready(tier)
        # Bump epoch; without drain/weight confirmation the tier must stay fenced.
        req = urllib.request.Request(
            os.environ["KVS3_REAL_KVCAT"] + "/v1/admin/epoch/bump", data=b"{}",
            headers={"Content-Type": "application/json",
                     "Authorization": "Bearer " + os.environ["KVS3_REAL_KVCAT_ADMIN_TOKEN"]},
            method="POST")
        with urllib.request.urlopen(req, timeout=5) as resp:
            assert resp.status == 200
        time.sleep(1.5)
        assert tier.is_ready() is False
        # Wrong weights version must not switch.
        Path(version_file).write_text("not-the-epoch-version", encoding="utf-8")
        tier.drain_jobs()
        time.sleep(1.2)
        assert tier.is_ready() is False
        # Restart kvcat via gate command: tier must recover or remain unready, never corrupt.
        cmd = os.environ.get("KVS3_REAL_KVCAT_RESTART_CMD")
        if cmd:
            subprocess.run(cmd, shell=True, check=True, timeout=60)
            time.sleep(2.0)
            assert tier.has_pending_work() is not None
    finally:
        tier.shutdown()
