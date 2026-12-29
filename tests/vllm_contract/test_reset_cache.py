"""reset_cache entry: in-flight reset, paused lookup, flush restore, shm."""
from __future__ import annotations

import os
import time


def _reset_cache(d):
    with d.mgr.lock:
        d.mgr.reset_cache()


def _on_reset_flushed(d):
    with d.mgr.lock:
        d.mgr.on_reset_flushed()


def test_reset_cache_with_in_flight_jobs_no_assert(env, engine_kind):
    keys = env.make_keys(2)
    d = env.make_driver(instance_id="reset-inflight")
    ctx = env.new_request(d, "reset-inflight-req", keys)
    if engine_kind == "native":
        ns = d.tier.ns_id
        rules = []
        for i, k in enumerate(keys):
            rules.append({"id": f"reset-delay-{i}", "op": "PUT",
                          "key": env.object_key(ns, k), "delay_ms": 300})
        env.services.s3.set_faults(rules)
    try:
        d.store(ctx, keys, lambda k: env.fill_for(k, d.row)(k))
        time.sleep(0.05)
        _reset_cache(d)
    finally:
        if engine_kind == "native":
            env.services.s3.clear_faults()
    _on_reset_flushed(d)
    assert d.tier._rel == {}
    # Reset must not leave deferred-release events or raise from manager asserts.


def _cold_key_loaded_into_b(env):
    key = env.make_keys(1)[0]
    a = env.make_driver(instance_id=f"reset-a-{time.time_ns()}")
    ctx_a = env.new_request(a, "reset-a-req", [key])
    env.store_wait(a, ctx_a, [key])
    pattern = env.fill_for(key, a.row)(key)
    b = env.make_driver(instance_id=f"reset-b-{time.time_ns()}")
    hits, _ctx = env.lookup(b, [key], expected=1)
    assert hits == 1
    b.run_until_idle()
    assert any(r == pattern for r in b.all_row_bytes())
    return a, b, key, pattern


def test_reset_cache_lookup_is_miss_until_flushed(env, engine_kind):
    _a, b, key, _pattern = _cold_key_loaded_into_b(env)
    _reset_cache(b)
    hits, _ctx = env.lookup(b, [key], expected=0, timeout=0.5)
    assert hits == 0


def test_reset_cache_lookup_restores_after_flush(env, engine_kind):
    _a, b, key, pattern = _cold_key_loaded_into_b(env)
    _reset_cache(b)
    _on_reset_flushed(b)
    hits, _ctx = env.lookup(b, [key], expected=1)
    assert hits == 1
    b.run_until_idle()
    assert any(r == pattern for r in b.all_row_bytes())


def test_reset_cache_shm_has_no_residue_after_close(env, engine_kind):
    before = set(os.listdir("/dev/shm")) if os.path.isdir("/dev/shm") else set()
    d = env.make_driver(instance_id="shm-close")
    key = env.make_keys(1)[0]
    ctx = env.new_request(d, "shm-req", [key])
    env.store_wait(d, ctx, [key])
    env.close_driver(d)
    deadline = time.time() + 3.0
    leftovers = set()
    while time.time() < deadline:
        after = set(os.listdir("/dev/shm")) if os.path.isdir("/dev/shm") else set()
        leftovers = after - before
        if not leftovers:
            break
        time.sleep(0.05)
    assert not leftovers, f"/dev/shm residue after close: {sorted(leftovers)}"
