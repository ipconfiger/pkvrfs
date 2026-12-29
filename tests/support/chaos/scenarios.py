"""Scenario definitions for EN-18 data-plane chaos (11 scenarios)."""
from __future__ import annotations

import dataclasses
from typing import Callable


@dataclasses.dataclass(frozen=True)
class Step:
    at_s: float
    name: str
    do: Callable
    undo: Callable
    for_s: float


@dataclasses.dataclass(frozen=True)
class Scenario:
    id: str
    instances: int
    endpoints: int
    backend: str
    duration_s: float
    steps: tuple[Step, ...]
    checks: tuple[str, ...]
    notes: str = ""


def _op(name: str) -> Callable:
    def fn(world, *args, **kwargs):
        return getattr(world, name)(*args, **kwargs)
    return fn


SCENARIOS: list[Scenario] = [
    Scenario("CH-01", 16, 2, "rustfs", 120,
             (Step(30, "netem-delay", _op("netem_delay"), _op("netem_delay"), 60),),
             ("no-eject", "no-breaker-open", "admission-bandwidth-drop")),
    Scenario("CH-02", 16, 2, "rustfs", 150,
             (Step(30, "netem-loss-0.1", _op("netem_loss"), _op("netem_loss"), 60),
              Step(90, "netem-loss-1", _op("netem_loss"), _op("netem_loss"), 60)),
             ("no-eject", "no-breaker-open", "retry-amplification<=1.2")),
    Scenario("CH-03", 16, 2, "rustfs", 120,
             (Step(30, "nft-rst", _op("nft_rst_existing"), _op("cleanup"), 60),),
             ("truncation<1%", "no-slot-leak")),
    Scenario("CH-04", 16, 2, "rustfs", 120,
             (Step(30, "kill-storage", _op("docker_kill"), _op("docker_start"), 30),
              Step(60, "restart-storage", _op("docker_start"), None, 30)),
             ("miss-after->=1s", "read-after-ready<=5s")),
    Scenario("CH-05", 16, 2, "rustfs", 120,
             (Step(30, "pause-storage", _op("docker_pause"), _op("docker_pause"), 30),),
             ("miss-after->=1s", "old-response-no-slot-overwrite")),
    Scenario("CH-08", 4, 1, "mocks3", 120,
             (Step(30, "corrupt-1pct", lambda w: None, lambda w: None, 60),),
             ("corrupt-detected", "rewrite-hit-again")),
    Scenario("CH-12a", 16, 1, "rustfs", 120,
             (Step(30, "drop-single-endpoint", _op("drop_endpoint"), _op("cleanup"), 60),),
             ("eject<=1s", "zero-wait-after-eject", "extra-wait<=500ms")),
    Scenario("CH-12b", 16, 2, "rustfs", 120,
             (Step(30, "drop-one-endpoint", _op("drop_endpoint"), _op("cleanup"), 60),),
             ("throughput>=90%", "reuse<=5s-after-recovery")),
    Scenario("CH-12c", 16, 2, "rustfs", 240,
             (Step(30, "rate-1gbit", lambda w, d: w.rate_limit(d, 1), None, 180),),
             ("no-eject", "stop-rule-active", "explore<=1/90s")),
    Scenario("CH-13", 16, 2, "rustfs", 180,
             (Step(0, "throughput-load", lambda w: None, None, 120),),
             ("link-util>=95%", "no-false-breaker", "heartbeat-p99<=500ms")),
    Scenario("CH-15", 16, 2, "rustfs", 120,
             (Step(30, "kill-writer", lambda w: None, None, 30),),
             ("claim-revoke<=5s", "extra-wait<=min(0.5T,300ms)+step")),
]
