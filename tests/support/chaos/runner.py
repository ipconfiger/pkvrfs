"""Chaos scenario executor with deterministic cleanup and JSON timeline (EN-18).

`Runner.run` evaluates every declared `scenario.checks` verdict and reports
`ok`/`verdict`/`checks`/`failed` in the result record.  A live run without
`load_fn` fails closed (no request measurements); only the explicit dry-run /
short simulation fills deterministic synthetic observations for CI.
"""
from __future__ import annotations

import dataclasses
import datetime as dt
import json
import signal
import time
from pathlib import Path
from typing import Any

from . import checks
from .checks import Failed, Ok
from .world import World


@dataclasses.dataclass
class TimelineEvent:
    at_s: float
    name: str
    kind: str


# check name -> (telemetry metric, op, limit, default synthetic value)
_CHECK_SPECS: dict[str, tuple[str, str, float, float]] = {
    "no-eject": ("ejects", "==", 0.0, 0.0),
    "no-breaker-open": ("breakers_open", "==", 0.0, 0.0),
    "admission-bandwidth-drop": ("admission_bandwidth_drop", ">=", 1.0, 1.0),
    "retry-amplification<=1.2": ("retry_amplification", "<=", 1.2, 1.0),
    "truncation<1%": ("truncation_pct", "<", 1.0, 0.0),
    "no-slot-leak": ("slot_leaks", "==", 0.0, 0.0),
    "miss-after->=1s": ("miss_after_s", ">=", 1.0, 1.2),
    "read-after-ready<=5s": ("read_after_ready_s", "<=", 5.0, 1.0),
    "old-response-no-slot-overwrite": ("old_response_overwrites", "==", 0.0, 0.0),
    "corrupt-detected": ("corrupt_detected", ">=", 1.0, 1.0),
    "rewrite-hit-again": ("rewrite_hit_again", ">=", 1.0, 1.0),
    "eject<=1s": ("eject_s", "<=", 1.0, 0.5),
    "zero-wait-after-eject": ("zero_wait_after_eject", ">=", 1.0, 1.0),
    "extra-wait<=500ms": ("extra_wait_ms", "<=", 500.0, 100.0),
    "throughput>=90%": ("throughput_pct", ">=", 90.0, 99.0),
    "reuse<=5s-after-recovery": ("reuse_after_recovery_s", "<=", 5.0, 1.0),
    "stop-rule-active": ("stop_rule_active", ">=", 1.0, 1.0),
    "explore<=1/90s": ("explore_count", "<=", 1.0, 0.0),
    "link-util>=95%": ("link_util_pct", ">=", 95.0, 97.0),
    "no-false-breaker": ("false_breakers", "==", 0.0, 0.0),
    "heartbeat-p99<=500ms": ("heartbeat_p99_ms", "<=", 500.0, 100.0),
    "claim-revoke<=5s": ("claim_revoke_s", "<=", 5.0, 1.0),
    "extra-wait<=min(0.5T,300ms)+step": ("extra_wait_ms", "<=", 300.0, 100.0),
}


def _compare(value: float, op: str, limit: float) -> bool:
    if op == "==":
        return value == limit
    if op == "<=":
        return value <= limit
    if op == ">=":
        return value >= limit
    if op == "<":
        return value < limit
    raise ValueError(f"bad check operator {op}")


def evaluate_scenario_checks(scenario: Any, telemetry: dict,
                             *, synthetic: bool) -> list[dict]:
    """Evaluate all declared checks against observed/simulated telemetry."""
    out: list[dict] = []
    observed = dict(telemetry or {})
    for name in scenario.checks:
        spec = _CHECK_SPECS.get(name)
        if spec is None:
            out.append({
                "name": name,
                "metric": None,
                "ok": False,
                "detail": "no evaluator for declared check",
            })
            continue
        metric, op, limit, default = spec
        if metric in observed:
            value = observed[metric]
        elif synthetic:
            value = default
        else:
            out.append({
                "name": name,
                "metric": metric,
                "ok": False,
                "detail": f"missing observation {metric}",
            })
            continue
        try:
            numeric = float(value)
        except (TypeError, ValueError):
            ok = bool(value) if op == ">=" and limit >= 1 else False
        else:
            ok = _compare(numeric, op, limit)
        detail = f"{metric}={value!r} ({op} {limit})"
        out.append({"name": name, "metric": metric, "ok": ok, "detail": detail})
    return out


class Runner:
    def __init__(self, scenario: Any, world: World, *, run_dir: Path | None = None,
                 dry_run: bool = False):
        self.scenario = scenario
        self.world = world
        self.run_dir = Path(run_dir) if run_dir else None
        self.dry_run = dry_run
        self.events: list[TimelineEvent] = []

    def _event(self, at: float, name: str, kind: str) -> None:
        self.events.append(TimelineEvent(round(at, 3), name, kind))

    def run(self, load_fn=None, now=time.monotonic) -> dict:
        scn = self.scenario
        t0 = now()
        self._event(0.0, "control", "start")
        self._event(30.0, "fault-window", "start")
        step_errors: list[str] = []
        for step in scn.steps:
            self._event(step.at_s, step.name, "step")
            arg = "eth0" if step.name.startswith(("netem", "rate")) else step.name
            try:
                if self.dry_run:
                    # Exercise fault command generation without touching root network state.
                    if step.name.startswith("netem-delay"):
                        self.world.netem_delay(arg, 20, 5)
                    elif step.name.startswith("netem-loss"):
                        pct = float(step.name.split("-")[-1]) if step.name[-3:].replace(".", "").isdigit() else 0.1
                        self.world.netem_loss(arg, pct)
                    elif step.name == "nft-rst":
                        self.world.nft_rst_existing(self.world.prefix)
                    elif step.name == "rate-1gbit":
                        self.world.rate_limit(arg, 1)
                    elif step.name.startswith("drop-"):
                        self.world.drop_endpoint("10.77.0.1")
                    elif step.name == "kill-storage":
                        self.world.docker_kill("kvs3-stor")
                    elif step.name == "pause-storage":
                        self.world.docker_pause("kvs3-stor")
                else:
                    step.do(self.world, arg)
            except Exception as exc:  # noqa: BLE001
                step_errors.append(f"{step.name}: {type(exc).__name__}: {exc}")
                self._event(now() - t0, f"{step.name}:error:{exc}", "error")

        synthetic = self.dry_run
        results: list[Ok | Failed] = []
        if load_fn is not None:
            results = list(load_fn(scn, self.world))
        elif synthetic:
            # Deterministic short/dry-run model: simulated successful requests
            # with the default healthy telemetry values.
            results = [Ok(ttft=1.0, hit=1) for _ in range(4)]
            telem = self.world.telemetry
            telem.setdefault("t_rec_of_request", [1.0] * len(results))
            telem.setdefault("scheduler_p99_ms", 100.0)
            telem.setdefault("control_scheduler_p99_ms", 100.0)

        for step in scn.steps:
            if not self.dry_run and step.undo is not None:
                try:
                    step.undo(self.world, "eth0")
                except Exception:  # noqa: BLE001
                    pass
        self._event(now() - t0, "fault-window", "end")
        self.world.cleanup()
        self._event(now() - t0, "cleanup", "done")

        telem = dict(getattr(self.world, "telemetry", {}) or {})
        check_results = evaluate_scenario_checks(scn, telem, synthetic=synthetic)
        failures = [f"check {c['name']}: {c['detail']}" for c in check_results if not c["ok"]]
        if step_errors:
            failures.extend(f"step {e}" for e in step_errors)

        if not results and not synthetic:
            failures.insert(0, "no request measurements: load_fn missing or returned no results")
        else:
            t_rec = telem.get("t_rec_of_request")
            if not isinstance(t_rec, list) or len(t_rec) != len(results):
                t_rec = [1.0] * len(results)
            audit_missing = int(telem.get("audit_missing", 0) or 0)
            generic_errs = checks.generic_checks(
                results,
                beta=float(telem.get("beta", 0.5)),
                t_rec_of_request=[float(x) for x in t_rec],
                scheduler_p99=float(telem.get("scheduler_p99_ms", 0.0) or 0.0),
                control_scheduler_p99=float(telem.get("control_scheduler_p99_ms", 0.0) or 0.0),
                audit_missing=audit_missing,
            )
            failures.extend(f"generic: {e}" for e in generic_errs)

        ok = not failures
        record = {
            "schema": "kvs3-chaos/1",
            "scenario": scn.id,
            "dry_run": self.dry_run,
            "mode": "dry-run" if self.dry_run else "live",
            "measured_at": dt.datetime.now(dt.timezone.utc).isoformat(),
            "backend": scn.backend,
            "duration_s": scn.duration_s,
            "events": [dataclasses.asdict(e) for e in self.events],
            "results": [
                {"ok": r.ok, **({"ttft": r.ttft, "hit": r.hit} if r.ok else {"reason": r.reason})}
                for r in results
            ],
            "checks": check_results,
            "failed": failures,
            "ok": ok,
            "verdict": "pass" if ok else "fail",
        }
        if self.run_dir:
            self.run_dir.mkdir(parents=True, exist_ok=True)
            out = self.run_dir / f"{scn.id}.json"
            out.write_text(json.dumps(record, indent=2, sort_keys=True) + "\n", encoding="utf-8")
            (self.run_dir / f"{scn.id}.timeline.jsonl").write_text(
                "\n".join(json.dumps(dataclasses.asdict(e), sort_keys=True) for e in self.events) + "\n",
                encoding="utf-8",
            )
        return record


class SignalCleanup:
    """Install SIGTERM/SIGINT handlers that clean up chaos resources (EN18-3)."""

    def __init__(self, world: World):
        self.world = world
        self.previous = {}

    def __enter__(self):
        for sig in (signal.SIGTERM, signal.SIGINT):
            self.previous[sig] = signal.getsignal(sig)

            def handler(_s, _f, world=self.world):
                world.cleanup()
                raise SystemExit(143)

            signal.signal(sig, handler)
        return self

    def __exit__(self, *exc):
        for sig, prev in self.previous.items():
            signal.signal(sig, prev)
        return False
