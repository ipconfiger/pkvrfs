"""Control-plane chaos scenario registry (EN-29; dry-run/definition only)."""
from __future__ import annotations

import dataclasses


@dataclasses.dataclass(frozen=True)
class ControlScenario:
    id: str
    instances: int
    endpoints: int
    backend: str
    steps: tuple[str, ...]
    assertions: tuple[str, ...]
    notes: str = ""


CONTROL_SCENARIOS = [
    ControlScenario("CH-06", 16, 2, "rustfs",
                    ("kill9-primary x5", "sigterm-primary x5", "drop-primary-uid x5"),
                    ("RTO<=10s", "planned<=2s", "published-lost=0")),
    ControlScenario("CH-07a", 16, 2, "rustfs", ("fill-disk-over-ew",),
                    ("stop-write<=60s", "read-hit-unchanged", "auto-resume")),
    ControlScenario("CH-07b", 16, 2, "rustfs", ("unmount-usage-volume", "write-meter-error"),
                    ("<=10%-warn", ">10%-stop-write")),
    ControlScenario("CH-09", 16, 2, "rustfs", ("delete-object-during-read", "trigger-gc"),
                    ("no-wrong-kv", "absent-report-converges", "rewrite-hits")),
    ControlScenario("CH-10", 16, 2, "rustfs", ("change-weights-fingerprint", "advance-epoch"),
                    ("old-kv-hit=0", "no-block-during-switch")),
    ControlScenario("CH-11", 16, 2, "rustfs", ("stop-primary-and-standby-10m",),
                    ("known-read-success>=99%", "writes-stop", "post-recovery-peak<=2x")),
    ControlScenario("CH-14", 16, 2, "rustfs", ("start-second-kvcat", "sigstop-primary-hooks x3"),
                    ("coverage-divergence=0", "healthy-deleted=0", "old-primary-steps-down")),
    ControlScenario("CH-16", 16, 2, "rustfs", ("panic-control-lock", "panic-namespace-lock", "panic-gc"),
                    ("engine-miss-only", "kvcat-recovers<=10s")),
    ControlScenario("CH-17", 16, 2, "rustfs", ("wal-get-503", "list-timeout", "flip-segment-tail"),
                    ("durable-loss=0", "ns-truncated", "no-object-sweep")),
    ControlScenario("CH-19", 16, 2, "rustfs", ("wrong-mac-key", "wrong-temp-bucket", "wrong-creds"),
                    ("healthy-tombstone=0", "instance-isolated", "other-hit-unchanged")),
]
