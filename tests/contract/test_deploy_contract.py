"""Deploy template contracts (R2-10..15/24/26, I-7/I-8/I-9, SE-1/SE-5)."""
from __future__ import annotations

import json
import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEPLOY = ROOT / "deploy"


def test_kvcat_toml_auth_and_unknown_safe_template():
    data = tomllib.loads((DEPLOY / "kvcat" / "kvcat.toml").read_text(encoding="utf-8"))
    assert data["insecure"] is False
    assert data["auth_token_file"] and data["admin_token_file"]
    assert data["auth_token_file"] != data["admin_token_file"]
    assert data["listen"].startswith("127.0.0.1:")
    assert data["s3_bucket"] and data["kvcat_meta_bucket"]


def test_kvcat_service_restart_and_ordering():
    svc = (DEPLOY / "kvcat" / "kvcat.service").read_text(encoding="utf-8")
    assert "RestartSec=5" in svc
    assert "StartLimitIntervalSec=0" in svc


def test_bucket_init_uses_json_bodies_and_readback():
    sh = (DEPLOY / "rustfs" / "bucket-init.sh").read_text(encoding="utf-8")
    assert "--data-binary" in sh
    assert "content-type: application/json" in sh
    assert "bucket-durability" in sh and "bucket-etag" in sh
    assert "|| true" not in sh


def test_vllm_templates_new_config_and_backpressure_watermarks():
    files = sorted((DEPLOY / "vllm").glob("*.json"))
    assert files
    found = 0
    for p in files:
        cfg = json.loads(p.read_text(encoding="utf-8"))
        assert cfg["kv_connector"] == "OffloadingConnector"
        assert cfg["kv_load_failure_policy"] == "recompute"
        tiers = cfg["kv_connector_extra_config"]["secondary_tiers"]
        kvs3 = [t for t in tiers if t.get("type") == "RustFSKVTier"]
        if not kvs3:
            continue
        found += 1
        for tier in kvs3:
            bp = tier["backpressure"]
            assert bp["high_water_s"] == 0.05
            assert bp["low_water_s"] == 0.025
            assert "catalog_token_file" in tier
            assert "catalog_meta_bucket" in tier
            assert "https://" not in " ".join(tier.get("endpoints", []))
            assert tier["catalog_url"].startswith("http://")
            assert "allow_unclaimed_writes" not in tier["write_policy"] or isinstance(
                tier["write_policy"]["allow_unclaimed_writes"], bool)
    assert found >= 1


def test_iam_templates_no_prefix_condition_and_epoch_access():
    for name in ("instance-policy.json", "kvcat-policy.json"):
        text = (DEPLOY / "iam" / name).read_text(encoding="utf-8")
        policy = json.loads(text)
        assert "s3:prefix" not in text
        for stmt in policy["Statement"]:
            assert "Condition" not in stmt or "s3:prefix" not in json.dumps(stmt["Condition"])
    kvcat = json.loads((DEPLOY / "iam" / "kvcat-policy.json").read_text(encoding="utf-8"))
    resources = [r for s in kvcat["Statement"] for r in (s["Resource"] if isinstance(s["Resource"], list) else [s["Resource"]])]
    assert any("_epoch/" in r for r in resources)
    assert any("kvcat-meta" in r for r in resources)


def test_tier1_script_secure_tokens_shape():
    text = (ROOT / "tests" / "env" / "tier1.sh").read_text(encoding="utf-8")
    assert "insecure = true" in text or ("auth_token_file" in text and "admin_token_file" in text)
