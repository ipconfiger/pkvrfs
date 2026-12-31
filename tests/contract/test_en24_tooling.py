"""EN-24 coverage ratchet, file-size and unused-pub tooling tests."""
from __future__ import annotations

import datetime as dt
import importlib.util
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ci"))
import check_coverage  # noqa: E402
import check_file_size  # noqa: E402
import unused_pub  # noqa: E402
TODAY = dt.date(2026, 12, 29)


def _report(covered: int, count: int, filename="crates/kvs3-engine/src/lib.rs"):
    return {"data": [{"files": [{"filename": filename, "summary": {
        "lines": {"covered": covered, "count": count}}}]}]}


def test_en24_1_coverage_ratchet_floor_and_drop():
    baselines = {
        "allowed_drop_pp": 0.2,
        "crate": {"kvs3-engine": {"floor": 80.0, "covered": 900, "count": 1000}},
        "module": {"sign-and-http": {"floor": 90.0, "paths": ["sigv4.rs"]}},
    }
    errors, _ = check_coverage.check(_report(790, 1000), baselines)
    assert any("floor" in e for e in errors), errors
    errors, _ = check_coverage.check(_report(895, 1000), baselines)
    assert any("dropped" in e for e in errors), errors
    errors, _ = check_coverage.check(_report(900, 1000), baselines)
    assert errors == []


def test_en24_coverage_missing_report_fails_and_python_floor(tmp_path):
    import subprocess
    res = subprocess.run([sys.executable, str(ROOT / "ci" / "check_coverage.py")],
                         capture_output=True, text=True)
    assert res.returncode != 0, res.stdout + res.stderr
    xml = tmp_path / "coverage.xml"
    xml.write_text(
        '<coverage lines-valid="100" lines-covered="90" line-rate="0.9" '
        'branches-valid="100" branches-covered="80" branch-rate="0.8" />',
        encoding="utf-8")
    baselines = {"python": {"floor": 84.0}}
    assert check_coverage.check_python(xml, baselines) == []
    errs = check_coverage.check_python(xml, {"python": {"floor": 90.0}})
    assert any("floor" in e for e in errs), errs
    # Wired into CI: lint runs check_features/hot_icount, rust-test/coverage
    # run cargo llvm-cov + check_coverage, py-unit checks the Python XML floor.
    ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    assert "cargo llvm-cov" in ci and "ci/check_coverage.py --report" in ci
    assert "ci/check_coverage.py --python-report" in ci
    assert "ci/check_features.py" in ci
    assert "ci/hot_icount.py --check-exempt" in ci
    assert "ci/perf_guard.py" in ci and "--changed-files" in ci and "--statuses" in ci
    assert "ci/nightly_freshness.py" in ci


def test_en24_2_file_size_check_allowlist_and_expiry(tmp_path):
    src = tmp_path / "crates" / "kvs3-engine" / "src" / "lib.rs"
    src.parent.mkdir(parents=True)
    src.write_text("\n".join(["// line"] * 2501) + "\n", encoding="utf-8")
    (tmp_path / "ci").mkdir()
    errs = check_file_size.check(tmp_path, TODAY)
    assert any("lib.rs" in e and "2501" in e for e in errs), errs
    allow = tmp_path / "ci" / "file-size-allowlist.toml"
    allow.write_text(
        f'[[allow]]\npath = "crates/kvs3-engine/src/lib.rs"\nreason = "handoff"\n'
        f'owner = "engine"\nexpires = "2027-01-31"\n', encoding="utf-8")
    assert check_file_size.check(tmp_path, TODAY) == []
    allow.write_text(
        f'[[allow]]\npath = "crates/kvs3-engine/src/lib.rs"\nreason = "handoff"\n'
        f'owner = "engine"\nexpires = "2026-01-01"\n', encoding="utf-8")
    errs = check_file_size.check(tmp_path, TODAY)
    assert any("expired" in e for e in errs), errs
    # Current repository passes via tracked allowlist.
    assert check_file_size.check(ROOT, TODAY) == []


def test_en24_unused_pub_detects_and_allows(tmp_path):
    common = tmp_path / "crates" / "kvs3-common" / "src"
    common.mkdir(parents=True)
    (common / "a.rs").write_text("pub fn orphan_fn() -> u8 { 1 }\n", encoding="utf-8")
    errs = unused_pub.check(tmp_path, TODAY)
    assert any("orphan_fn" in e for e in errs), errs
    caller = tmp_path / "crates" / "kvs3-engine" / "src"
    caller.mkdir(parents=True)
    (caller / "b.rs").write_text("fn use_it() { let _ = orphan_fn(); }\n", encoding="utf-8")
    assert unused_pub.check(tmp_path, TODAY) == []
    (caller / "b.rs").unlink()
    allow = tmp_path / "ci" / "unused-pub-allowlist.toml"
    allow.parent.mkdir()
    allow.write_text(
        '[[allow]]\nfunction = "orphan_fn"\nreason = "public api"\nowner = "common"\n'
        'expires = "2027-01-31"\n', encoding="utf-8")
    assert unused_pub.check(tmp_path, TODAY) == []
    assert unused_pub.check(ROOT, TODAY) == []
