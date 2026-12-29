"""EN-19 semantic events cases (take_events drains and only reports real rows)."""
from __future__ import annotations

import time


def test_events_a_after_store_take_events_drains(env, engine_kind):
    keys = env.make_keys(2)
    a = env.make_driver(instance_id=f"events-a-{time.time_ns()}", overrides={
        "enable_kv_events": True,
    })
    ctx = env.new_request(a, "events-a-req", keys)
    env.store_wait(a, ctx, keys)
    d = a.tier
    first = list(d.take_events())
    second = list(d.take_events())
    assert second == [], "take_events must drain"
    for ev in first:
        assert ev is not None


def test_events_b_no_crash_when_events_disabled(env, engine_kind):
    keys = env.make_keys(1)
    a = env.make_driver(instance_id=f"events-b-{time.time_ns()}",
                        overrides={"enable_kv_events": False})
    ctx = env.new_request(a, "events-b-req", keys)
    env.store_wait(a, ctx, keys)
    assert list(a.tier.take_events()) == []
