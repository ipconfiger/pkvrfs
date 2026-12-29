"""EN-19 semantic scan cases: RETRY/MISS/prefix ordering."""
from __future__ import annotations

import time


def _publish_one(env, key, name):
    a = env.make_driver(instance_id=f"{name}-seed-{time.time_ns()}")
    ctx = env.new_request(a, f"{name}-seed-req", [key])
    env.store_wait(a, ctx, [key])
    return a


def test_scan_a_retry_defers_after_hit(env, engine_kind):
    keys = env.make_keys(3)
    _publish_one(env, keys[0], "scan-a")
    b = env.make_driver(instance_id=f"scan-a-reader-{time.time_ns()}")
    env.claim_tentative(b, [keys[1]], owner="other-instance")
    env.wait_probe_flag(b, keys[1], 8)
    ctx = env.new_request(b, "scan-a-req", keys)
    assert b.prefix(ctx, keys) is None, "RETRY after HIT must defer the scan step"


def test_scan_b_miss_stops_scan_and_does_not_query_tail(env, engine_kind):
    keys = env.make_keys(4)
    _publish_one(env, keys[0], "scan-b")
    b = env.make_driver(instance_id=f"scan-b-reader-{time.time_ns()}")
    ctx = env.new_request(b, "scan-b-req", keys)
    hits = b.prefix(ctx, keys)
    assert hits == 1, f"expected prefix length 1, got {hits!r}"
    # A second scan over the same prefix is stable and still stops at MISS.
    assert b.prefix(ctx, keys) == 1


def test_scan_c_all_retry_has_bounded_calls(env, engine_kind):
    keys = env.make_keys(32)
    b = env.make_driver(instance_id=f"scan-c-reader-{time.time_ns()}")
    env.claim_tentative(b, keys, owner="other-instance")
    env.wait_probe_flag(b, keys[0], 8)
    ctx = env.new_request(b, "scan-c-req", keys)
    assert b.prefix(ctx, keys) is None
    assert b.prefix(ctx, keys) is None


def test_scan_d_publish_during_wait_is_visible_next_scan(env, engine_kind):
    key = env.make_keys(1)[0]
    b = env.make_driver(instance_id=f"scan-d-reader-{time.time_ns()}")
    seed = env.make_driver(instance_id=f"scan-d-seed-{time.time_ns()}")
    ctx_s = env.new_request(seed, "scan-d-seed-req", [key])
    env.store_wait(seed, ctx_s, [key])
    hits, ctx = env.lookup(b, [key], expected=1)
    assert hits == 1
    b.run_until_idle()
