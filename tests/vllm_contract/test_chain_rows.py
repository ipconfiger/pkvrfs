"""Full-chain cases for 1 MiB and 20 MiB primary rows."""
from __future__ import annotations


def _full_chain(env, *, row_bytes: int, rows: int, tpc: int, timeout: float):
    keys = env.make_keys(2)
    a = env.make_driver(instance_id=f"chain-a-{row_bytes}", row=row_bytes,
                        rows=rows, tpc=tpc)
    ctx_a = env.new_request(a, "chain-a-req", keys)
    env.store_wait(a, ctx_a, keys, row=row_bytes)
    patterns = {k: env.fill_for(k, row_bytes)(k) for k in keys}
    b = env.make_driver(instance_id=f"chain-b-{row_bytes}", row=row_bytes,
                        rows=rows, tpc=tpc)
    hits, _ctx_b = env.lookup(b, keys, expected=len(keys), timeout=30.0)
    assert hits == len(keys)
    b.run_until_idle(timeout=timeout)
    b_rows = b.all_row_bytes()
    for k in keys:
        assert patterns[k] in b_rows, f"row bytes mismatch at row={row_bytes}"


def test_full_chain_1mib_row(env, engine_kind, contract_opts):
    _full_chain(env, row_bytes=1 << 20, rows=8, tpc=contract_opts.tpc,
                timeout=60.0)


def test_full_chain_20mib_row(env, engine_kind, contract_opts):
    _full_chain(env, row_bytes=20 << 20, rows=4, tpc=contract_opts.tpc,
                timeout=120.0)
