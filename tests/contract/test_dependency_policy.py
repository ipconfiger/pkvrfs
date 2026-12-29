"""EN-15 exception registry and SBOM contract tests."""
from __future__ import annotations

import datetime as dt
import importlib.util
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def _load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / "ci" / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


gen = _load("gen_exceptions")
sbom = _load("check_sbom")
TODAY = dt.date(2026, 12, 29)


def _doc(**over):
    e = {
        "id": "RUSTSEC-2099-0001",
        "scope": "cargo",
        "package": "example",
        "reason": "not called",
        "owner": "platform",
        "expires": "2027-01-31",
    }
    e.update(over)
    return {"exception": [e]}


def test_en15_3_expired_overlong_and_stale_exceptions_fail():
    errors = gen.validate(_doc(expires="2026-12-01"), TODAY)
    assert any("expired" in e for e in errors), errors
    errors = gen.validate(_doc(expires="2027-06-01"), TODAY)
    assert any("90 days" in e for e in errors), errors
    errors = gen.validate(_doc(expires="2027-01-31"), TODAY)
    assert errors == []
    hits = {"pip": ["other-package"]}
    errors = gen.check_hits(_doc(scope="pip", expires="2027-01-31"), hits)
    assert any("no longer matches" in e for e in errors), errors
    hits = {"pip": ["example"]}
    assert gen.check_hits(_doc(scope="pip", expires="2027-01-31"), hits) == []


def test_en15_registry_rejects_bad_scope_and_missing_fields():
    assert any("unknown scope" in e for e in gen.validate(_doc(scope="weird"), TODAY))
    bad = _doc()
    del bad["exception"][0]["owner"]
    assert any("missing fields" in e for e in gen.validate(bad, TODAY))


def test_en15_registry_empty_and_deny_config_consistent():
    assert gen.validate({"exception": []}, TODAY) == []
    errors = gen.check(ROOT, TODAY)
    assert errors == [], errors
    deny = (ROOT / "deny.toml").read_text(encoding="utf-8")
    assert "openssl-sys" in deny and "MIT" in deny and "advisories" in deny


def test_en15_6_sbom_matches_cargo_metadata():
    metadata = {
        "packages": [
            {"id": "root", "name": "kvcat", "version": "0.1.0"},
            {"id": "dep1", "name": "serde", "version": "1.0.0"},
            {"id": "unrelated", "name": "other", "version": "2.0.0"},
        ],
        "resolve": {
            "nodes": [
                {"id": "root", "deps": [{"pkg": "dep1"}]},
                {"id": "dep1", "deps": []},
                {"id": "unrelated", "deps": []},
            ]
        },
    }
    doc = sbom.generate(metadata, "kvcat", "abc123")
    assert sbom.check_sbom(doc, metadata, "kvcat", "abc123") == []
    # Extra/missing component and build id mismatch are red.
    doc["components"].append({"type": "library", "name": "extra", "version": "9"})
    assert any("extra" in e for e in sbom.check_sbom(doc, metadata, "kvcat", "abc123"))
    doc["components"].pop()
    assert any("build_id" in e for e in sbom.check_sbom(doc, metadata, "kvcat", "different"))
    del doc["metadata"]["properties"]
    assert any("build_id" in e for e in sbom.check_sbom(doc, metadata, "kvcat"))


def test_en15_security_and_dependabot_present():
    assert "Report a vulnerability" in (ROOT / "SECURITY.md").read_text(encoding="utf-8")
    dep = (ROOT / ".github" / "dependabot.yml").read_text(encoding="utf-8")
    for eco in ("cargo", "github-actions", "docker", "pip"):
        assert f"package-ecosystem: {eco}" in dep
