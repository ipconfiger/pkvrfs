"""submit_store entry: cascade stores, exists, read-only, byte accounting."""
from __future__ import annotations


def test_submit_store_success(env, engine_kind):
    keys = env.make_keys(2)
    a = env.make_driver(instance_id="store-a")
    ctx = env.new_request(a, "store-req", keys)
    env.store_wait(a, ctx, keys)
    patterns = {k: env.fill_for(k, a.row)(k) for k in keys}
    successes = [r for r in a.observed_results if r.success]
    assert any(r.transfer_bytes == 2 * a.row for r in successes), \
        [(r.success, r.transfer_bytes) for r in a.observed_results]
    assert a.tier._metrics.counters.get(("bytes_total", (("op", "put"),)), 0.0) == 2 * a.row
    b = env.make_driver(instance_id="store-b")
    hits, _ctx_b = env.lookup(b, keys, expected=len(keys))
    assert hits == len(keys)
    b.run_until_idle()
    rows = b.all_row_bytes()
    for k in keys:
        assert patterns[k] in rows


def test_submit_store_exists_skips_success(env, engine_kind):
    key = env.make_keys(1)[0]
    a = env.make_driver(instance_id="exists-a")
    ctx = env.new_request(a, "exists-1", [key])
    env.store_wait(a, ctx, [key])
    before = a.tier._metrics.counters.get(("bytes_total", (("op", "put"),)), 0.0)
    assert before == a.row
    before_results = len(a.observed_results)
    before_calls = a.submit_store_calls
    ctx2 = env.new_request(a, "exists-2", [key])
    env.store_wait(a, ctx2, [key])
    if len(a.observed_results) > before_results:
        last = a.observed_results[-1]
        assert last.success is True
        assert last.transfer_bytes == 0
    else:
        # The manager skipped submitting a second store for an existing key.
        assert a.submit_store_calls == before_calls
    after = a.tier._metrics.counters.get(("bytes_total", (("op", "put"),)), 0.0)
    assert after == before
    failed = a.tier._metrics.counters.get(("store_jobs_total", (("result", "failed"),)), 0.0)
    assert failed == 0.0


def test_submit_store_readonly_instance_receives_no_jobs(env, engine_kind):
    key = env.make_keys(1)[0]
    ro = env.make_driver(instance_id="readonly-a", access_mode="read")
    ctx = env.new_request(ro, "readonly-req", [key])
    ro.store(ctx, [key], env.fill_for(key, ro.row))
    ro.run_until_idle()
    assert ro.submit_store_calls == 0, ro.submit_store_calls
    assert ro.tier._jobs == {}
    if engine_kind == "fake":
        assert key not in env.backend.data


def test_submit_store_bytes_accounting(env, engine_kind):
    keys = env.make_keys(2)
    a = env.make_driver(instance_id="bytes-a")
    ctx = env.new_request(a, "bytes-req", keys)
    env.store_wait(a, ctx, keys)
    results = [r for r in a.observed_results if r.success and r.transfer_bytes > 0]
    assert results, [(r.success, r.transfer_bytes) for r in a.observed_results]
    assert results[-1].transfer_bytes == len(keys) * a.row
    assert a.tier._metrics.counters.get(("bytes_total", (("op", "put"),)), 0.0) == len(keys) * a.row
