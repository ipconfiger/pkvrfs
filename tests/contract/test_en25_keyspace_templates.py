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


def test_en25_future_segments_are_r55_and_legacy_snapshot_grant():
    reg = gen_iam.load_registry(ROOT / "ci" / "keyspace.toml")
    fams = {f["id"]: f for f in reg["family"]}
    # R5_DEV_PLAN §3.1: seg2 is only granted from R5.5. Legacy seg/* is
    # opt-in (features.segment_v1_unsafe) and needs engine Put/Delete for the
    # shipped packing path (C028).
    assert fams["seg2"]["since"] == "R5.5"
    assert fams["seg-v1"]["since"] == "R5.0"
    assert set(fams["seg-v1"]["engine"]) == {"Put", "Delete"}
    assert fams["seg-v1"]["kvcat"] == []
    # meta-snap-v1 grant covers both the v1 key and legacy engine fallback key.
    grant = fams["meta-snap-v1"]["grant"]
    assert gen_iam.wild(grant, "kvcat-meta/kv-tier1/0123456789abcdef/snap-latest")
    assert gen_iam.wild(grant, "kvcat-meta/0123456789abcdef/snap-latest")
    policies, matrix, errors = gen_iam.generate(reg, "R5.0")
    assert errors == [], errors
    engine = json.dumps(policies["instance-policy.json"])
    assert "seg/*" in engine
    for doc in policies.values():
        assert "seg2/" not in json.dumps(doc)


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


def test_c216_keyspace_mirror_matches_toml_and_policies_per_release():
    tests_dir = str(ROOT / "tests")
    if tests_dir not in sys.path:
        sys.path.insert(0, tests_dir)
    from support import keyspace  # noqa: E402

    reg = gen_iam.load_registry(ROOT / "ci" / "keyspace.toml")
    toml_fams = {f["id"]: f for f in reg["family"]}
    mirror = {k.id: k for k in keyspace.KEY_FAMILIES}
    assert set(mirror) == set(toml_fams)
    for fid, fam in toml_fams.items():
        k = mirror[fid]
        assert k.since == fam["since"], (fid, k.since, fam["since"])
        assert set(k.engine) == set(fam.get("engine", [])), fid
        assert set(k.kvcat) == set(fam.get("kvcat", [])), fid
        assert k.bucket_kind == fam["bucket"], fid
    for release in ("R5.0", "R5.1", "R5.2", "R5.3", "R5.5"):
        policies, matrix, errors = gen_iam.generate(reg, release)
        assert errors == [], (release, errors)
        included = {
            f["id"] for f in reg["family"]
            if gen_iam.version_tuple(f.get("since", "R5.0")) <= gen_iam.version_tuple(release)
        }
        py_included = {f.id for f in keyspace.families_for_release(release)}
        assert py_included == included, release
        for cell in matrix["cells"]:
            assert cell["allowed"] == cell["expected"], (release, cell)
            if cell["account"] == "engine" and cell["action"] != "List":
                want = (cell["family"] in included and
                        cell["action"] in toml_fams[cell["family"]].get("engine", []))
                assert keyspace.account_allows(cell["family"], "engine", cell["action"]) == want


def test_c164_gen_config_explicit_outputs_and_docs_marker(tmp_path):
    import importlib.util
    import subprocess
    wrapper = ROOT / "ci" / "gen_config.py"
    text = wrapper.read_text(encoding="utf-8")
    assert "crates" in text and "config_gen.rs" in text
    assert "docs" in text and "config-reference.md" in text
    assert "refusing to skip silently" in text
    gen_rs = ROOT / "crates" / "kvs3-engine" / "src" / "config_gen.rs"
    assert gen_rs.is_file()
    assert gen_rs.read_text(encoding="utf-8").startswith(
        "// Generated by python/kvs3/tools/gen_config.py; DO NOT EDIT.\n")
    docs = (ROOT / "docs" / "config-reference.md").read_text(encoding="utf-8")
    assert "<!-- BEGIN CONFIG SCHEMA -->" in docs and "<!-- END CONFIG SCHEMA -->" in docs
    assert "| `read_policy.prefetch_window` |" in docs
    # Missing generator must fail instead of returning 0.
    spec = importlib.util.spec_from_file_location("_ci_gen_config_test", wrapper)
    mod = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(mod)
    old_root = mod.ROOT
    try:
        mod.ROOT = tmp_path
        assert mod.main(["--check"]) == 1
    finally:
        mod.ROOT = old_root
    tool = ROOT / "python" / "kvs3" / "tools" / "gen_config.py"
    # Missing rust/docs outputs are stale, not fresh.
    missing = tmp_path / "missing"
    missing.mkdir()
    res = subprocess.run(
        [sys.executable, str(tool), "--check",
         "--rust-out", str(missing / "config_gen.rs"),
         "--docs-out", str(missing / "docs.md")],
        cwd=str(ROOT), capture_output=True, text=True)
    assert res.returncode != 0, res.stdout + res.stderr
    stale_rs = missing / "stale.rs"
    stale_rs.write_text("stale\n", encoding="utf-8")
    stale_docs = missing / "docs.md"
    stale_docs.write_text("<!-- BEGIN CONFIG SCHEMA -->\nold\n<!-- END CONFIG SCHEMA -->\n",
                          encoding="utf-8")
    res = subprocess.run(
        [sys.executable, str(tool), "--check",
         "--rust-out", str(stale_rs), "--docs-out", str(stale_docs)],
        cwd=str(ROOT), capture_output=True, text=True)
    assert res.returncode != 0
    assert "stale" in (res.stderr + res.stdout).lower()


def test_c167_docs_match_schema_metrics_and_prefetch_removal():
    import json as _json
    import tomllib
    schema = _json.loads((ROOT / "schema" / "config").with_suffix(".json").read_text(encoding="utf-8"))
    keys = {k["path"]: k for k in schema["keys"]}
    assert keys["read_policy.prefetch_window"]["default"] == 0
    assert keys["read_policy.prefetch_window"].get("deprecated")
    assert keys["write_policy.prefix_closed"].get("consumer") == "none"
    assert keys["write_policy.durability_by_class"]["default"] == {
        "auto": "durable", "session": "durable", "shared": "durable"}
    ref = (ROOT / "docs" / "config-reference.md").read_text(encoding="utf-8")
    assert "已移除（DP-17）" in ref
    assert "prefetch 相关 `stats_map` 指标" not in ref
    assert "已弃用" in ref and "prefix_closed" in ref
    assert '"auto":"temp"' not in ref.replace(" ", "")
    assert '"auto": "temp"' not in ref
    arch = (ROOT / "docs" / "architecture.md").read_text(encoding="utf-8")
    assert "Prefetch scratch cache" not in arch
    assert "Scratch prefetch removed" in arch
    assert "default map `auto→temp`" not in arch
    assert "all-durable" in arch
    metrics = (ROOT / "python" / "kvs3" / "metrics.py").read_text(encoding="utf-8")
    for name in ("prefetch_requests", "prefetch_hits", "prefetch_drops"):
        assert f'MetricDef("{name}"' not in metrics
    # Feature table in config-reference stays in sync with the registry.
    import subprocess
    res = subprocess.run([sys.executable, str(ROOT / "ci" / "check_features.py")],
                         cwd=str(ROOT), capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
