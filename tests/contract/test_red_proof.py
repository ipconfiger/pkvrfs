"""Red-proof archive and gate registry validation (C232)."""
from __future__ import annotations

import datetime as dt
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT / "ci") not in sys.path:
    sys.path.insert(0, str(ROOT / "ci"))
import gate  # noqa: E402


def _head() -> str:
    return subprocess.check_output(
        ["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True).strip()


def _index(tmp_path: Path) -> Path:
    p = tmp_path / "index.toml"
    p.write_text(
        '[[red]]\nrc = "RC-TV"\nsuite = "gn01"\n'
        'test = "tests.unit.test_a::test_x"\ngate = "GN-01"\n'
        'fixed_by = "X"\narchive = "proof/red/RC-TV.json"\nstate = "red"\n',
        encoding="utf-8")
    return p


def _archive(tmp_path: Path, *args: str):
    out = tmp_path / "RC-TV.json"
    res = subprocess.run(
        [sys.executable, str(ROOT / "ci" / "red.py"), "archive",
         "--rc", "RC-TV", "--index", str(_index(tmp_path)),
         "--actual", "5", "--op", "<=", "--limit", "2", "--out", str(out), *args],
        capture_output=True, text=True)
    return res, out


def test_red_archive_requires_head_and_failing_numeric_assertion(tmp_path):
    head = _head()
    res, out = _archive(tmp_path, "--build-id", head)
    assert res.returncode == 0, res.stderr
    doc = json.loads(out.read_text(encoding="utf-8"))
    assert doc["valid"] is True and doc["build_id"] == head
    assert doc["asserts"][0]["pass"] is False
    # Non-HEAD build id rejected without writing a record.
    res = subprocess.run(
        [sys.executable, str(ROOT / "ci" / "red.py"), "archive",
         "--rc", "RC-TV", "--index", str(_index(tmp_path)),
         "--actual", "5", "--op", "<=", "--limit", "2",
         "--build-id", "0" * 40, "--out", str(tmp_path / "bad-head.json")],
        capture_output=True, text=True)
    assert res.returncode != 0 and "HEAD" in res.stderr
    assert not (tmp_path / "bad-head.json").exists()
    # Passing assertion rejected (actual 1 <= 2).
    out3 = tmp_path / "pass.json"
    res = subprocess.run(
        [sys.executable, str(ROOT / "ci" / "red.py"), "archive", "--rc", "RC-TV",
         "--index", str(_index(tmp_path)), "--actual", "1", "--op", "<=",
         "--limit", "2", "--build-id", head, "--out", str(out3)],
        capture_output=True, text=True)
    assert res.returncode != 0 and "failing" in res.stderr
    assert not out3.exists()
    # Non-numeric actual rejected.
    out4 = tmp_path / "nan.json"
    res = subprocess.run(
        [sys.executable, str(ROOT / "ci" / "red.py"), "archive", "--rc", "RC-TV",
         "--index", str(_index(tmp_path)), "--actual", "notanumber", "--op", "<=",
         "--limit", "2", "--build-id", head, "--out", str(out4)],
        capture_output=True, text=True)
    assert res.returncode != 0 and "numeric" in res.stderr
    assert not out4.exists()


def test_gate_validates_red_archive_contents_and_real_registry(tmp_path):
    errs: list[str] = []
    entries = gate.load_red(ROOT / "proof" / "red" / "index.toml", ROOT, errs)
    assert entries and errs == [], errs
    idx = _index(tmp_path)
    # Missing archive fails.
    errs = []
    gate.load_red(idx, tmp_path, errs)
    assert any("缺存档" in e for e in errs), errs
    # Archive with passing assertion fails.
    archive = tmp_path / "proof" / "red" / "RC-TV.json"
    archive.parent.mkdir(parents=True)
    archive.write_text(json.dumps({
        "schema": "kvs3-result/1", "valid": True, "build_id": "a" * 40,
        "asserts": [{"id": "RC-TV", "op": "<=", "limit": 2, "pass": True}],
    }), encoding="utf-8")
    errs = []
    gate.load_red(idx, tmp_path, errs)
    assert any("pass" in e for e in errs), errs
    # Valid failing archive passes.
    archive.write_text(json.dumps({
        "schema": "kvs3-result/1", "valid": True, "build_id": "a" * 40,
        "asserts": [{"id": "RC-TV", "op": "<=", "limit": 2, "pass": False,
                     "test": "tests.unit.test_a::test_x"}],
    }), encoding="utf-8")
    errs = []
    gate.load_red(idx, tmp_path, errs)
    assert errs == [], errs
