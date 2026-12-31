"""EN-18 chaos harness semantics + EN-29 soak statistics (no root/network)."""
from __future__ import annotations

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
import sys
sys.path.insert(0, str(ROOT / "tests"))
from support.chaos import checks, scenarios  # noqa: E402
from support.chaos.runner import Runner  # noqa: E402
from support.chaos.world import World  # noqa: E402
from support.soak import stats  # noqa: E402


class FakeDriver:
    def __init__(self, *, hits=2, wrong_row=False):
        self.tpc = 64
        self.hits = hits
        self.wrong_row = wrong_row
        self.steps = 0

    def prefix(self, ctx, keys):
        return self.hits

    def step(self):
        self.steps += 1

    def row_bytes(self, slot):
        key = bytes([slot + 1]) * 32 + (0).to_bytes(4, "big")
        return checks.expected_row(key, 64)


def test_en18_4_sim_request_content_check_and_timeout():
    key = bytes([1]) * 32 + (0).to_bytes(4, "big")
    d = FakeDriver(hits=1)
    r = checks.sim_request(d, None, [key], 64, 1.0, lambda n: 1.0, tpc=64)
    assert r.ok and r.hit == 1

    class BadDriver(FakeDriver):
        def row_bytes(self, slot):
            return b"x" * 64

    r = checks.sim_request(BadDriver(hits=1), None, [key], 64, 1.0, lambda n: 1.0)
    assert not r.ok and "wrong KV" in r.reason

    class NeverDriver(FakeDriver):
        def prefix(self, ctx, keys):
            return None

    t = [0.0]
    def clock():
        t[0] += 0.5
        return t[0]
    r = checks.sim_request(NeverDriver(), None, [key], 64, 1.0, lambda n: 1.0,
                           sleep=lambda _s: None, clock=clock)
    assert not r.ok and "converge" in r.reason

    class BoomDriver(FakeDriver):
        def prefix(self, ctx, keys):
            raise RuntimeError("boom")

    r = checks.sim_request(BoomDriver(), None, [key], 64, 1.0, lambda n: 1.0)
    assert not r.ok and "exception" in r.reason


def test_en18_generic_checks():
    res = [checks.Ok(ttft=1.0, hit=1), checks.Ok(ttft=2.5, hit=1)]
    errs = checks.generic_checks(res, beta=0.5, t_rec_of_request=[1.0, 1.0],
                                 scheduler_p99=0.106, control_scheduler_p99=0.1,
                                 audit_missing=0)
    assert any("TTFT" in e for e in errs)
    assert any("scheduler p99" in e for e in errs)
    errs = checks.generic_checks([checks.Failed(reason="x")], beta=0.5, t_rec_of_request=[1.0],
                                 scheduler_p99=0.1, control_scheduler_p99=0.1,
                                 audit_missing=2)
    assert any("request failures" in e for e in errs) and any("audit" in e for e in errs)


def test_en18_scenarios_and_dry_run_cleanup(tmp_path):
    ids = {s.id for s in scenarios.SCENARIOS}
    assert {"CH-01", "CH-02", "CH-03", "CH-04", "CH-05", "CH-08",
            "CH-12a", "CH-12b", "CH-12c", "CH-13", "CH-15"}.issubset(ids)
    assert len(scenarios.SCENARIOS) == 11
    ch13 = next(s for s in scenarios.SCENARIOS if s.id == "CH-13")
    assert "throughput-load" in [st.name for st in ch13.steps]
    scn = next(s for s in scenarios.SCENARIOS if s.id == "CH-01")
    world = World("test", dry_run=True)
    runner = Runner(scn, world, run_dir=tmp_path, dry_run=True)
    rec = runner.run()
    assert rec["dry_run"] is True and rec["scenario"] == "CH-01"
    assert any(e["name"] == "cleanup" for e in rec["events"])
    # Fault and undo commands were generated with this run's prefix only.
    joined = " ".join(" ".join(c.argv) for c in world.commands)
    assert "tc" in joined and "netem" in joined
    assert (tmp_path / "CH-01.json").is_file()
    assert (tmp_path / "CH-01.timeline.jsonl").is_file()
    world.netem_delay("veth0", 20, 5)
    world.nft_rst_existing("ns")
    world.drop_endpoint("10.77.0.1")
    world.docker_pause("kvs3-stor")
    world.docker_kill("kvs3-stor")
    all_cmds = "\n".join(" ".join(c.argv) for c in world.commands)
    for needle in ("tc qdisc add", "nft add table", "docker pause", "docker kill"):
        assert needle in all_cmds
    assert world.prefix in all_cmds
    assert len(world.cleanup_commands) >= 2


def test_c258_chaos_runner_cli_evaluates_checks_and_workflow_present(tmp_path):
    import os
    import subprocess
    wf = (ROOT / ".github" / "workflows" / "nightly-chaos.yml").read_text(encoding="utf-8")
    assert "support.chaos.run --dry-run" in wf
    assert "--set ejects=2" in wf
    assert "actions/upload-artifact" in wf
    handoff = (ROOT / "docs" / "handoff-r5.md").read_text(encoding="utf-8")
    open_section = handoff.split("## Open / not implemented in this tree", 1)[1].split("## ", 1)[0]
    assert "nightly-chaos.yml" in open_section
    assert "no nightly-chaos workflow exists" not in open_section
    env = {**os.environ, "PYTHONPATH": str(ROOT / "tests")}
    out = tmp_path / "chaos"
    env["PYTHONPATH"] = str(ROOT / "tests")
    res = subprocess.run(
        [sys.executable, "-m", "support.chaos.run", "--dry-run",
         "--run-dir", str(out), "--json-out", str(tmp_path / "summary.json")],
        cwd=str(ROOT), env=env, capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    summary = json.loads((tmp_path / "summary.json").read_text(encoding="utf-8"))
    assert len(summary["scenarios"]) == len(scenarios.SCENARIOS)
    assert all(s["ok"] and s["verdict"] == "pass" and s["checks"]
               for s in summary["scenarios"])
    # Injected telemetry that violates a declared check must fail non-zero.
    res = subprocess.run(
        [sys.executable, "-m", "support.chaos.run", "--dry-run",
         "--scenario", "CH-01", "--set", "ejects=2"],
        cwd=str(ROOT), env=env, capture_output=True, text=True)
    assert res.returncode != 0 and "ejects" in res.stderr
    # Live mode without a load_fn fails closed (no fabricated green).
    res = subprocess.run(
        [sys.executable, "-m", "support.chaos.run", "--mode", "live",
         "--scenario", "CH-01"],
        cwd=str(ROOT), env=env, capture_output=True, text=True)
    assert res.returncode != 0


def test_en29_soak_stats_and_accelerated_plan():
    xs = [float(i) for i in range(20)]
    ys = [1000.0 + 10.0 * x + (5.0 if x % 3 == 0 else 0.0) for x in xs]
    slope = stats.theil_sen_slope(xs, ys)
    assert abs(slope - 10.0) < 2.0
    res = stats.leak_check_hourly(xs, ys)
    assert res["verdict"] == "green"
    leaky = [1000.0 * (1.0 + 0.02 * x) for x in xs]
    assert stats.leak_check_hourly(xs, leaky)["verdict"] == "red"
    tc = stats.TriggerCounter()
    for m in ("temp_ttl", "watermark", "checkpoint", "failover", "snapshot_rebuild"):
        for _ in range(20):
            tc.hit(m)
    assert tc.missing(stats.ACCELERATED_SOAK["required_triggers"]) == []
    tc.hit("temp_ttl", 1)
    assert stats.audit_delta(["a", "b"], ["b", "c"]) == {"missing": ["a"], "orphans": ["c"]}
    assert stats.ACCELERATED_SOAK["wal_retention_s"] == 1800
