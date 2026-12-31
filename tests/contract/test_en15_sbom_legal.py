"""EN-15 SBOM/legal generators, workflow config and pyo3 handoff plan."""
from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def _metadata():
    return {
        "packages": [
            {"id": "root", "name": "kvs3-kvcat", "version": "0.1.0", "license": "Apache-2.0"},
            {"id": "mock", "name": "kvs3-mocks3", "version": "0.1.0", "license": "Apache-2.0"},
            {"id": "eng", "name": "kvs3-engine", "version": "0.1.0", "license": "Apache-2.0"},
            {"id": "d1", "name": "serde", "version": "1.0.0", "license": "MIT OR Apache-2.0"},
            {"id": "d2", "name": "zstd", "version": "0.13.0", "license": "MIT"},
        ],
        "resolve": {"nodes": [
            {"id": "root", "deps": [{"pkg": "d1"}]},
            {"id": "mock", "deps": [{"pkg": "d2"}]},
            {"id": "eng", "deps": [{"pkg": "d1"}, {"pkg": "d2"}]},
            {"id": "d1", "deps": []}, {"id": "d2", "deps": []},
        ]},
    }


def test_generate_sbom_and_legal_and_check(tmp_path):
    meta = tmp_path / "meta.json"
    meta.write_text(json.dumps(_metadata()), encoding="utf-8")
    sdir = tmp_path / "sbom"
    res = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "generate_sbom.py"),
         "--metadata", str(meta), "--build-id", "a" * 40, "--out-dir", str(sdir)],
        capture_output=True, text=True,
    )
    assert res.returncode == 0, res.stderr
    files = sorted(p.name for p in sdir.glob("*.cdx.json"))
    assert files == ["kvcat.cdx.json", "mocks3.cdx.json", "wheel.cdx.json"]
    doc = json.loads((sdir / "kvcat.cdx.json").read_text(encoding="utf-8"))
    names = {c["name"] for c in doc["components"]}
    assert names == {"kvs3-kvcat", "serde"}
    chk = subprocess.run(
        [sys.executable, str(ROOT / "ci" / "check_sbom.py"), "check",
         str(sdir / "kvcat.cdx.json"), str(meta), "--package", "kvs3-kvcat",
         "--build-id", "a" * 40],
        capture_output=True, text=True,
    )
    assert chk.returncode == 0, chk.stderr
    notice = tmp_path / "NOTICE"
    res = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "generate_legal.py"),
         "--metadata", str(meta), "--out", str(notice)],
        capture_output=True, text=True,
    )
    assert res.returncode == 0, res.stderr
    text = notice.read_text(encoding="utf-8")
    assert "kvs3-kvcat 0.1.0: Apache-2.0" in text
    assert "serde 1.0.0: MIT OR Apache-2.0" in text
    assert "zstd 0.13.0: MIT" in text


def test_en15_check_sbom_subject_digest_required_and_checked():
    ci_dir = str(ROOT / "ci")
    if ci_dir not in sys.path:
        sys.path.insert(0, ci_dir)
    import check_sbom  # noqa: E402

    meta = _metadata()
    subject = "b" * 64
    sbom = check_sbom.generate(meta, "kvs3-kvcat", "a" * 40, subject)
    props = {p["name"]: p["value"]
             for p in sbom["metadata"]["properties"]}
    assert props["kvs3:subject_sha256"] == subject
    assert check_sbom.check_sbom(sbom, meta, "kvs3-kvcat", "a" * 40, subject) == []
    errs = check_sbom.check_sbom(sbom, meta, "kvs3-kvcat", "a" * 40, "c" * 64)
    assert any("subject sha256" in e for e in errs), errs
    missing = check_sbom.generate(meta, "kvs3-kvcat", "a" * 40)
    errs = check_sbom.check_sbom(missing, meta, "kvs3-kvcat", "a" * 40, subject)
    assert any("missing kvs3:subject_sha256" in e for e in errs), errs


def test_en15_workflow_uses_actual_crate_sbom_names_and_pyo3_plan():
    nimg = (ROOT / ".github" / "workflows" / "nightly-image.yml").read_text(encoding="utf-8")
    assert "--package kvs3-kvcat" in nimg
    rel = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
    for pkg in ("kvs3-kvcat", "kvs3-mocks3", "kvs3-engine"):
        assert f"--package {pkg}" in rel, pkg
    assert "release/sbom/wheel.cdx.json" in rel
    assert "kvs3-image-manifest" in rel and "IMAGE_DIGEST" in rel
    plan = (ROOT / "docs" / "pyo3-upgrade-plan.md").read_text(encoding="utf-8")
    for needle in ("RUSTSEC-2025-0020", "0.24.1", "allow_threads", "downcast",
                   "exceptions.toml", "abi3-py312"):
        assert needle in plan, needle
    deny = (ROOT / "deny.toml").read_text(encoding="utf-8")
    assert "openssl-sys" in deny and "wildcards" in deny
    dep = (ROOT / ".github" / "workflows" / "dependency-gate.yml").read_text(encoding="utf-8")
    assert "cargo deny --locked check advisories licenses bans sources" in dep
    assert "pip_audit -r" in dep
