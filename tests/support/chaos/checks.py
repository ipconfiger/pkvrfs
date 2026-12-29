"""Data-plane chaos checks and simulated request model (EN-18 / EN-29)."""
from __future__ import annotations

import dataclasses
import statistics
from typing import Any, Callable


@dataclasses.dataclass
class Ok:
    ok: bool = True
    ttft: float = 0.0
    hit: int = 0


@dataclasses.dataclass
class Failed:
    reason: str = ""
    ok: bool = dataclasses.field(default=False, init=False)


def row_matches(kvs_mem: Any, key: bytes, slot: int, row_bytes: int | None = None) -> bool:
    """Compare a primary slot row against the deterministic content derived from key."""
    actual = kvs_mem.row_bytes(slot) if hasattr(kvs_mem, "row_bytes") else bytes(kvs_mem[slot])
    actual = bytes(actual)
    expected = expected_row(key, row_bytes if row_bytes is not None else len(actual))
    return actual[:len(expected)] == expected


def expected_row(key: bytes, row_bytes: int) -> bytes:
    tag = b"KV" + key[:10]
    unit = tag + b"|chaos|"
    return (unit * (row_bytes // len(unit) + 1))[:row_bytes]


def sim_request(d: Any, ctx: Any, keys: list[bytes], n_tok: int, limit_s: float,
                t_rec: Callable[[int], float], tpc: int | None = None,
                sleep: Callable[[float], None] | None = None,
                clock: Callable[[], float] | None = None) -> Ok | Failed:
    """Drive the real manager prefix scan without GPU waits (design EN-18)."""
    import time
    tpc = int(tpc or getattr(d, "tpc", 1))
    sleep = sleep or time.sleep
    clock = clock or time.monotonic
    t0 = clock()
    while True:
        try:
            k = d.prefix(ctx, keys)
        except Exception as exc:  # noqa: BLE001
            return Failed(f"tier/manager exception: {type(exc).__name__}: {exc}")
        if k is not None:
            break
        if clock() - t0 > limit_s:
            return Failed("prefix lookup did not converge")
        try:
            d.step()
        except Exception as exc:  # noqa: BLE001
            return Failed(f"step exception: {type(exc).__name__}: {exc}")
        sleep(0.020)
    for i in range(int(k)):
        try:
            if not row_matches(d, keys[i], i):
                return Failed(f"wrong KV content in row {i}")
        except Exception as exc:  # noqa: BLE001
            return Failed(f"row check error: {type(exc).__name__}: {exc}")
    ttft = (clock() - t0) + t_rec(n_tok) - t_rec(int(k) * tpc)
    return Ok(ttft=ttft, hit=int(k))


def generic_checks(results: list[Ok | Failed], *, beta: float, t_rec_of_request: list[float],
                   scheduler_p99: float, control_scheduler_p99: float,
                   audit_missing: int = 0) -> list[str]:
    errors: list[str] = []
    failures = [r for r in results if not r.ok]
    if failures:
        errors.append(f"request failures {len(failures)}: {failures[0].reason}")
    for i, (r, trec) in enumerate(zip(results, t_rec_of_request)):
        if r.ok and r.ttft > (1.0 + beta) * trec:
            errors.append(f"request {i}: TTFT {r.ttft:.3f}s > {(1+beta)*trec:.3f}s")
    if control_scheduler_p99 > 0 and scheduler_p99 > control_scheduler_p99 * 1.05:
        errors.append(
            f"scheduler p99 rose {(scheduler_p99/control_scheduler_p99 - 1)*100:.1f}% > 5%"
        )
    if audit_missing:
        errors.append(f"audit missing={audit_missing}")
    return errors


def median(xs: list[float]) -> float:
    return statistics.median(xs) if xs else 0.0
