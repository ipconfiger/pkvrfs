"""Additional EN-18/EN-29/EN-21 fixture and handoff contract tests."""
from __future__ import annotations

import json
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
sys.path.insert(0, str(ROOT / "scripts"))
from support.chaos import control_scenarios, failpoints, scenarios  # noqa: E402
from support.chaos.runner import Runner  # noqa: E402
from support.chaos.world import World  # noqa: E402


def test_en18_all_data_plane_scenarios_dry_run(tmp_path):
    assert len(scenarios.SCENARIOS) == 11
    for scn in scenarios.SCENARIOS:
        world = World(f"dry-{scn.id}", dry_run=True)
        rec = Runner(scn, world, run_dir=tmp_path, dry_run=True).run()
        assert rec["scenario"] == scn.id
        assert any(e["name"] == "cleanup" for e in rec["events"])
        assert (tmp_path / f"{scn.id}.json").is_file()
        assert scn.checks
    # Fault commands use the run prefix and generated undo entries.
    scn12 = next(s for s in scenarios.SCENARIOS if s.id == "CH-12a")
    world = World("dry-12a", dry_run=True)
    Runner(scn12, world, dry_run=True).run()
    joined = "\n".join(" ".join(c.argv) for c in world.commands)
    assert "kvs3ch-dry-12a-drop" in joined
    assert any(c.undo and "nft delete table" in " ".join(c.undo) for c in world.commands)


def test_en29_control_plane_scenarios_and_failpoint_parser():
    ids = {s.id for s in control_scenarios.CONTROL_SCENARIOS}
    assert ids == {"CH-06", "CH-07a", "CH-07b", "CH-09", "CH-10", "CH-11",
                   "CH-14", "CH-16", "CH-17", "CH-19"}
    for s in control_scenarios.CONTROL_SCENARIOS:
        assert s.steps and s.assertions
    fps = failpoints.parse_text(
        "# comment\n"
        "kvcat.before_delete=panic;times=2\n"
        "kvcat.lease_check=stop\n"
        "engine.publish=sleep:100\n"
        "gc.lock=off\n"
    )
    assert fps["kvcat.before_delete"].action == "panic"
    assert fps["kvcat.before_delete"].take() == "panic"
    assert fps["kvcat.before_delete"].take() == "panic"
    assert fps["kvcat.before_delete"].take() is None
    assert fps["engine.publish"].take() == "sleep:100"
    assert fps["gc.lock"].take() is None
    try:
        failpoints.parse_line("bad-line")
        raise AssertionError("expected bad failpoint")
    except ValueError:
        pass
    try:
        failpoints.parse_line("x=bogus")
        raise AssertionError("bogus action should fail")
    except ValueError:
        pass


def test_en21_nixl_symbols_match_engine_readonly_and_rules():
    symbols = [
        ln.strip()
        for ln in (ROOT / "deploy" / "nixl" / "symbols.txt").read_text(encoding="utf-8").splitlines()
        if ln.strip() and not ln.startswith("#")
    ]
    assert len(symbols) == 20
    rdma = (ROOT / "crates" / "kvs3-engine" / "src" / "rdma.rs").read_text(encoding="utf-8")
    for sym in symbols:
        assert f'"{sym}"' in rdma, sym
    rules = tomllib.loads((ROOT / "deploy" / "nixl" / "delivery-rules.toml").read_text(encoding="utf-8"))
    assert {r["name"] for r in rules["rule"]} == {
        "deliver", "ignore", "refuse", "late_write", "partial_500", "short"
    }
    for r in rules["rule"]:
        assert r["behavior"] and r["engine_expect"]
    stub = (ROOT / "crates" / "kvs3-nixl-stub" / "src" / "lib.rs").read_text(encoding="utf-8")
    for sym in symbols:
        assert f"fn {sym}(" in stub, sym
    cargo = (ROOT / "crates" / "kvs3-nixl-stub" / "Cargo.toml").read_text(encoding="utf-8")
    assert "cdylib" in cargo and "kvs3-nixl-stub" in cargo


def test_c260_symbol_snapshot_workflow_and_parity(tmp_path):
    import subprocess
    wf = (ROOT / ".github" / "workflows" / "nightly-contract.yml").read_text(encoding="utf-8")
    contract_job = wf.split("  contract:", 1)[1].split("  report:", 1)[0]
    for cmd in (
        "python3 ci/vllm_symbols.py --check-used",
        "python3 ci/vllm_symbols.py --export /out/vllm-035.json",
        "python3 ci/vllm_symbols.py --compare tests/vllm_contract/symbols/vllm-0.35.0.json /out/vllm-035.json",
    ):
        assert cmd in contract_job, cmd
    main = wf.split("  main-lane:", 1)[1]
    assert "|| echo SYMBOL_DIFF" not in main
    assert "--export /out/vllm-main.json" in main
    assert "--compare tests/vllm_contract/symbols/vllm-0.35.0.json /out/vllm-main.json" in main
    assert "main-diff.txt" in main
    assert "MAIN_DIFF" in main
    assert "result-main-lane" in main
    assert "exit \"$rc\"" in main
    # Snapshot is regenerable from used.toml (21 symbols including dynamic stats).
    used = {e["name"] for e in tomllib.loads(
        (ROOT / "tests" / "vllm_contract" / "symbols" / "used.toml").read_text(encoding="utf-8"))["symbol"]}
    snap = json.loads(
        (ROOT / "tests" / "vllm_contract" / "symbols" / "vllm-0.35.0.json").read_text(encoding="utf-8"))
    assert set(snap["symbols"]) == used and len(used) == 21
    a = tmp_path / "a.json"
    b = tmp_path / "b.json"
    a.write_text(json.dumps({"vllm": "0.35.0", "symbols": {"x": {"kind": "class"}}}), encoding="utf-8")
    b.write_text(json.dumps({"vllm": "0.35.0", "symbols": {}}), encoding="utf-8")
    res = subprocess.run([sys.executable, str(ROOT / "ci" / "vllm_symbols.py"),
                          "--compare", str(a), str(b)], capture_output=True, text=True)
    assert res.returncode != 0 and "removed symbol x" in res.stdout


def test_handoff_notes_match_artifacts_and_evidence_validates_when_present():
    import datetime as dt
    if str(ROOT / "ci") not in sys.path:
        sys.path.insert(0, str(ROOT / "ci"))
    import check_claims

    handoff = (ROOT / "docs" / "handoff-r5.md").read_text(encoding="utf-8")
    for needle in ("EN-22", "EN-20", "EN-19", "EN-15", "EN-12", "EN-25", "EN-28",
                   "EN-30", "EN-31", "NIXL", "failpoint", "kvs3-sim"):
        assert needle in handoff, needle
    implemented = handoff.split("## Implemented in the closure waves", 1)[1].split("## ", 1)[0]
    open_section = handoff.split("## Open / not implemented in this tree", 1)[1].split("## ", 1)[0]
    for needle in ("EN-20", "EN-21", "EN-24", "EN-29", "EN-33", "kvs3-sim", "chaos"):
        assert needle in open_section, needle
    assert "kvs3-sim dry-run harness" not in implemented
    # Artifact-backed disclosures: validate the artifact when it exists instead of
    # asserting it never appears (future implementation must not turn this red).
    sim_crate = ROOT / "crates" / "kvs3-sim"
    if sim_crate.exists():
        sim_cargo = tomllib.loads(
            (sim_crate / "Cargo.toml").read_text(encoding="utf-8"))
        assert sim_cargo.get("package", {}).get("name") == "kvs3-sim"
    soak_runner = ROOT / "tests" / "support" / "soak" / "run.py"
    if soak_runner.exists():
        assert soak_runner.read_text(encoding="utf-8").strip()
    for roll in (ROOT / "proof" / "conditional").glob("*/ROLL.json"):
        doc = json.loads(roll.read_text(encoding="utf-8"))
        assert isinstance(doc, dict) and "rollback" in doc, roll
    # Claims registry is validated by content (proven entries must carry valid
    # evidence); it is not kept green by forbidding future proof.
    claims_doc = tomllib.loads((ROOT / "proof" / "claims.toml").read_text(encoding="utf-8"))
    errors, _warnings = check_claims.validate_claims(claims_doc, ROOT, dt.date.today())
    assert errors == [], errors
    # GA decision artifacts: validate the documented layout when present
    # instead of asserting they never exist.
    for decision in (ROOT / "proof" / "ga").glob("*/DECISION.md"):
        gdir = decision.parent
        for rel in ("INDEX.json", "gates.json", "release.json", "open-issues.md",
                    "soak", "drills"):
            assert (gdir / rel).exists(), f"{gdir.name} DECISION.md without {rel}"
        assert decision.read_text(encoding="utf-8").strip()
    # EN-19 snapshot pending is documented explicitly.
    readme = (ROOT / "tests" / "vllm_contract" / "symbols" / "README.md").read_text(encoding="utf-8")
    assert "pending" in readme.lower() and "--export" in readme
