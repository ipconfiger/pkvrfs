"""submit_load entry: promotions, partial success, verification, deadline, pins."""
from __future__ import annotations


def _pattern_in_rows(d, pattern):
    return any(row == pattern for row in d.all_row_bytes())


def _store_keys(env, n=3, instance="load-a"):
    keys = env.make_keys(n)
    a = env.make_driver(instance_id=instance)
    ctx = env.new_request(a, f"{instance}-req", keys)
    env.store_wait(a, ctx, keys)
    patterns = {k: env.fill_for(k, a.row)(k) for k in keys}
    return a, keys, patterns


def _set_get_fault(env, ns_id, key, kind):
    if env.engine_kind == "fake":
        # Keep the key visible to the secondary lookup so the manager starts
        # the promotion; the fake engine applies the fault when the job runs.
        env.backend.get_fault[key] = kind
        return
    obj_key = env.object_key(ns_id, key)
    if kind == "corrupt":
        rules = [{"id": "contract-corrupt", "op": "GET", "key": obj_key,
                  "corrupt_at": 0}]
    elif kind == "timeout":
        rules = [{"id": "contract-delay", "op": "GET", "key": obj_key,
                  "delay_ms": 500}]
    else:
        rules = [{"id": "contract-404", "op": "GET", "key": obj_key,
                  "status": 404, "code": "NoSuchKey"}]
    env.services.s3.set_faults(rules)


def _clear_get_faults(env):
    if env.engine_kind == "fake":
        env.backend.get_fault.clear()
    else:
        env.services.s3.clear_faults()


def test_submit_load_all_keys_bytes_equal(env, engine_kind):
    _a, keys, patterns = _store_keys(env, 2)
    b = env.make_driver(instance_id="load-b")
    hits, _ctx = env.lookup(b, keys, expected=len(keys))
    assert hits == len(keys)
    b.run_until_idle()
    for k in keys:
        assert _pattern_in_rows(b, patterns[k]), f"row bytes mismatch for {k!r}"


def test_submit_load_partial_success_only_ok_keys(env, engine_kind):
    a, keys, patterns = _store_keys(env, 3)
    b = env.make_driver(instance_id="partial-b")
    env.wait_local_present(b, keys)
    try:
        _set_get_fault(env, a.tier.ns_id, keys[1], "corrupt")
        ctx = env.new_request(b, "partial-req", keys)
        b.prefix(ctx, keys)
        b.run_until_idle()
        assert _pattern_in_rows(b, patterns[keys[0]])
        assert _pattern_in_rows(b, patterns[keys[2]])
        assert not _pattern_in_rows(b, patterns[keys[1]])
    finally:
        _clear_get_faults(env)


def test_submit_load_verification_failure(env, engine_kind):
    a, keys, patterns = _store_keys(env, 1)
    key = keys[0]
    b = env.make_driver(instance_id="corrupt-b")
    env.wait_local_present(b, keys)
    try:
        _set_get_fault(env, a.tier.ns_id, key, "corrupt")
        ctx = env.new_request(b, "corrupt-req", keys)
        b.prefix(ctx, keys)
        b.run_until_idle()
        assert not _pattern_in_rows(b, patterns[key])
    finally:
        _clear_get_faults(env)
    # The failed key is no longer reported as a hit by lookup.
    hits2, _ctx2 = env.lookup(b, keys, expected=0, timeout=3.0)
    assert hits2 == 0


def test_submit_load_deadline(env, engine_kind):
    a, keys, patterns = _store_keys(env, 1)
    key = keys[0]
    b = env.make_driver(
        instance_id="deadline-b",
        overrides={"read_policy": {"deadline_floor_ms": 100, "deadline_cap_ms": 200}},
    )
    env.wait_local_present(b, keys)
    try:
        _set_get_fault(env, a.tier.ns_id, key, "timeout")
        ctx = env.new_request(b, "deadline-req", keys)
        b.prefix(ctx, keys)
        b.run_until_idle(timeout=10.0)
        assert not _pattern_in_rows(b, patterns[key])
        deadline_metric = b.tier._metrics.counters.get(("load_deadline_total", ()), 0.0)
        assert deadline_metric >= 1.0, f"load_deadline_total={deadline_metric}"
    finally:
        _clear_get_faults(env)


def test_submit_load_reference_count_zero(env, engine_kind):
    keys = env.make_keys(2)
    a = env.make_driver(instance_id="ref-a")
    ctx_a = env.new_request(a, "ref-a-req", keys)
    env.store_wait(a, ctx_a, keys)
    patterns = {k: env.fill_for(k, a.row)(k) for k in keys}
    b = env.make_driver(instance_id="ref-b")
    hits, _ctx = env.lookup(b, keys, expected=len(keys))
    assert hits == len(keys)
    b.run_until_idle()
    for k in keys:
        assert _pattern_in_rows(b, patterns[k])
    assert b.mgr.has_pending_work() is False
    assert b.tier._jobs == {}
    # A subsequent store can still allocate primary slots after the load pins released.
    more = env.make_keys(2)
    ctx_more = env.new_request(b, "ref-b-more", more)
    env.store_wait(b, ctx_more, more)
    assert any(r.success for r in b.observed_results)
