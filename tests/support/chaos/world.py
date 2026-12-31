"""Network-namespace / tc / nft / docker fault world for chaos runs (EN-18/29).

Commands are generated as data first (dry_run=True) so the cleanup sequence and
command set can be unit-tested without root.  Real execution requires root and
CAP_NET_ADMIN on a dedicated runner; resource names carry kvs3ch-<run> so
cleanup only touches this run's objects.
"""
from __future__ import annotations

import dataclasses
import subprocess


@dataclasses.dataclass
class Command:
    argv: list[str]
    undo: list[str] | None = None
    ignore_failure: bool = False


class World:
    def __init__(self, run_id: str, *, dry_run: bool = False):
        self.run_id = run_id
        self.prefix = f"kvs3ch-{run_id}"
        self.dry_run = dry_run
        self.commands: list[Command] = []
        self.cleanup_commands: list[list[str]] = []
        # Observations populated by a scenario load_fn or a deterministic
        # short/dry-run simulation and consumed by Runner check evaluation.
        self.telemetry: dict = {}

    def run(self, argv: list[str], undo: list[str] | None = None,
            ignore_failure: bool = False) -> None:
        cmd = Command(argv=argv, undo=undo, ignore_failure=ignore_failure)
        self.commands.append(cmd)
        if undo:
            self.cleanup_commands.append(undo)
        if self.dry_run:
            return
        res = subprocess.run(argv, capture_output=True, text=True)
        if res.returncode != 0 and not ignore_failure:
            raise RuntimeError(f"command failed {argv}: {res.stderr.strip()}")

    def create_namespace(self, name: str) -> None:
        full = f"{self.prefix}-{name}"
        self.run(["ip", "netns", "add", full], undo=["ip", "netns", "del", full])

    def veth(self, ns: str, host_if: str, ns_if: str) -> None:
        full = f"{self.prefix}-{ns}"
        self.run(["ip", "link", "add", host_if, "type", "veth", "peer", "name", ns_if],
                 undo=["ip", "link", "del", host_if], ignore_failure=True)
        self.run(["ip", "link", "set", ns_if, "netns", full])

    def netem_delay(self, dev: str, delay_ms: int, jitter_ms: int = 0) -> None:
        self.run(["tc", "qdisc", "add", "dev", dev, "root", "netem",
                  "delay", f"{delay_ms}ms", f"{jitter_ms}ms"],
                 undo=["tc", "qdisc", "del", "dev", dev, "root"], ignore_failure=True)

    def netem_loss(self, dev: str, pct: float) -> None:
        self.run(["tc", "qdisc", "add", "dev", dev, "root", "netem",
                  "loss", f"{pct}%"],
                 undo=["tc", "qdisc", "del", "dev", dev, "root"], ignore_failure=True)

    def rate_limit(self, dev: str, gbit: int) -> None:
        self.run(["tc", "qdisc", "add", "dev", dev, "root", "tbf",
                  "rate", f"{gbit}gbit", "burst", "64k", "latency", "50ms"],
                 undo=["tc", "qdisc", "del", "dev", dev, "root"], ignore_failure=True)

    def nft_rst_existing(self, ns: str, every_s: int = 5, duration_ms: int = 200) -> None:
        table = f"{self.prefix}-rst"
        self.run(["nft", "add", "table", "ip", table], undo=["nft", "delete", "table", "ip", table])
        self.run(["nft", "add", "chain", "ip", table, "out", "{ type filter hook output priority 0; }"])
        self.run(["nft", "add", "rule", "ip", table, "out", "tcp", "flags", "ack", "set",
                  "tcp", "reset"])

    def drop_endpoint(self, dst: str) -> None:
        table = f"{self.prefix}-drop"
        self.run(["nft", "add", "table", "ip", table], undo=["nft", "delete", "table", "ip", table])
        self.run(["nft", "add", "chain", "ip", table, "out", "{ type filter hook output priority 0; }"])
        self.run(["nft", "add", "rule", "ip", table, "out", "ip", "daddr", dst, "drop"])

    def docker_pause(self, container: str) -> None:
        self.run(["docker", "pause", container], undo=["docker", "unpause", container], ignore_failure=True)

    def docker_kill(self, container: str) -> None:
        self.run(["docker", "kill", container], undo=None, ignore_failure=True)

    def docker_start(self, container: str) -> None:
        self.run(["docker", "start", container], ignore_failure=True)

    def cleanup(self) -> None:
        if not self.dry_run:
            for argv in reversed(self.cleanup_commands):
                subprocess.run(argv, capture_output=True, text=True)
        self.cleanup_commands.clear()
