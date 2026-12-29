"""Deploy template contracts (R2-10..15/24/26, I-7/I-8/I-9, SE-1/SE-5)."""
from __future__ import annotations

import json
import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEPLOY = ROOT / "deploy"


def test_kvcat_toml_auth_and_unknown_safe_template():
    text = (DEPLOY / "kvcat" / "kvcat.toml").read_text(encoding="utf-8")
    data = tomllib.loads(text)
    assert data["insecure"] is False
    assert data["auth_token_file"] and data["admin_token_file"]
    assert data["auth_token_file"] != data["admin_token_file"]
    assert data["listen"].startswith("127.0.0.1:")
    assert data["s3_bucket"] and data["kvcat_meta_bucket"]
    # CS-02: v1 interim retention defaults are explicit in the template.
    assert data["temp_ttl_s"] == 3600
    assert data["temp_grace_s"] == 60
    assert "temp_ttl_s = max(60, min(3600" in text
    assert "516000" in text


def test_kvcat_service_restart_and_ordering():
    svc = (DEPLOY / "kvcat" / "kvcat.service").read_text(encoding="utf-8")
    assert "RestartSec=1" in svc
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
            assert "failure_threshold" not in bp
            assert "failure_threshold" not in p.read_text(encoding="utf-8")
            assert tier["read_policy"]["gamma"] == 0.85
            assert tier["namespace"]["model_fp"] == "REPLACE_WITH_KVS3_FINGERPRINT"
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


def test_rustfs_credentials_file_only_and_unit_hardening():
    env = (DEPLOY / "rustfs" / "rustfs.env").read_text(encoding="utf-8")
    assert "RUSTFS_ACCESS_KEY_FILE=/run/credentials/rustfs.service/rustfs-access-key" in env
    assert "RUSTFS_SECRET_KEY_FILE=/run/credentials/rustfs.service/rustfs-secret-key" in env
    assert "RUSTFS_ADDRESS=10.10.0.10:9000" in env
    assert "RUSTFS_CONSOLE_ENABLE=false" in env
    for line in env.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        assert not stripped.startswith((
            "RUSTFS_ACCESS_KEY=", "RUSTFS_SECRET_KEY=",
            "RUSTFS_ROOT_USER=", "RUSTFS_ROOT_PASSWORD=",
        )), f"plaintext RustFS credential variable in template: {stripped}"

    svc = (DEPLOY / "rustfs" / "rustfs.service").read_text(encoding="utf-8")
    assert "LoadCredential=rustfs-access-key:/etc/rustfs/credentials/access-key" in svc
    assert "LoadCredential=rustfs-secret-key:/etc/rustfs/credentials/secret-key" in svc
    assert (
        "ExecStartPre=+/usr/local/lib/kvs3/check-credentials.sh files "
        "/etc/rustfs/credentials/access-key /etc/rustfs/credentials/secret-key"
    ) in svc

    check = (DEPLOY / "rustfs" / "check-credentials.sh").read_text(encoding="utf-8")
    assert "exit 78" in check
    assert "files)" in check and "probe)" in check
    assert "RUSTFS_ACCESS_KEY" in check and "RUSTFS_SECRET_KEY" in check
    assert "rustfsadmin" in check and "minioadmin" in check
    assert "--aws-sigv4 aws:amz:us-east-1:s3" in check
    assert "-K -" in check or "--user" not in check


def test_bucket_init_and_iam_init_keep_secrets_off_command_lines():
    bucket = (DEPLOY / "rustfs" / "bucket-init.sh").read_text(encoding="utf-8")
    assert "--user" not in bucket
    assert "S3_ENV" not in bucket
    assert "env -u AWS_SESSION_TOKEN" not in bucket
    assert "-K -" in bucket
    assert "check-credentials.sh" in bucket and " probe " in bucket
    assert "AWS_ACCESS_KEY_ID=\"$ADMIN_AK\"" in bucket

    iam = (DEPLOY / "rustfs" / "iam-init.sh").read_text(encoding="utf-8")
    for path in (
        "/rustfs/admin/v3/add-canned-policy?name=",
        "/rustfs/admin/v3/add-user?accessKey=",
        "/rustfs/admin/v3/set-user-or-group-policy?policyName=",
    ):
        assert path in iam
    assert '"status":"enabled"' in iam
    assert "--rotate" in iam and "--migrate-epoch" in iam and "--policy-dir" in iam
    assert "-K -" in iam and "--user" not in iam
    assert "chmod 0600" in iam
    assert "exit 78" in iam
    assert "print_manual_steps" in iam


def test_iam_archive_and_restricted_policy_shape():
    for name in ("instance-policy-7cf9893e36.json", "kvcat-policy-7cf9893e36.json"):
        assert (DEPLOY / "iam" / "archive" / name).is_file()
    inst = (DEPLOY / "iam" / "instance-policy.json").read_text(encoding="utf-8")
    kvcat = (DEPLOY / "iam" / "kvcat-policy.json").read_text(encoding="utf-8")
    for text in (inst, kvcat):
        assert "seg/" not in text and "seg2/" not in text
        assert "????????????????" not in text
    # Instance must not read _epoch directly; kvcat has explicit Deny for LEASE/RULES.
    assert "_epoch/" not in inst
    assert '"Effect": "Deny"' in kvcat
    assert "LEASE" in kvcat and "RULES" in kvcat


def test_version_single_source_and_build_id_wiring():
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    version = cargo["workspace"]["package"]["version"]
    pyproject = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    assert pyproject["project"]["dynamic"] == ["version"]
    assert "version" not in pyproject["project"]

    # Code, scripts, image definition and deployment docs must not hard-code the version.
    literal_files = [
        ROOT / "pyproject.toml",
        ROOT / "python" / "kvs3" / "__init__.py",
        DEPLOY / "docker" / "Dockerfile",
        DEPLOY / "docker" / "build-image.sh",
        DEPLOY / "docker" / "README.md",
        ROOT / "README.md",
        ROOT / "docs" / "install-deploy.md",
    ]
    for path in literal_files:
        text = path.read_text(encoding="utf-8")
        assert version not in text, f"version literal {version} found in {path}"
    for rel in ("README.md", "deploy/docker/README.md", "docs/install-deploy.md"):
        assert "<版本>" in (ROOT / rel).read_text(encoding="utf-8")

    init_py = (ROOT / "python" / "kvs3" / "__init__.py").read_text(encoding="utf-8")
    assert "importlib.metadata" in init_py and "_native" in init_py and "0+unknown" in init_py

    build_id = (ROOT / "crates" / "build-support" / "build_id.rs").read_text(encoding="utf-8")
    assert "rerun-if-env-changed=KVS3_BUILD_ID" in build_id
    assert "KVS3_BUILD_ID=" in build_id
    for crate in ("kvs3-engine", "kvs3-kvcat", "kvs3-mocks3"):
        br = (ROOT / "crates" / crate / "build.rs").read_text(encoding="utf-8")
        assert 'include!("../build-support/build_id.rs")' in br and "emit();" in br

    builder = (DEPLOY / "docker" / "build-image.sh").read_text(encoding="utf-8")
    assert "status --porcelain" in builder
    assert "KVS3_BUILD_ID" in builder
    assert 'org.opencontainers.image.revision' in builder
    assert 'ai.vllm.build.commit' in builder
    assert "--build-id" in builder

    dockerfile = (DEPLOY / "docker" / "Dockerfile").read_text(encoding="utf-8")
    assert "ARG KVS3_BUILD_ID" in dockerfile
    assert "org.opencontainers.image.revision" in dockerfile
    assert "org.opencontainers.image.source" in dockerfile
    assert "ai.vllm.build.commit" in dockerfile
    assert "--build-id" in dockerfile
    wheel = (DEPLOY / "docker" / "scripts" / "verify_wheel.py").read_text(encoding="utf-8")
    assert "--build-id" in wheel

    harness = (ROOT / "tests" / "support" / "harness.py").read_text(encoding="utf-8")
    assert "--short" not in harness
    assert '"rev-parse", "HEAD"' in harness
