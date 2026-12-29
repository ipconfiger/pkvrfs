"""TS-1: mock_vllm must match real vLLM 0.35 object/signature contracts."""
from __future__ import annotations

import ctypes
import dataclasses
import inspect
import importlib

import numpy as np
import pytest

from conftest import make_spec, make_view
from kvs3 import compat
from vllm.v1.core import kv_cache_utils
from vllm.v1.kv_offload.base import OffloadingConnectorStats
from vllm.v1.kv_offload.tiering.base import (
    JobResult, ReqContext, SecondaryTierManager, TieringOffloadingSpec, TransferJob,
)


def test_real_connector_path_and_old_path_removed():
    import kvs3.connector as conn
    from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import OffloadingConnector
    assert issubclass(conn.KvS3OffloadingConnector, OffloadingConnector)
    with pytest.raises(ModuleNotFoundError):
        importlib.import_module("vllm.v1.kv_connector.v1.offloading_connector")


def test_spec_has_real_shape_without_fake_attrs():
    spec = make_spec(tp_size=4, tokens_per_chunk=32, blocks_per_chunk=1, instance_id="eng-1")
    assert isinstance(spec, TieringOffloadingSpec)
    for fake in ("tp_size", "mla_single_copy", "instance_id", "tokens_per_chunk", "backpressure"):
        assert not hasattr(spec, fake), fake
    assert spec.config.parallel.tp_size == 4
    assert spec.config.engine_id == "eng-1"
    assert spec.config.cache.groups[0].tokens_per_block == 32
    assert spec.replicated_layout is False
    assert spec.async_init is False
    assert spec.blocks_per_chunk == 1
    assert spec.kv_events_config.enable_kv_cache_events is False
    assert compat.spec_tp_size(spec) == 4
    assert compat.spec_tokens_per_chunk(spec) == 32
    iid = compat.spec_instance_id(spec)
    assert iid and len(iid) <= 64 and all(c.isalnum() or c in "._-" for c in iid)


class _ConcreteManager(SecondaryTierManager):
    def drain_jobs(self):
        return None
    def get_finished_jobs(self):
        return []
    def lookup(self, key, req_context):
        return None
    def submit_load(self, job_metadata):
        return None
    def submit_store(self, job_metadata):
        return None


def test_secondary_tier_manager_signature_and_memoryview_buffer():
    sig = inspect.signature(SecondaryTierManager.__init__)
    assert "primary_kv_view" in sig.parameters and "tier_type" in sig.parameters
    assert "parent_ctx" not in sig.parameters
    base = bytearray(4 * 64)
    view = memoryview(base).cast("B", shape=(4, 64))
    assert isinstance(view, memoryview)
    assert view.shape == (4, 64) and view.strides == (64, 1) and view.nbytes == 256
    spec = make_spec()
    mgr = _ConcreteManager(spec, view, "RustFSKVTier")
    assert mgr.block_size_bytes == 64
    addr = ctypes.addressof(ctypes.c_char.from_buffer(view))
    assert addr != 0
    # Exporting a buffer must block resize with BufferError (real memoryview semantics).
    with pytest.raises(BufferError):
        base.extend(b"x")
    view.release()
    base.extend(b"x")  # released view no longer exports the buffer
    # 1D view is rejected by the manager row-stride contract.
    bad = _ConcreteManager(spec, bytearray(64), "RustFSKVTier")
    with pytest.raises(RuntimeError):
        _ = bad.block_size_bytes


def test_req_context_slots_readonly_and_job_result_clock_shape():
    ctx = ReqContext("r1", positions={b"k": 4}, kv_transfer_params={"a": 1}, num_prompt_tokens=16)
    assert hasattr(ReqContext, "__slots__")
    assert ctx.num_prompt_tokens == 16
    with pytest.raises(AttributeError):
        ctx.num_prompt_tokens = 32
    assert not hasattr(ctx, "max_load_tokens")
    assert ctx.get_offload_key_position(b"k") == 4
    names = {f.name for f in dataclasses.fields(JobResult)}
    assert "finished_at" not in names
    assert {"job_id", "success", "transfer_time", "transfer_bytes",
            "successful_keys", "deferred_release"} <= names
    job = TransferJob(1, [b"a"], [1, 2], ctx)
    assert isinstance(job.chunk_ids, np.ndarray)
    assert job.chunk_ids.dtype == np.int32
    assert job.materialize() is True


def test_none_hash_nonzero_and_stats_methods():
    assert isinstance(kv_cache_utils.NONE_HASH, bytes)
    assert len(kv_cache_utils.NONE_HASH) == 32
    assert kv_cache_utils.NONE_HASH != bytes(32)
    stats = OffloadingConnectorStats()
    stats.increase_counter("vllm:kv_offload_rustfs_requests_total", 2.0, ("op", "get"))
    stats.set_gauge("vllm:kv_offload_rustfs_fenced", 1.0, ())
    stats.set_gauge("vllm:kv_offload_rustfs_note", 3.0, ("a", "b"))
    stats.observe_histogram("vllm:kv_offload_rustfs_request_seconds", 0.5, ("op", "get"))
    assert stats.counters[("vllm:kv_offload_rustfs_requests_total", ("op", "get"))] == 2.0
    assert stats.gauges[("vllm:kv_offload_rustfs_fenced", ())] == 1.0
    assert stats.histograms == [("vllm:kv_offload_rustfs_request_seconds", 0.5, ("op", "get"))]
    assert stats.metrics["fenced"] == 1.0
