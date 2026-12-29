"""get_finished_jobs entry: exactly once, batches, late/unknown job ids."""
from __future__ import annotations

from collections import Counter

import driver as drv


def _submit_one(d, env, rid):
    keys = env.make_keys(1)
    ctx = env.new_request(d, rid, keys)
    d.store(ctx, keys, env.fill_for(keys[0], d.row))
    return keys


def test_get_finished_jobs_each_job_once(env, engine_kind):
    d = env.make_driver(instance_id="finished-a")
    for i in range(3):
        _submit_one(d, env, f"finished-{i}")
    d.run_until_idle()
    got = [r.job_id for r in d.observed_results]
    assert got, "no job results observed"
    counts = Counter(got)
    assert all(v == 1 for v in counts.values()), counts
    assert set(got) == set(d.submitted_store_job_ids)
    assert len(got) == len(d.submitted_store_job_ids)


def test_get_finished_jobs_multiple_per_call(env, engine_kind):
    handles = {}

    def wrap(inner):
        proxy = drv.PollBufferProxy(inner, min_batch=3)
        handles["proxy"] = proxy
        return proxy

    d = env.make_driver(instance_id="batch-a", engine_wrap=wrap)
    for i in range(3):
        _submit_one(d, env, f"batch-{i}")
    d.run_until_idle(timeout=20.0)
    largest = max((len(b) for b in d.get_finished_batches), default=0)
    assert largest >= 2, f"max results in one call was {largest}"


def test_get_finished_jobs_late_and_unknown_ids(env, engine_kind):
    handles = {}

    def wrap(inner):
        proxy = drv.ExtraCompletionProxy(inner, unknown_job_id=987654321)
        handles["proxy"] = proxy
        return proxy

    d = env.make_driver(instance_id="late-a", engine_wrap=wrap)
    _submit_one(d, env, "late-1")
    assert d.submitted_store_job_ids, "no job id recorded"
    handles["proxy"].late_job_id = d.submitted_store_job_ids[-1]
    d.run_until_idle()
    _submit_one(d, env, "late-2")
    d.run_until_idle()
    assert d.mgr.has_pending_work() is False
    got = [r.job_id for r in d.observed_results]
    counts = Counter(got)
    assert all(v == 1 for v in counts.values()), counts
    assert set(got) == set(d.submitted_store_job_ids)
    assert 987654321 not in got
    assert len(got) == 2
    assert d.tier._jobs == {}
