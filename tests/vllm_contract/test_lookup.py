"""lookup entry: prefix scan through the real TieringOffloadingManager."""
from __future__ import annotations


def test_lookup_full_hit(env, engine_kind):
    keys = env.make_keys(3)
    a = env.make_driver(instance_id="lookup-a")
    ctx_a = env.new_request(a, "a-req", keys)
    env.store_wait(a, ctx_a, keys)
    b = env.make_driver(instance_id="lookup-b")
    hits, _ctx_b = env.lookup(b, keys, expected=len(keys))
    assert hits == len(keys)


def test_lookup_missing_middle_counts_prefix(env, engine_kind):
    keys = env.make_keys(3)
    a = env.make_driver(instance_id="prefix-a")
    ctx_a = env.new_request(a, "a-req", [keys[0]])
    env.store_wait(a, ctx_a, [keys[0]])
    b = env.make_driver(instance_id="prefix-b")
    hits, _ctx_b = env.lookup(b, keys, expected=1)
    assert hits == 1


def test_lookup_tentative_defers_step(env, engine_kind):
    key = env.make_keys(1)[0]
    a = env.make_driver(instance_id="tentative-a")
    env.claim_tentative(a, [key], owner="other-instance")
    env.wait_probe_flag(a, key, 8)
    ctx = env.new_request(a, "tentative-req", [key])
    hits = a.prefix(ctx, [key])
    assert hits is None, f"tentative lookup must defer the step, got {hits!r}"


def test_lookup_engine_not_ready_is_miss(env, engine_kind):
    key = env.make_keys(1)[0]
    if engine_kind == "fake":
        env.backend.ready = False
        d = env.make_driver(instance_id="not-ready", wait_ready=False)
    else:
        d = env.make_driver(instance_id="not-ready", wait_ready=False,
                            bad_services=True)
    ctx = env.new_request(d, "not-ready-req", [key])
    hits = d.prefix(ctx, [key])
    assert hits == 0, f"not-ready lookup must be MISS, got {hits!r}"


def test_lookup_repeat_scan_stable(env, engine_kind):
    keys = env.make_keys(2)
    a = env.make_driver(instance_id="stable-a")
    ctx_a = env.new_request(a, "a-req", keys)
    env.store_wait(a, ctx_a, keys)
    b = env.make_driver(instance_id="stable-b")
    hits, ctx_b = env.lookup(b, keys, expected=len(keys))
    assert hits == len(keys)
    again = b.prefix(ctx_b, keys)
    assert again == hits
