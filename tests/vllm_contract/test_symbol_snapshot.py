"""EN-19 symbol snapshot/used-registry parity (C260).

Runs inside the real vLLM contract image; verifies the committed 0.35.0
snapshot can be regenerated from used.toml and has no stale extra symbols.
"""
from __future__ import annotations

import json
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SYMBOLS = ROOT / "tests" / "vllm_contract" / "symbols"
USED = SYMBOLS / "used.toml"
SNAPSHOT = SYMBOLS / "vllm-0.35.0.json"


def test_symbol_snapshot_matches_used_registry_exactly():
    used = {
        entry["name"]
        for entry in tomllib.loads(USED.read_text(encoding="utf-8")).get("symbol", [])
    }
    snap = json.loads(SNAPSHOT.read_text(encoding="utf-8"))
    assert snap["vllm"] == "0.35.0"
    assert set(snap["symbols"]) == used, (
        f"snapshot extra={sorted(set(snap['symbols']) - used)} "
        f"missing={sorted(used - set(snap['symbols']))}"
    )
    assert "vllm.distributed.kv_transfer.kv_connector.v1.offloading.metrics.OffloadingConnectorStats" in used


def test_dynamic_stats_symbol_is_in_used_registry():
    used = {
        entry["name"]
        for entry in tomllib.loads(USED.read_text(encoding="utf-8")).get("symbol", [])
    }
    # python/kvs3/metrics.py imports this path dynamically; tests/vllm_contract
    # must keep it statically imported so --check-used sees it.
    assert (
        "vllm.distributed.kv_transfer.kv_connector.v1.offloading.metrics."
        "OffloadingConnectorStats"
    ) in used
    conftest = (ROOT / "tests" / "vllm_contract" / "conftest.py").read_text(
        encoding="utf-8"
    )
    assert "OffloadingConnectorStats" in conftest
