"""drain_jobs entry: in-flight read/write/queued jobs and frozen slots."""
from __future__ import annotations

import time

import numpy as np

import driver as drv


class HoldPollProxy(drv.EngineProxy):
    def poll(self):
        return []


def _seed_key(env, key):
    seed = env.make_driver(instance_id=f"seed-{time.time_ns()}")
    ctx = env.new_request(seed, "seed-req", [key])
    env.store_wait(seed, ctx, [key])
    env.close_driver(seed)


def _in_flight_setup(env):
    read_key = env.make_keys(1)[0]
    _seed_key(env, read_key)

    a = env.make_driver(instance_id="drain-a",
                        engine_wrap=lambda inner: HoldPollProxy(inner))
    write_keys = env.make_keys(3)
    for i, k in enumerate(write_keys):
        ctx = env.new_request(a, f"drain-write-{i}", [k])
        a.store(ctx, [k], env.fill_for(k, a.row))

    b = env.make_driver(instance_id="drain-b",
                        engine_wrap=lambda inner: HoldPollProxy(inner))
    env.wait_local_present(b, [read_key])
    ctx = env.new_request(b, "drain-read", [read_key])
    b.prefix(ctx, [read_key])
    b.step()
    return a, b, write_keys, read_key


def _fill_all_rows(d, value: int):
    d.rows.view(np.uint8)[:] = value


def _snapshot_rows(d):
    return [d.row_bytes(i) for i in range(d.rows.shape[0])]


def test_drain_jobs_in_flight_read_write_queued(env, engine_kind):
    a, b, _write_keys, _read_key = _in_flight_setup(env)
    assert a.tier._jobs, "write/queued jobs must be pending before drain"
    assert b.tier._jobs, "load job must be pending before drain"
    a.tier.drain_jobs()
    b.tier.drain_jobs()
    assert a.tier._rel == {}
    assert b.tier._rel == {}
    # Results remain retrievable after drain without raising.
    a.tier.get_finished_jobs()
    b.tier.get_finished_jobs()


def test_drain_jobs_slots_unchanged_for_one_second(env, engine_kind):
    a, b, _write_keys, _read_key = _in_flight_setup(env)
    a.tier.drain_jobs()
    b.tier.drain_jobs()
    _fill_all_rows(a, 0x5A)
    _fill_all_rows(b, 0xA5)
    snap_a = _snapshot_rows(a)
    snap_b = _snapshot_rows(b)
    time.sleep(1.0)
    assert _snapshot_rows(a) == snap_a
    assert _snapshot_rows(b) == snap_b
