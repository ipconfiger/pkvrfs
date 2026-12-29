#!/usr/bin/env python3
"""ABBA paired performance regression judgment (EN-10).

Implements the block design from dev-docs/review_r5/design/verification.md:
fixed baseline A vs today's main B, ABBA/BAAB blocks to cancel drift, log-ratio
means per block, and a block bootstrap 95% interval.  Positive degradation
means B is worse than A.
"""
from __future__ import annotations

import argparse
import dataclasses
import math
import random
import statistics
import sys
from typing import Any, Callable, Protocol, Sequence


class Leg(Protocol):
    side: str  # "A" or "B"
    metrics: dict[str, float]


@dataclasses.dataclass
class Scenario:
    id: str
    metric: str
    better: str  # "higher" or "lower"
    limit: float
    rng: random.Random
    n0: int = 6
    step: int = 2
    nmax: int = 12
    reps: int = 10_000


def degradation(block: Sequence[Leg], metric: str, better: str) -> float:
    """Positive means B is worse than A; log ratios are additive."""
    a = [math.log(getattr(leg, "metrics")[metric]) for leg in block if leg.side == "A"]
    b = [math.log(getattr(leg, "metrics")[metric]) for leg in block if leg.side == "B"]
    if not a or not b:
        raise ValueError("block must contain both A and B legs")
    d = statistics.fmean(b) - statistics.fmean(a)
    return -d if better == "higher" else d


def ci95(xs: Sequence[float], rng: random.Random, reps: int = 10_000) -> tuple[float, float]:
    if not xs:
        raise ValueError("empty block list")
    ms = sorted(
        statistics.fmean(rng.choices(xs, k=len(xs)))
        for _ in range(max(1, reps))
    )
    lo_idx = min(len(ms) - 1, int(0.025 * reps))
    hi_idx = min(len(ms) - 1, int(0.975 * reps))
    return ms[lo_idx], ms[hi_idx]


def judge(
    scn: Scenario,
    a: Any,
    b: Any,
    run_leg: Callable[[Any, str, Scenario], Leg],
    *,
    n0: int | None = None,
    step: int | None = None,
    nmax: int | None = None,
) -> tuple[str, float, float]:
    n0 = scn.n0 if n0 is None else n0
    step = scn.step if step is None else step
    nmax = scn.nmax if nmax is None else nmax
    blocks: list[list[Leg]] = []
    while True:
        while len(blocks) < n0:
            order = "ABBA" if len(blocks) % 2 == 0 else "BAAB"
            blocks.append([run_leg(a if s == "A" else b, s, scn) for s in order])
        vals = [degradation(block, scn.metric, scn.better) for block in blocks]
        lo, hi = ci95(vals, scn.rng, scn.reps)
        if lo > scn.limit:
            return "red", lo, hi
        if hi < scn.limit:
            return "green", lo, hi
        if n0 >= nmax:
            return "inconclusive", lo, hi
        n0 = min(nmax, n0 + step)


def _self_test() -> int:
    """Quick synthetic sanity check (not the full EN10-2 Monte Carlo)."""
    rng = random.Random(1234)
    sigma = math.sqrt(math.log(1 + 0.015**2))

    def make_leg(side: str, value: float):
        return dataclasses.make_dataclass("L", [("side", str), ("metrics", dict)])(
            side, {"tp": value}
        )

    def run_leg(artifact: Any, side: str, scn: Scenario):
        base = artifact[side]
        return make_leg(side, base * math.exp(rng.gauss(0, sigma)))

    verdicts = {}
    for label, deg in (("aa", 0.0), ("five_pct", 0.05)):
        scn = Scenario(
            id=label,
            metric="tp",
            better="higher",
            limit=0.03,
            rng=random.Random(99),
            reps=300,
        )
        v, lo, hi = judge(scn, {"A": 1.0, "B": 1.0}, {"A": 1.0, "B": 1.0 - deg}, run_leg)
        verdicts[label] = (v, round(lo, 4), round(hi, 4))
    print(f"abba self-test: {verdicts}")
    if verdicts["five_pct"][0] != "red":
        print("abba self-test: 5% degradation was not red", file=sys.stderr)
        return 1
    if verdicts["aa"][0] == "red":
        print("abba self-test: A/A false positive", file=sys.stderr)
        return 1
    return 0


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="abba")
    p.add_argument("--self-test", action="store_true")
    args = p.parse_args(argv)
    if args.self_test:
        return _self_test()
    p.print_help()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
