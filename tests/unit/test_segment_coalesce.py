import json

import pytest

from conftest import (
    FakeTypedEngine,
    ROW_BYTES,
    build_tier,
    make_job,
    make_key,
    make_req_ctx,
    make_spec,
)
from kvs3 import vllm_tier
from kvs3.namespace import key_to_kid
from kvs3.vllm_tier import _Job
from vllm.v1.kv_offload.tiering.base import Completion


def _ctx(req_id, keys, cls="shared", num_prompt_tokens=100):
    positions = {k: (i + 1) * 4 for i, k in enumerate(keys)}
    return make_req_ctx(
        req_id, positions=positions,
        kv_transfer_params={"kvs3": {"class": cls}},
        num_prompt_tokens=num_prompt_tokens,
    )


def _seg_tier(monkeypatch, creds_file, max_chunks=4, mode="http", engine_cls=FakeTypedEngine,
              enable_events=False):
    overrides = {"io": {"segment_max_chunks": max_chunks},
                 "features": {"segment_v1_unsafe": True}}
    if mode != "http":
        overrides["rdma"] = {"mode": mode}
        overrides["features"]["rdma_unsafe"] = True
    spec = make_spec(enable_kv_cache_events=True) if enable_events else None
    return build_tier(
        monkeypatch, creds_file, cfg_overrides=overrides, spec=spec,
        enable_kv_events=enable_events, engine_cls=engine_cls,
    )


def test_coalesce_window_parts_results_metrics_and_events(monkeypatch, creds_file):
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=4, enable_events=True)
    keys = [make_key(i) for i in (1, 2, 3)]
    ctxs = [_ctx(f"r{i}", [keys[i]]) for i in range(3)]
    for ctx in ctxs:
        tier.on_new_request(ctx)

    for i, (key, ctx) in enumerate(zip(keys, ctxs)):
        tier.submit_store(make_job(101 + i, [key], chunk_ids=[20 + i], ctx=ctx))
        assert eng.puts_typed == []
        assert len(tier._pending_stores["shared"]) == i + 1
        assert tier.has_pending_work() is True
    assert tier._jobs == {}

    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 0.0)
    # has_pending_work() flushes expired buckets and then still reports in-flight work.
    assert tier.has_pending_work() is True
    assert tier._pending_stores == {}
    assert len(eng.puts_typed) == 1
    call = eng.puts_typed[0]
    assert call.job_id == 1 << 60
    assert call.job_id not in (101, 102, 103)
    assert call.keys == keys
    assert call.slots == [20, 21, 22]
    assert call.pos == [4, 4, 4]
    assert call.parents == [b"", b"", b""]
    assert call.cls == "shared"
    assert tier._metrics.gauges[("inflight", (("op", "put"),))] == 1

    # Split completion across three original jobs: ok / skipped / corrupt failure.
    eng.puts_typed.clear()
    eng.polled.append(Completion(
        call.job_id, [True, False, False], bytes=ROW_BYTES, seconds=0.3,
        finished_at=7.0, failures=(0, 7, 2),
    ))
    done = tier.get_finished_jobs()
    assert [r.job_id for r in done] == [101, 102, 103]
    assert [r.success for r in done] == [True, True, False]
    assert [r.transfer_bytes for r in done] == [ROW_BYTES, 0, 0]
    assert tier._metrics.counters[("store_jobs_total", (("result", "ok"),))] == 1
    assert tier._metrics.counters[("store_jobs_total", (("result", "skipped"),))] == 1
    assert tier._metrics.counters[("store_jobs_total", (("result", "failed"),))] == 1
    assert tier._metrics.counters[("bytes_total", (("op", "put"),))] == ROW_BYTES
    assert tier._metrics.histograms[("request_seconds", (("op", "put"),))] == [0.3, 0.3, 0.3]
    assert tier._metrics.histograms[("queue_seconds", (("op", "put"),))] == [0.0, 0.0, 0.0]
    assert tier._metrics.histograms[("service_seconds", (("op", "put"),))] == [0.3, 0.3, 0.3]
    assert tier._metrics.gauges[("inflight", (("op", "put"),))] == 0
    events = tier.take_events()
    assert len(events) == 1
    assert events[0].keys == [keys[0]]
    assert events[0].req_context is ctxs[0]
    assert tier.has_pending_work() is False


def test_coalesce_threshold_flushes_immediately(monkeypatch, creds_file):
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=3)
    keys = [make_key(i) for i in (1, 2, 3)]
    ctxs = [_ctx(f"r{i}", [keys[i]]) for i in range(3)]
    for ctx in ctxs:
        tier.on_new_request(ctx)

    for i in range(2):
        tier.submit_store(make_job(201 + i, [keys[i]], chunk_ids=[30 + i], ctx=ctxs[i]))
    assert eng.puts_typed == []
    tier.submit_store(make_job(203, [keys[2]], chunk_ids=[32], ctx=ctxs[2]))
    assert tier._pending_stores == {}
    assert len(eng.puts_typed) == 1
    call = eng.puts_typed[0]
    assert call.job_id >= 1 << 60
    assert call.keys == keys
    assert call.slots == [30, 31, 32]
    assert call.cls == "shared"

    eng.polled.append(Completion(
        call.job_id, [True, True, True], bytes=3 * ROW_BYTES, seconds=0.2,
        finished_at=8.0,
    ))
    done = tier.get_finished_jobs()
    assert [r.job_id for r in done] == [201, 202, 203]
    assert all(r.success and r.transfer_bytes == ROW_BYTES for r in done)
    assert tier._metrics.counters[("store_jobs_total", (("result", "ok"),))] == 3
    assert tier._metrics.counters[("bytes_total", (("op", "put"),))] == 3 * ROW_BYTES


def test_coalesce_multiple_classes_and_buckets(monkeypatch, creds_file):
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=2)
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    ctx_s1 = _ctx("rs1", [k1], cls="shared")
    ctx_s2 = _ctx("rs2", [k3], cls="shared")
    ctx_sess = _ctx("rq1", [k2], cls="session")
    for ctx in (ctx_s1, ctx_s2, ctx_sess):
        tier.on_new_request(ctx)

    # One key in each class stays pending; a second key in shared flushes only shared.
    tier.submit_store(make_job(301, [k1], chunk_ids=[1], ctx=ctx_s1))
    tier.submit_store(make_job(302, [k2], chunk_ids=[2], ctx=ctx_sess))
    assert set(tier._pending_stores) == {"shared", "session"}
    tier.submit_store(make_job(303, [k3], chunk_ids=[3], ctx=ctx_s2))
    assert list(tier._pending_stores) == ["session"]
    assert len(eng.puts_typed) == 1
    assert eng.puts_typed[0].keys == [k1, k3]
    assert eng.puts_typed[0].cls == "shared"

    # Expire the remaining bucket via get_finished_jobs.
    eng.polled.append(Completion(eng.puts_typed[0].job_id, [True, True],
                                 bytes=2 * ROW_BYTES, seconds=0.1, finished_at=1.0))
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 0.0)
    done = tier.get_finished_jobs()
    assert [r.job_id for r in done] == [301, 303]
    assert tier._pending_stores == {}
    assert len(eng.puts_typed) == 2
    assert eng.puts_typed[1].keys == [k2]
    assert eng.puts_typed[1].cls == "session"
    eng.polled.append(Completion(eng.puts_typed[1].job_id, [True],
                                 bytes=ROW_BYTES, seconds=0.1, finished_at=2.0))
    done = tier.get_finished_jobs()
    assert [r.job_id for r in done] == [302]


def test_coalesce_bypass_multikey_and_empty_plan(monkeypatch, creds_file):
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=4)
    k1, k2 = make_key(1), make_key(2)
    ctx = _ctx("rm", [k1, k2])
    tier.on_new_request(ctx)
    tier.submit_store(make_job(401, [k1, k2], chunk_ids=[4, 5], ctx=ctx))
    assert tier._pending_stores == {}
    assert len(eng.puts_typed) == 1
    assert eng.puts_typed[0].job_id == 401
    assert eng.puts_typed[0].keys == [k1, k2]
    eng.polled.append(Completion(401, [True, True], bytes=2 * ROW_BYTES,
                                 seconds=0.1, finished_at=1.0))
    done = tier.get_finished_jobs()
    assert done[0].job_id == 401 and done[0].transfer_bytes == 2 * ROW_BYTES

    # Empty plan (L4 dedup) still completes immediately with success/0 bytes.
    eng.present = {k1}
    tier.submit_store(make_job(402, [k1], chunk_ids=[6], ctx=ctx))
    assert tier._pending_stores == {}
    done = tier.get_finished_jobs()
    assert len(done) == 1
    assert done[0].job_id == 402 and done[0].success and done[0].transfer_bytes == 0


def test_coalesce_fallback_legacy_put_meta(monkeypatch, creds_file):
    from conftest import FakeEngine
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=4, engine_cls=FakeEngine)
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    # k1 is already present so k2's plan has a non-empty parent and is admitted.
    eng.present = {k1}
    ctx2 = _ctx("rp1", [k1, k2])
    ctx3 = _ctx("rp2", [k3])
    tier.on_new_request(ctx2)
    tier.on_new_request(ctx3)
    tier.submit_store(make_job(501, [k2], chunk_ids=[7], ctx=ctx2))
    tier.submit_store(make_job(502, [k3], chunk_ids=[8], ctx=ctx3))
    assert len(tier._pending_stores["shared"]) == 2
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 0.0)
    assert tier.get_finished_jobs() == []
    assert len(eng.puts) == 1
    p = eng.puts[0]
    assert p.job_id >= 1 << 60
    assert p.keys == [k2, k3]
    assert p.slots == [7, 8]
    assert json.loads(p.meta) == [
        {"key": key_to_kid(k2), "pos": 8, "parent": key_to_kid(k1), "class": "shared"},
        {"key": key_to_kid(k3), "pos": 4, "parent": "-", "class": "shared"},
    ]
    eng.polled.append(Completion(p.job_id, [True, True], bytes=2 * ROW_BYTES,
                                 seconds=0.1, finished_at=3.0))
    done = tier.get_finished_jobs()
    assert [r.job_id for r in done] == [501, 502]
    assert all(r.success and r.transfer_bytes == ROW_BYTES for r in done)


def test_coalesce_synthetic_id_skips_existing_job(monkeypatch, creds_file):
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=2)
    k1, k2 = make_key(1), make_key(2)
    ctx = _ctx("rc", [k2])
    tier.on_new_request(ctx)
    occupied = tier._synth_next
    tier._jobs[occupied] = _Job(True, [k1], ctx)
    tier.submit_store(make_job(601, [k2], chunk_ids=[9], ctx=ctx))
    tier.submit_store(make_job(602, [k2], chunk_ids=[10], ctx=ctx))
    # Second submit hit max_chunks=2 and flushed with the next free synthetic id.
    assert len(eng.puts_typed) == 1
    assert eng.puts_typed[0].job_id == occupied + 1
    assert tier._synth_next == occupied + 2
    assert occupied in tier._jobs


def test_coalesce_submit_exception_produces_failures(monkeypatch, creds_file):
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=2)
    k1, k2 = make_key(1), make_key(2)

    def boom(*args, **kwargs):
        raise RuntimeError("submit failed")

    eng.submit_put_typed = boom
    ctx1 = _ctx("re1", [k1])
    ctx2 = _ctx("re2", [k2])
    tier.on_new_request(ctx1)
    tier.on_new_request(ctx2)
    tier.submit_store(make_job(701, [k1], chunk_ids=[1], ctx=ctx1))
    tier.submit_store(make_job(702, [k2], chunk_ids=[2], ctx=ctx2))
    assert tier._pending_stores == {}
    assert tier._jobs == {}
    done = tier.get_finished_jobs()
    assert [r.job_id for r in done] == [701, 702]
    assert all(r.success is False and r.transfer_bytes == 0 for r in done)
    assert tier._metrics.counters[("store_jobs_total", (("result", "failed"),))] == 2
    assert tier._metrics.counters[("bytes_total", (("op", "put"),))] == 0
    assert tier._metrics.gauges[("inflight", (("op", "put"),))] == 0
    assert tier.has_pending_work() is False


def test_drain_flushes_pending_before_engine_drain(monkeypatch, creds_file):
    class OrderedEngine(FakeTypedEngine):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.order = []

        def submit_put_typed(self, *args, **kwargs):
            self.order.append("put")
            return super().submit_put_typed(*args, **kwargs)

        def drain(self, cancel_queued=True):
            self.order.append("drain")
            return super().drain(cancel_queued)

    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=4, engine_cls=OrderedEngine)
    k1, k2 = make_key(1), make_key(2)
    ctx1 = _ctx("rd1", [k1])
    ctx2 = _ctx("rd2", [k2])
    tier.on_new_request(ctx1)
    tier.on_new_request(ctx2)
    tier.submit_store(make_job(801, [k1], chunk_ids=[1], ctx=ctx1))
    tier.submit_store(make_job(802, [k2], chunk_ids=[2], ctx=ctx2))
    assert tier.has_pending_work() is True
    tier.drain_jobs()
    assert eng.order == ["put", "drain"]
    assert tier._pending_stores == {}
    assert eng.drained == [True]
    assert eng.awaited == 1


@pytest.mark.parametrize("max_chunks,mode", [(0, "http"), (4, "get"), (4, "rdma")])
def test_coalesce_disabled_paths_submit_directly(monkeypatch, creds_file, max_chunks, mode):
    tier, eng, _ = _seg_tier(
        monkeypatch, creds_file, max_chunks=max_chunks, mode=mode,
    )
    k1 = make_key(1)
    ctx = _ctx("rd", [k1])
    tier.on_new_request(ctx)
    tier.submit_store(make_job(901, [k1], chunk_ids=[3], ctx=ctx))
    assert tier._pending_stores == {}
    assert len(eng.puts_typed) == 1
    assert eng.puts_typed[0].job_id == 901
    assert eng.puts_typed[0].keys == [k1]
    assert tier.has_pending_work() is True
