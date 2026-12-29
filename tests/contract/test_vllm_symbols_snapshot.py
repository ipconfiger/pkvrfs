"""EN-19 symbol introspection/export tests without real vLLM."""
from __future__ import annotations

import importlib
import json
import sys
import types
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ci"))
import vllm_symbols as sym  # noqa: E402


def test_describe_symbol_dataclass_enum_class_function(tmp_path, monkeypatch):
    mod = tmp_path / "snapshot_fake_mod.py"
    mod.write_text(
        "from dataclasses import dataclass, field\n"
        "from enum import Enum\n"
        "from abc import ABC, abstractmethod\n"
        "class Lookup(Enum):\n"
        "    MISS = 0\n"
        "    HIT = 1\n"
        "@dataclass(frozen=True, slots=True)\n"
        "class JobResult:\n"
        "    job_id: int\n"
        "    success: bool = False\n"
        "    keys: list | None = None\n"
        "class Base(ABC):\n"
        "    @abstractmethod\n"
        "    def lookup(self, key): ...\n"
        "    def submit_load(self, job, timeout=1.0): ...\n"
        "def helper(a, b=2):\n"
        "    return a + b\n",
        encoding="utf-8",
    )
    monkeypatch.syspath_prepend(str(tmp_path))
    sys.modules.pop("snapshot_fake_mod", None)
    lookup = sym.describe_symbol("snapshot_fake_mod.Lookup")
    assert lookup["kind"] == "enum" and lookup["members"] == ["MISS", "HIT"]
    result = sym.describe_symbol("snapshot_fake_mod.JobResult")
    assert result["kind"] == "dataclass"
    assert result["frozen"] is True and result["slots"] is True
    fields = {f[0]: f[2] for f in result["fields"]}
    assert fields == {"job_id": False, "success": True, "keys": True}
    base = sym.describe_symbol("snapshot_fake_mod.Base")
    assert base["kind"] == "class" and base["abstract"] == ["lookup"]
    assert "submit_load" in base["methods"]
    params = base["methods"]["submit_load"]["params"]
    assert [p["name"] for p in params] == ["job", "timeout"]
    assert params[1]["default"] is True
    fn = sym.describe_symbol("snapshot_fake_mod.helper")
    assert fn["kind"] == "function"
    assert [p["name"] for p in fn["signature"]["params"]] == ["a", "b"]


def test_export_snapshot_uses_used_registry_and_skips_private(tmp_path, monkeypatch):
    fake = types.ModuleType("vllm")
    fake.__version__ = "0.35.0-test"
    monkeypatch.setitem(sys.modules, "vllm", fake)
    used = tmp_path / "used.toml"
    used.write_text(
        "schema = 1\n"
        "[[symbol]]\n"
        "name = \"vllm_symbols.diff_snapshots\"\n"
        "private = false\n"
        "used_by = [\"x.py\"]\n"
        "[[symbol]]\n"
        "name = \"vllm._private.NONE_HASH\"\n"
        "private = true\n"
        "purpose = \"none hash\"\n"
        "used_by = [\"x.py\"]\n",
        encoding="utf-8",
    )
    monkeypatch.setattr(sym, "USED_PATH", used)
    doc = sym.export_snapshot()
    assert doc["vllm"] == "0.35.0-test"
    assert doc["symbols"]["vllm_symbols.diff_snapshots"]["kind"] == "function"
    assert doc["symbols"]["vllm._private.NONE_HASH"] == {
        "kind": "private-dependency", "purpose": "none hash",
    }
    # diff is stable JSON
    assert sym.diff_snapshots(doc, doc) == []


def test_snapshot_status_is_pending_or_valid_schema():
    snap = ROOT / "tests" / "vllm_contract" / "symbols" / "vllm-0.35.0.json"
    readme = (ROOT / "tests" / "vllm_contract" / "symbols" / "README.md").read_text(encoding="utf-8")
    assert "--export" in readme and "pending" in readme
    if snap.is_file():
        doc = json.loads(snap.read_text(encoding="utf-8"))
        assert doc.get("vllm") == "0.35.0"
        assert doc.get("symbols")
        # Every registered symbol is represented.
        for name in sym.load_used(sym.USED_PATH):
            assert name in doc["symbols"], name
