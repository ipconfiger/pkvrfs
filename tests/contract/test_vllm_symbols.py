"""EN-19 vLLM symbol registry tools (static parts run without vLLM)."""
from __future__ import annotations

import importlib.util
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("vllm_symbols", ROOT / "ci" / "vllm_symbols.py")
sym = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(sym)


def test_scan_detects_unregistered_imports_in_temp_file(tmp_path):
    py = tmp_path / "sample.py"
    py.write_text("from vllm.v1.kv_offload.base import LookupResult\n"
                  "import vllm.v1.core.kv_cache_utils as kcu\n", encoding="utf-8")
    used = sym.scan_used([tmp_path])
    assert "vllm.v1.kv_offload.base.LookupResult" in used
    assert "vllm.v1.core.kv_cache_utils" in used


def test_repository_registry_matches_imports():
    used = sym.scan_used()
    registered = sym.load_used(sym.USED_PATH)
    assert set(used) == registered
    entries = sym.load_used_entries(sym.USED_PATH)
    private_names = {e["name"].rsplit(".", 1)[-1] for e in entries if e.get("private")}
    for name in ("_offload_key_positions", "_maximal_prefix_lookup",
                 "_VllmReqContext", "NONE_HASH"):
        assert name in private_names
    for e in entries:
        if e.get("private"):
            assert e.get("purpose"), e
            assert e.get("used_by"), e


def test_diff_snapshots_reports_changed_added_removed():
    a = {"vllm": "0.35.0", "symbols": {"X": {"kind": "class"}, "Y": {"kind": "enum"}}}
    b = {"vllm": "0.35.0", "symbols": {"X": {"kind": "dataclass"}, "Z": {"kind": "class"}}}
    diffs = sym.diff_snapshots(a, b)
    assert any("changed symbol X" in d for d in diffs)
    assert any("removed symbol Y" in d for d in diffs)
    assert any("added symbol Z" in d for d in diffs)
    assert sym.diff_snapshots(a, a) == []
    c = {"vllm": "0.36.0", "symbols": a["symbols"]}
    assert any("version" in d for d in sym.diff_snapshots(a, c))
