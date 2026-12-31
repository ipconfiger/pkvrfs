"""C216: keyspace.py must be driven by the authoritative ci/keyspace.toml."""
from __future__ import annotations

import tomllib
from pathlib import Path

from support import keyspace

ROOT = Path(__file__).resolve().parents[2]
TOML = ROOT / "ci" / "keyspace.toml"


def test_keyspace_families_match_toml_ids_actions_and_since():
    reg = tomllib.loads(TOML.read_text(encoding="utf-8"))
    rows = {r["id"]: r for r in reg["family"]}
    assert [f.id for f in keyspace.KEY_FAMILIES] == list(rows)
    for fam in keyspace.KEY_FAMILIES:
        row = rows[fam.id]
        assert fam.bucket_kind == row["bucket"]
        assert fam.since == row["since"], f"{fam.id}: python {fam.since} vs toml {row['since']}"
        assert fam.engine == frozenset(row.get("engine", [])), fam.id
        assert fam.kvcat == frozenset(row.get("kvcat", [])), fam.id
        # Every family sample key classifies back to its own family.
        bucket = "kv-lp" if fam.bucket_kind == "data" else "kvcat-meta"
        assert keyspace.classify_key(keyspace.sample_key(fam.id, bucket), bucket, "GetObject") == fam.id


def test_release_filter_follows_toml_and_design_r55_segments():
    reg = tomllib.loads(TOML.read_text(encoding="utf-8"))
    rows = {r["id"]: r for r in reg["family"]}
    r50 = {f.id for f in keyspace.families_for_release("R5.0")}
    for fam in ("lease", "rules", "meta-probe", "v1-frozen",
                "meta-v2-state", "meta-v2-snap"):
        assert fam in r50, f"{fam} is R5.0 in ci/keyspace.toml and must be required"
    # The authoritative TOML marks future segments R5.5.
    assert rows["seg2"]["since"] == "R5.5"
    assert "seg2" not in r50
    assert "seg2" in {f.id for f in keyspace.families_for_release("R5.5")}
    # seg-v1 must follow whatever the registry declares (single source of truth).
    assert ("seg-v1" in r50) == (rows["seg-v1"]["since"] == "R5.0")


def test_no_extra_no_current_caller_exemptions():
    # delivery.md LP-10 defines exactly one exemption: kvcat reading _ns/.
    assert keyspace.NO_CURRENT_CALLER == {("kvcat", "Get", "ns-descriptor")}


def test_expected_r50_cells_include_previously_hidden_policy_allows():
    cells = keyspace.all_allowed_object_cells(release="R5.0")
    for want in [
        ("kvcat", "Get", "lease"),
        ("kvcat", "Put", "lease"),
        ("kvcat", "Get", "rules"),
        ("kvcat", "Put", "rules"),
        ("kvcat", "Get", "meta-probe"),
        ("kvcat", "Put", "meta-probe"),
        ("kvcat", "Delete", "meta-probe"),
        ("kvcat", "Get", "v1-frozen"),
        ("kvcat", "Delete", "v1-frozen"),
        ("kvcat", "Get", "meta-v2-state"),
        ("kvcat", "Delete", "meta-v2-state"),
        ("kvcat", "Get", "meta-v2-snap"),
        ("engine", "Get", "meta-v2-snap"),
        ("engine", "Abort", "row"),
    ]:
        assert want in cells, want
    assert ("engine", "Abort", "probe") not in cells
    assert not any(fam == "seg2" for _, _, fam in cells)
