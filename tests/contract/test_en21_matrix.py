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


def test_en21_6_removing_a_case_fails_cover_check():
    d = ROOT / "deploy" / "e2e" / "matrix"
    spec = e2e_matrix.load_factors(d / "factors.toml")
    doc = json.loads((d / "cases.json").read_text(encoding="utf-8"))
    trimmed = copy.deepcopy(doc["full"])
    trimmed.pop()
    errors = e2e_matrix.check_cover(trimmed, spec["factors"], spec["forbids"])
    assert errors and "uncovered" in errors[0], errors
