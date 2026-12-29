"""Accelerated soak statistics and trigger accounting (EN-29 / EN-32)."""
from __future__ import annotations

import dataclasses
import statistics
from typing import Iterable


@dataclasses.dataclass
class TriggerCounter:
    counts: dict[str, int] = dataclasses.field(default_factory=dict)

    def hit(self, mechanism: str, n: int = 1) -> None:
        self.counts[mechanism] = self.counts.get(mechanism, 0) + n

    def missing(self, required: dict[str, int]) -> list[str]:
        return [f"{m}: {self.counts.get(m, 0)} < {need}"
                for m, need in required.items() if self.counts.get(m, 0) < need]


def theil_sen_slope(xs: list[float], ys: list[float]) -> float:
    slopes = []
    n = len(xs)
    for i in range(n):
        for j in range(i + 1, n):
            dx = xs[j] - xs[i]
            if dx:
                slopes.append((ys[j] - ys[i]) / dx)
    return statistics.median(slopes) if slopes else 0.0


def leak_check_hourly(times_h: list[float], rss_bytes: list[float], *,
                       threshold_per_hour: float = 0.01) -> dict:
    """Return slope relative to initial value (fraction/hour) and verdict."""
    if len(times_h) < 3 or not rss_bytes or rss_bytes[0] <= 0:
        return {"verdict": "inconclusive", "slope_per_hour": 0.0}
    slope = theil_sen_slope(times_h, rss_bytes) / rss_bytes[0]
    return {
        "verdict": "red" if slope > threshold_per_hour else "green",
        "slope_per_hour": slope,
        "threshold_per_hour": threshold_per_hour,
    }


def audit_delta(present_keys: Iterable[str], bucket_keys: Iterable[str]) -> dict:
    present = set(present_keys)
    bucket = set(bucket_keys)
    return {
        "missing": sorted(present - bucket),
        "orphans": sorted(bucket - present),
    }


ACCELERATED_SOAK = {
    "temp_ttl_s": 60,
    "temp_grace_s": 60,
    "checkpoint_round_s": 120,
    "failover_every_s": 150,
    "wal_retention_s": 1800,
    "required_triggers": {
        "temp_ttl": 20, "watermark": 20, "checkpoint": 20,
        "failover": 20, "snapshot_rebuild": 20,
    },
}
