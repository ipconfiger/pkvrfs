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
