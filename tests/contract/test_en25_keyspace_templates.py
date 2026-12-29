"""EN-25 keyspace registry / IAM generation / docs and template checks."""
from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ci"))
import check_templates  # noqa: E402
import gen_iam  # noqa: E402


def test_en25_1_generated_iam_and_matrix_are_in_sync():
    reg = gen_iam.load_registry(ROOT / "ci" / "keyspace.toml")
    assert gen_iam.check(reg, ROOT / "deploy" / "iam",
                         ROOT / "tests" / "iam" / "matrix.json", "R5.0") == []
    matrix = json.loads((ROOT / "tests" / "iam" / "matrix.json").read_text(encoding="utf-8"))
    assert len(matrix["cells"]) == 160
    assert all(c["allowed"] == c["expected"] for c in matrix["cells"])
    # Manual edit to a generated policy is red.
    import tempfile
    with tempfile.TemporaryDirectory() as td:
        iam = Path(td) / "iam"
        iam.mkdir()
        for name in ("instance-policy.json", "kvcat-policy.json"):
            (iam / name).write_text((ROOT / "deploy" / "iam" / name).read_text(encoding="utf-8") + " ", encoding="utf-8")
        errs = gen_iam.check(reg, iam, ROOT / "tests" / "iam" / "matrix.json", "R5.0")
        assert any("differs" in e for e in errs), errs


def test_en25_2_auto_deny_for_overlapping_family_and_grant_check():
    reg = gen_iam.load_registry(ROOT / "ci" / "keyspace.toml")
    reg = json.loads(json.dumps(reg))
    reg["family"].append({
        "id": "wild-overlap",
        "bucket": "meta",
        "pattern": "kvcat-meta/{bucket}/{ns16}/LEASE",
        "grant": "kvcat-meta/kv-*/*",
        "engine": [],
        "kvcat": ["Get"],
        "since": "R5.0",
    })
    policy, cells, errors = gen_iam.build_policy(reg, "kvcat", "R5.0")
    assert any(s["Effect"] == "Deny" and any("LEASE" in r for r in s["Resource"])
               for s in policy["Statement"])
    assert all(c["allowed"] == c["expected"] for c in cells)
    bad = json.loads(json.dumps(reg))
    bad["family"][0]["grant"] = "other/*"
    assert gen_iam.validate_keyspace(bad)


def test_en25_keyspace_includes_ports_and_families_in_docs():
    assert check_templates.check_keyspace_docs(ROOT) == []
    reg = gen_iam.load_registry(ROOT / "ci" / "keyspace.toml")
    assert {"rustfs_s3", "kvcat", "kvcat_admin"}.issubset(reg["ports"])
    ids = {f["id"] for f in reg["family"]}
    for required in ("row", "probe", "ns-descriptor", "epoch", "lease", "rules", "seg2"):
        assert required in ids


def test_en25_6_templates_parse_and_pair_conflicts():
    errors, warnings = check_templates.check(ROOT)
    assert errors == [], errors
    # Current templates intentionally have cross-host vLLM vs loopback kvcat;
    # pair_conflicts reports it and strict mode turns it into an error.
    assert warnings, "expected loopback/remote pairing warning"
    errors_strict, _ = check_templates.check(ROOT, strict_pairs=True)
    assert any("loopback" in e for e in errors_strict)
    doc = json.loads((ROOT / "deploy" / "vllm" / "llama31-70b.json").read_text(encoding="utf-8"))
    assert check_templates.pair_conflicts(doc, {"listen": "127.0.0.1:7070"})
    assert not check_templates.pair_conflicts(doc, {"listen": "0.0.0.0:7070"})


def test_priority4_gen_config_wrapper_check():
    import subprocess
    res = subprocess.run([sys.executable, str(ROOT / "ci" / "gen_config.py"), "--check"],
                         cwd=str(ROOT), capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
