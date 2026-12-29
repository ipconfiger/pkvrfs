"""Store semantics red assertion (RC-64): policy skips are not layer failures."""
from __future__ import annotations


def _bp_stats(detector):
    raw = getattr(detector, "stats", None)
    if callable(raw):
        return raw()
    return dict(raw or {})


def _cascade_failures(driver, failed_metric):
    for attr in ("cascade_job_failures", "_cascade_job_failures"):
        val = getattr(driver.mgr, attr, None)
        if val is not None:
            return val
    get_stats = getattr(driver.mgr, "get_stats", None)
    if callable(get_stats):
        try:
            stats = get_stats()
        except Exception:  # noqa: BLE001
            stats = None
        metrics = getattr(stats, "metrics", None)
        if isinstance(metrics, dict):
            for name, value in metrics.items():
                if "cascade_job_failures" in str(name):
                    return value
    return failed_metric


def test_policy_skip_is_success(env, engine_kind):
    busy_key = env.make_keys(1)[0]
    tomb_key = env.make_keys(1)[0]
    budget_key = env.make_keys(1)[0]

    # Publish one key, then retire (tombstone) it in kvcat.
    pub = env.make_driver(instance_id="rc64-pub")
    ctx_pub = env.new_request(pub, "rc64-pub-req", [tomb_key])
    env.store_wait(pub, ctx_pub, [tomb_key])
    env.mark_tombstoned(pub, [tomb_key])
    env.close_driver(pub)

    target = env.make_driver(
        instance_id="rc64-target",
        failure_threshold=3,
        overrides={"write_policy": {"static_rate_bytes_s": 1}},
    )
    env.claim_busy(target, [busy_key], owner="other-instance")

    # Job 1: busy (claim held by another instance) -> FAIL_SKIPPED.
    ctx1 = env.new_request(target, "rc64-busy", [busy_key])
    env.store_wait(target, ctx1, [busy_key])
    # Job 2: tombstoned -> FAIL_SKIPPED.
    ctx2 = env.new_request(target, "rc64-tomb", [tomb_key])
    env.store_wait(target, ctx2, [tomb_key])
    # Job 3: budget rejection -> FAIL_SKIPPED.
    env.drain_budget(target)
    ctx3 = env.new_request(target, "rc64-budget", [budget_key])
    env.store_wait(target, ctx3, [budget_key])

    bp = target.tier.bp_detector
    stats = _bp_stats(bp)
    consecutive = stats.get("consecutive_store_failures")
    assert consecutive == 0, f"consecutive_store_failures={consecutive!r} stats={stats!r}"
    assert bp.is_under_pressure() is False
    failed_metric = target.tier._metrics.counters.get(
        ("store_jobs_total", (("result", "failed"),)), 0.0)
    skipped_metric = target.tier._metrics.counters.get(
        ("store_jobs_total", (("result", "skipped"),)), 0.0)
    assert _cascade_failures(target, failed_metric) == 0, failed_metric
    assert failed_metric == 0.0
    assert skipped_metric >= 3.0, f"store_jobs_total{{result=skipped}}={skipped_metric}"
    for result in target.observed_results:
        assert result.success is True, result
        if getattr(result, "transfer_bytes", 0):
            raise AssertionError(f"skip job transferred bytes: {result}")
