"""RC-03 red assertion: tentative step lookup probe count is bounded."""
from __future__ import annotations

import time

import driver as drv
from conftest import ContractEnvironment


def test_tentative_step_probe_count(contract_opts, native_services, tmp_path,
                                    record_property):
    env = ContractEnvironment("native", contract_opts, tmp_path,
                              services=native_services)
    try:
        holder = {}

        def wrap(inner):
            counter = drv.CountingEngine(inner)
            holder["counter"] = counter
            return counter

        reader = env.make_driver(instance_id="rc03-reader", engine_wrap=wrap)
        keys = env.make_keys(2048)
        env.claim_tentative(reader, keys[:384], owner="other-instance")
        env.wait_probe_flag(reader, keys[0], 8)
        ctx = env.new_request(reader, "rc03-req", keys)
        counter = holder["counter"]
        counter.calls.clear()
        t0 = time.perf_counter()
        hits = reader.prefix(ctx, keys)
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        calls = [c for c in counter.calls if c[1] >= 1024]
        actual = len(calls)
        record_property("probe_calls", str(actual))
        record_property("probe_limit_min", "1")
        record_property("probe_limit_max", "2")
        record_property("wall_ms", f"{elapsed_ms:.3f}")
        record_property("hits", repr(hits))
        assert 1 <= actual <= 2, (
            f"RC-03 tentative step packed/typed probe calls={actual}, "
            f"expected 1..2, wall={elapsed_ms:.3f} ms, calls={calls[:5]!r}")
    finally:
        env.close_all()
