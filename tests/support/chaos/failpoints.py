"""Failpoint file parser for EN-29 fault-hook builds (Python mirror).

Format: one per line `site=action[;times=N]`; action is panic, stop,
sleep:<ms>, or off.  Hook implementations live in unowned Rust crates.
"""
from __future__ import annotations

import dataclasses
import re


@dataclasses.dataclass
class Failpoint:
    site: str
    action: str
    times: int | None = None
    fired: int = 0

    def take(self) -> str | None:
        if self.times is not None and self.fired >= self.times:
            return None
        self.fired += 1
        return None if self.action == "off" else self.action


def parse_line(line: str) -> Failpoint | None:
    line = line.strip()
    if not line or line.startswith("#"):
        return None
    m = re.fullmatch(r"([A-Za-z0-9_.:-]+)=([A-Za-z0-9_:-]+)(?:;times=(\d+))?", line)
    if not m:
        raise ValueError(f"bad failpoint line: {line!r}")
    site, action, times = m.group(1), m.group(2), m.group(3)
    if action not in ("panic", "stop", "off") and not re.fullmatch(r"sleep:\d+", action):
        raise ValueError(f"bad failpoint action: {action!r}")
    return Failpoint(site, action, int(times) if times else None)


def parse_text(text: str) -> dict[str, Failpoint]:
    out = {}
    for i, line in enumerate(text.splitlines(), 1):
        try:
            fp = parse_line(line)
        except ValueError as exc:
            raise ValueError(f"line {i}: {exc}") from exc
        if fp is not None:
            out[fp.site] = fp
    return out
