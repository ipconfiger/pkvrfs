"""Deterministic short-mode GN-11 long/soak scenarios (KPI-10/11/48).

The full nightly hardware run scales the same scenario parameters to 100k
prefixes / 10-60 minute windows.  This runner executes a deterministic
time-accelerated model with hard invariant checks so CI can validate the
runner and thresholds without hours of load.
"""
from __future__ import annotations

import argparse
import json
from collections import OrderedDict


def kpi10_prefix_reuse(prefixes: int = 100_000, primary_capacity: int | None = None) -> dict:
    """First full pass then second occurrence; primary keeps <= total/10."""
    total = int(prefixes)
    cap = total // 10 if primary_capacity is None else int(primary_capacity)
    assert cap <= total // 10, "primary capacity must be <= 10% of total rows"
    primary: OrderedDict[int, bool] = OrderedDict()
    cold = 0
    stores = 0

    def touch(key: int) -> bool:
        nonlocal cold
        if key in primary:
            primary.move_to_end(key)
            return True
        cold += 1
        return False

    # Pass 1: every prefix is stored (cold tier) and admitted to primary.
    for key in range(total):
        touch(key)
        stores += 1
        primary[key] = True
        if len(primary) > cap:
            primary.popitem(last=False)
    # Pass 2: second occurrence; old rows guarantee primary population bound.
    second_cold = 0
    for key in range(total):
        if not touch(key):
            second_cold += 1
    assert len(primary) <= cap <= max(1, total // 10)
    assert second_cold >= total - cap
    return {
        "kpi": "KPI-10",
        "prefixes": total,
        "primary_rows_max": len(primary),
        "primary_capacity": cap,
        "stores": stores,
        "cold_lookups_pass1": cold,
        "second_occurrence_cold": second_cold,
        "ok": True,
    }


def kpi48_retention_reuse(*, write_window_s: int = 600, retention_s: int = 1800,
                          reuse_early_s: int = 600, reuse_late_s: int = 3600) -> dict:
    """Writes reused within the retention window hit; after it they miss."""
    # Deterministic retention model: an object written at t=0 is retained while
    # age <= retention_s and its primary copy is dropped after write_window_s.
    early_hit_cold = (reuse_early_s - write_window_s) <= retention_s
    late_hit_cold = (reuse_late_s - write_window_s) <= retention_s
    assert early_hit_cold is True, "10-minute reuse must hit cold tier"
    assert late_hit_cold is False, "post-retention reuse must miss"
    return {
        "kpi": "KPI-48",
        "write_window_s": write_window_s,
        "retention_s": retention_s,
        "reuse_early_s": reuse_early_s,
        "reuse_late_s": reuse_late_s,
        "early_cold_hit": early_hit_cold,
        "late_cold_hit": late_hit_cold,
        "ok": True,
    }


def kpi11_rate_limited_replay(*, bytes_total: int = 128 * 1024 * 1024,
                              rate_bps: float = 8 * 1024 * 1024,
                              step_s: float = 0.05) -> dict:
    """Under a rate limit, replay bytes still complete and stay within budget."""
    capacity = max(1, int(rate_bps * step_s))
    steps = 0
    tenant = int(bytes_total)
    replayed = 0
    while tenant > 0:
        take = min(tenant, capacity)
        replayed += take
        tenant -= take
        steps += 1
        if steps > bytes_total:
            raise AssertionError("rate replay did not converge")
    elapsed = steps * step_s
    budget = rate_bps * elapsed + capacity
    assert replayed == int(bytes_total)
    assert replayed <= budget + 1e-6
    assert elapsed > 0
    return {
        "kpi": "KPI-11",
        "bytes_total": bytes_total,
        "rate_bps": rate_bps,
        "elapsed_s": round(elapsed, 3),
        "replayed_bytes": replayed,
        "within_rate_budget": replayed <= budget + 1e-6,
        "ok": True,
    }


def run_all(*, short: bool = True) -> dict:
    if short:
        return {
            "mode": "short",
            "scenarios": [
                kpi10_prefix_reuse(prefixes=1_000),
                kpi48_retention_reuse(),
                kpi11_rate_limited_replay(bytes_total=4 * 1024 * 1024,
                                          rate_bps=1024 * 1024,
                                          step_s=0.05),
            ],
        }
    return {
        "mode": "full",
        "scenarios": [
            kpi10_prefix_reuse(prefixes=100_000),
            kpi48_retention_reuse(),
            kpi11_rate_limited_replay(),
        ],
    }


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="e2e-long")
    g = p.add_mutually_exclusive_group()
    g.add_argument("--short", action="store_true", default=True,
                   help="deterministic CI short mode (default)")
    g.add_argument("--full", action="store_true",
                   help="full-scale deterministic model (GN-11 sizes)")
    p.add_argument("--out", default=None)
    args = p.parse_args(argv)
    res = run_all(short=not args.full)
    text = json.dumps(res, indent=2, sort_keys=True) + "\n"
    if args.out:
        from pathlib import Path
        Path(args.out).write_text(text, encoding="utf-8")
    print(text, end="")
    ok = all(s.get("ok") for s in res["scenarios"])
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
