"""EN-21 pairwise matrix generator/checker contract tests."""
from __future__ import annotations

import copy
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import e2e_matrix  # noqa: E402


def test_en21_matrix_cases_cover_all_valid_pairs_and_match_generator():
    d = ROOT / "deploy" / "e2e" / "matrix"
    spec = e2e_matrix.load_factors(d / "factors.toml")
    doc = json.loads((d / "cases.json").read_text(encoding="utf-8"))
    assert e2e_matrix.check_cover(doc["full"], spec["factors"], spec["forbids"]) == []
    assert e2e_matrix.check_cover(doc["pr_subset"], spec["factors"], spec["forbids"],
                                  fixed=spec["pr_subset"]) == []
    full, pr = e2e_matrix.generate_all(spec)
    assert doc["full"] == full and doc["pr_subset"] == pr
    assert all(c["backend"] == "mocks3" and c["version"] == "N/N" for c in pr)
    assert not any(c["transport"] == "rdma-stub" and c["backend"] == "rustfs"
                   for c in doc["full"])
    assert not any(c["transport"] == "rdma-stub" and c["version"] == "N/N-1"
                   for c in doc["full"])
    assert 9 <= len(full) <= 16


def test_en21_matrix_runtime_entrypoints_and_disclosure():
    readme = (ROOT / "deploy" / "e2e" / "matrix" / "README.md").read_text(encoding="utf-8")
    flat = " ".join(readme.split())
    handoff = (ROOT / "docs" / "handoff-r5.md").read_text(encoding="utf-8")
    open_section = handoff.split("## Open / not implemented in this tree", 1)[1].split("## ", 1)[0]
    assert "EN-21" in open_section
    assert "x-rustfs-nixl" in readme and "dlopen" in flat
    # C259: real matrix/long runners and NIXL stub link path are present and
    # consume cases.json; README describes the implemented runner instead of
    # claiming no consumer exists.
    matrix_test = ROOT / "tests" / "e2e" / "matrix" / "test_matrix.py"
    assert matrix_test.is_file()
    matrix_src = matrix_test.read_text(encoding="utf-8")
    assert "cases.json" in matrix_src
    assert "rdma-stub" in matrix_src and "libnixl_capi.so" in readme
    assert (ROOT / "tests" / "e2e" / "long" / "runner.py").is_file()
    assert (ROOT / "tests" / "support" / "nixl_stub.py").is_file()
    assert (ROOT / "crates" / "kvs3-mocks3" / "src" / "rdma_sim.rs").is_file()
    assert "no e2e test or workflow consumes it yet" not in flat


def test_en21_6_removing_a_case_fails_cover_check():
    d = ROOT / "deploy" / "e2e" / "matrix"
    spec = e2e_matrix.load_factors(d / "factors.toml")
    doc = json.loads((d / "cases.json").read_text(encoding="utf-8"))
    trimmed = copy.deepcopy(doc["full"])
    trimmed.pop()
    errors = e2e_matrix.check_cover(trimmed, spec["factors"], spec["forbids"])
    assert errors and "uncovered" in errors[0], errors
