"""DP-01 Python completion contract tests."""
from __future__ import annotations

import logging
from types import SimpleNamespace

import pytest

from kvs3 import vllm_tier
from kvs3.vllm_tier import FAIL_CANCELLED, FAIL_CORRUPT, FAIL_OK, FAIL_SKIPPED, FAIL_TRANSIENT, _store_success
from vllm.v1.kv_offload.tiering.base import Completion
from conftest import (FakeTypedEngine, ROW_BYTES, build_tier, make_job, make_key,
                      make_req_ctx, make_spec)


def test_mock_completion_fields_contract_types():
    c = Completion(1, [True, False], bytes=10, seconds=0.3, finished_at=2.5,
                   failures=(0, 4), outcome="partial", queue_seconds=0.1,
                   service_seconds=0.2, retries=2, merged=True, release_token=9)
    assert type(c.failures) is tuple and all(type(x) is int for x in c.failures)
    assert c.failures == (0, 4)
    assert isinstance(c.outcome, str)
    assert isinstance(c.queue_seconds, float) and isinstance(c.service_seconds, float)
    assert type(c.retries) is int and isinstance(c.finished_at, float)
    assert isinstance(c.merged, bool)
    assert c.seconds == pytest.approx(0.3)
    for name in ("job_id", "ok", "bytes", "seconds", "failures", "outcome",
                 "queue_seconds", "service_seconds", "retries", "finished_at",
                 "release_token", "merged"):
        assert hasattr(c, name), name


def test_store_success_matrix():
    assert _store_success("ok", ())
    assert _store_success("skipped", (FAIL_SKIPPED,))
    assert _store_success("cancelled", (FAIL_CANCELLED,))
    assert _store_success("queue_expired", (FAIL_CANCELLED,))
    assert _store_success("partial", (FAIL_OK, FAIL_SKIPPED))
    assert not _store_success("partial", (FAIL_OK, FAIL_CORRUPT))
    assert not _store_success("error", (FAIL_TRANSIENT,))
    assert _store_success("error", (FAIL_OK,))


def test_codes_validates_tuple_and_reports_once(monkeypatch, caplog, creds_file):
    tier, _eng, _ = build_tier(monkeypatch, creds_file)
    monkeypatch.setattr(vllm_tier, "_CONTRACT_BROKEN_REPORTED", False)
    logger = logging.getLogger("kvs3.tier")
    monkeypatch.setattr(logger, "propagate", True)
    logger.addHandler(caplog.handler)
    try:
        caplog.set_level(logging.WARNING, logger="kvs3.tier")
        c_bytes = SimpleNamespace(failures=b"\x01\x02", ok=[True, False])
        assert tier._codes(c_bytes) == (1, 2)
        assert "event=ffi_contract_broken type=bytes" in caplog.text
        caplog.clear()
        c_list = SimpleNamespace(failures=[0, 7], ok=[True, False])
        assert tier._codes(c_list) == (0, 7)
        assert "event=ffi_contract_broken" not in caplog.text  # once per process
        c_bad = SimpleNamespace(failures=("bad",), ok=[False])
        assert tier._codes(c_bad) == (FAIL_TRANSIENT,)
        c_none = SimpleNamespace(failures=None, ok=[True, False])
        assert tier._codes(c_none) == (FAIL_OK, FAIL_TRANSIENT)
        c_tuple = SimpleNamespace(failures=(0, 1), ok=[True, False])
        assert tier._codes(c_tuple) == (0, 1)
    finally:
        logger.removeHandler(caplog.handler)


def test_load_ok_fast_path_and_outcome_metrics(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8})
    tier.on_new_request(ctx)
    tier.submit_load(make_job(1, [k1, k2], ctx=ctx))
    # outcome=ok uses the fast path and does not inspect failures.
    c = Completion(1, [True, True], bytes=2 * ROW_BYTES, seconds=0.4, finished_at=9.0,
                   failures=b"\x00\x00", outcome="ok", queue_seconds=0.1,
                   service_seconds=0.3, retries=1)
    eng.polled.append(c)
    done = tier.get_finished_jobs()
    assert len(done) == 1 and done[0].success is True
    assert done[0].successful_keys is None
    assert done[0].transfer_time == pytest.approx(0.3)
    assert done[0].transfer_bytes == 2 * ROW_BYTES
    assert ("load_outcome_total", (("outcome", "ok"),)) in tier._metrics.counters
    assert tier._metrics.histograms[("queue_seconds", (("op", "get"),))] == [0.1]
    assert tier._metrics.histograms[("service_seconds", (("op", "get"),))] == [0.3]

    # Non-ok load returns successful_keys where code == 0, uses service time.
    tier.submit_load(make_job(2, [k1, k2], ctx=ctx))
    c2 = Completion(2, [True, False], bytes=ROW_BYTES, seconds=0.5, finished_at=10.0,
                    failures=(0, 1), outcome="partial", queue_seconds=0.2,
                    service_seconds=0.3)
    eng.polled.append(c2)
    done2 = tier.get_finished_jobs()
    assert done2[0].success is False
    assert done2[0].successful_keys == (k1,)
    assert done2[0].transfer_time == pytest.approx(0.3)
    assert ("load_outcome_total", (("outcome", "partial"),)) in tier._metrics.counters
    assert ("load_failure_total", (("reason", "not_found"),)) in tier._metrics.counters

    # deadline only for queue_expired / transfer_timeout.
    for jid, outcome in ((3, "queue_expired"), (4, "transfer_timeout"), (5, "cancelled")):
        tier.submit_load(make_job(jid, [k1], ctx=ctx))
        eng.polled.append(Completion(jid, [False], bytes=0, seconds=0.1,
                                     finished_at=11.0, failures=(4,), outcome=outcome))
        before = tier._metrics.counters.get(("load_deadline_total", ()), 0.0)
        tier.get_finished_jobs()
        after = tier._metrics.counters.get(("load_deadline_total", ()), 0.0)
        assert after == before + (1 if outcome in ("queue_expired", "transfer_timeout") else 0)
        assert ("load_outcome_total", (("outcome", outcome),)) in tier._metrics.counters


def test_store_result_clean_outcomes_success(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1 = make_key(1)
    ctx = make_req_ctx("r", positions={k1: 4},
                       kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=16)
    tier.on_new_request(ctx)
    cases = [
        (10, "skipped", (FAIL_SKIPPED,), True, "skipped"),
        (11, "cancelled", (FAIL_CANCELLED,), True, "skipped"),
        (12, "queue_expired", (FAIL_CANCELLED,), True, "skipped"),
        (13, "partial", (FAIL_OK,), True, "ok"),
        (14, "error", (FAIL_CORRUPT,), False, "failed"),
    ]
    for jid, outcome, codes, expect_success, result in cases:
        tier.submit_store(make_job(jid, [k1], ctx=ctx))
        eng.polled.append(Completion(jid, [expect_success], bytes=0, seconds=0.1,
                                     finished_at=1.0, failures=codes, outcome=outcome))
        res = tier.get_finished_jobs()[0]
        assert res.success is expect_success, (outcome, codes)
        key = ("store_jobs_total", (("result", result),))
        assert key in tier._metrics.counters



def _ctx(req_id, keys, cls="shared", num_prompt_tokens=100):
    positions = {k: (i + 1) * 4 for i, k in enumerate(keys)}
    return make_req_ctx(
        req_id, positions=positions,
        kv_transfer_params={"kvs3": {"class": cls}},
        num_prompt_tokens=num_prompt_tokens,
    )


def _seg_tier(monkeypatch, creds_file, max_chunks=4, engine_cls=FakeTypedEngine):
    overrides = {"io": {"segment_max_chunks": max_chunks},
                 "features": {"segment_v1_unsafe": True}}
    return build_tier(
        monkeypatch, creds_file, cfg_overrides=overrides,
        spec=make_spec(), engine_cls=engine_cls,
    )


def test_real_native_completion_exposes_merged_getter():
    from kvs3 import _native
    assert hasattr(_native.Completion, "merged")
    fields = dir(_native.Completion)
    for name in ("job_id", "ok", "failures", "outcome", "bytes", "seconds",
                 "queue_seconds", "service_seconds", "retries", "finished_at",
                 "release_token", "merged"):
        assert name in fields, name


def test_merged_store_completion_reports_zero_transfer_bytes(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file, engine_cls=FakeTypedEngine)
    k1 = make_key(1)
    ctx = _ctx("merged1", [k1])
    tier.on_new_request(ctx)
    tier.submit_store(make_job(120, [k1], chunk_ids=[1], ctx=ctx))
    job_id = eng.puts_typed[0].job_id
    eng.polled.append(Completion(
        job_id, [True], bytes=ROW_BYTES, seconds=0.1, finished_at=1.0,
        failures=(0,), outcome="ok", merged=True,
    ))
    done = tier.get_finished_jobs()
    assert len(done) == 1 and done[0].success is True
    assert done[0].transfer_bytes == 0
    # Real transferred bytes are still accounted in the tier metric.
    assert tier._metrics.counters[("bytes_total", (("op", "put"),))] == ROW_BYTES

    # Default merged=False preserves per-store byte reporting.
    k2 = make_key(2)
    ctx2 = _ctx("merged2", [k2])
    tier.on_new_request(ctx2)
    tier.submit_store(make_job(121, [k2], chunk_ids=[2], ctx=ctx2))
    job_id2 = eng.puts_typed[1].job_id
    eng.polled.append(Completion(
        job_id2, [True], bytes=ROW_BYTES, seconds=0.1, finished_at=2.0,
        failures=(0,), outcome="ok",
    ))
    done2 = tier.get_finished_jobs()
    assert done2[0].transfer_bytes == ROW_BYTES
    assert tier._metrics.counters[("bytes_total", (("op", "put"),))] == 2 * ROW_BYTES


def test_coalesced_merged_segment_store_reports_zero_per_part(monkeypatch, creds_file):
    monkeypatch.setattr(vllm_tier, "SEGMENT_COALESCE_S", 100.0)
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=2)
    k1, k2 = make_key(1), make_key(2)
    ctx1, ctx2 = _ctx("cm1", [k1]), _ctx("cm2", [k2])
    tier.on_new_request(ctx1)
    tier.on_new_request(ctx2)
    tier.submit_store(make_job(201, [k1], chunk_ids=[1], ctx=ctx1))
    tier.submit_store(make_job(202, [k2], chunk_ids=[2], ctx=ctx2))
    assert len(eng.puts_typed) == 1
    call = eng.puts_typed[0]
    eng.polled.append(Completion(
        call.job_id, [True, True], bytes=2 * ROW_BYTES, seconds=0.2,
        finished_at=3.0, failures=(0, 0), outcome="ok", merged=True,
    ))
    done = tier.get_finished_jobs()
    assert [r.job_id for r in done] == [201, 202]
    assert [r.transfer_bytes for r in done] == [0, 0]
    assert all(r.success for r in done)
    assert tier._metrics.counters[("bytes_total", (("op", "put"),))] == 2 * ROW_BYTES
