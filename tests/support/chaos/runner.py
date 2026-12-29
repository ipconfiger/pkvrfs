"""Chaos scenario executor with deterministic cleanup and JSON timeline (EN-18)."""
from __future__ import annotations

import dataclasses
import datetime as dt
import json
import signal
import time
from pathlib import Path
from typing import Any

from .checks import Failed, Ok
from .world import World


@dataclasses.dataclass
class TimelineEvent:
    at_s: float
    name: str
    kind: str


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
                self._event(now() - t0, f"{step.name}:error:{exc}", "error")
        results: list[Ok | Failed] = []
        if load_fn is not None:
            results = list(load_fn(scn, self.world))
        for step in scn.steps:
            if not self.dry_run and step.undo is not None:
                try:
                    step.undo(self.world, "eth0")
                except Exception:  # noqa: BLE001
                    pass
        self._event(now() - t0, "fault-window", "end")
        self.world.cleanup()
        self._event(now() - t0, "cleanup", "done")
        record = {
            "schema": "kvs3-chaos/1",
            "scenario": scn.id,
            "dry_run": self.dry_run,
            "measured_at": dt.datetime.now(dt.timezone.utc).isoformat(),
            "backend": scn.backend,
            "duration_s": scn.duration_s,
            "events": [dataclasses.asdict(e) for e in self.events],
            "results": [
                {"ok": r.ok, **({"ttft": r.ttft, "hit": r.hit} if r.ok else {"reason": r.reason})}
                for r in results
            ],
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
