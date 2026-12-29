"""EN-17 image pipeline / production cleanup contract checks."""
from __future__ import annotations

import base64
import hashlib
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DOCKER = ROOT / "deploy" / "docker"
BUILD_ID = "a" * 40


def _make_wheel(path: Path, *, requires_python=">=3.12", bad_record_hash=False,
                omit_record=False, missing_requires=False):
    files = {
        "kvs3/_native.abi3.so": b"native" + BUILD_ID.encode(),
        "kvs3/tools/configure.py": b"print('configure')\n",
        "kvs3/tools/lint.py": b"print('lint')\n",
        "kvs3/tools/fingerprint.py": b"print('fingerprint')\n",
        "kvs3/tools/warmup.py": b"print('warmup')\n",
        "kvs3/vllm_tier.py": b"pass\n",
        "kvs3/config.py": b"pass\n",
        "kvs3/policies.py": b"pass\n",
        "kvs3/namespace.py": b"pass\n",
    }
    dist = "kvs3-1.0.0.dist-info"
    meta = "Metadata-Version: 2.1\nName: kvs3\nVersion: 1.0.0\n"
    if not missing_requires:
        meta += f"Requires-Python: {requires_python}\n"
    files[f"{dist}/METADATA"] = meta.encode()
    rows = []
    for name, data in files.items():
        digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
        if bad_record_hash and name == "kvs3/config.py":
            digest = "A" * len(digest)
        rows.append(f"{name},sha256={digest},{len(data)}")
    if not omit_record:
        rows.append(f"{dist}/RECORD,,")
        files[f"{dist}/RECORD"] = ("\n".join(rows) + "\n").encode()
    with zipfile.ZipFile(path, "w") as z:
        for name, data in files.items():
            z.writestr(name, data)


def _verify(wheel: Path):
    return subprocess.run(
        [sys.executable, str(DOCKER / "scripts" / "verify_wheel.py"), str(wheel),
         "--version", "1.0.0", "--build-id", BUILD_ID],
        capture_output=True, text=True,
    )


def test_en17_1_4_dockerfile_pipeline_stages_and_clean_production_image():
    text = (DOCKER / "Dockerfile").read_text(encoding="utf-8")
    assert "# syntax=docker/dockerfile" in text
    for stage in ("AS builder", "AS artifacts", "AS runtime", "AS runtime-test", "AS release"):
        assert stage in text, stage
    marker = "FROM " + "$" + "{BASE_IMAGE} AS runtime"
    assert marker in text
    last = text.rstrip().splitlines()[-1].strip()
    assert last == "FROM runtime AS release"
    assert "build-artifacts.sh /out" in text
    assert "sha256sum -c SHA256SUMS" in text
    assert "--mount=type=bind,from=artifacts" in text
    assert "USER 2000:0" in text
    runtime_part = text.split(marker, 1)[1].split("FROM runtime AS runtime-test", 1)[0]
    assert "mocks3" not in runtime_part.split("LABEL", 1)[0]
    test_part = text.split("FROM runtime AS runtime-test", 1)[1].split("FROM runtime AS release", 1)[0]
    assert "/a/bin/mocks3" in test_part
    assert "ARG RUST_VERSION=1.98.0" in text
    assert (DOCKER / "scripts" / "assert_image.sh").stat().st_mode & 0o111


def test_en17_2_dockerignore_allowlist_denies_secrets_and_git():
    text = (ROOT / ".dockerignore").read_text(encoding="utf-8")
    lines = [ln.strip() for ln in text.splitlines() if ln.strip() and not ln.startswith("#")]
    assert lines[0] == "*"
    for needed in ("!Cargo.toml", "!crates/**", "!python/**", "!deploy/vllm/*.json",
                   "!deploy/docker/rootfs/**", "!deploy/docker/scripts/**"):
        assert needed in lines, needed
    for deny in ("**/creds*.json", "**/*.token", "**/*.pem", "**/*.key"):
        assert deny in lines
        assert lines.index(deny) > lines.index("!python/**")
    assert ".git" not in lines


def test_en17_3_build_recipe_uses_single_script_and_named_context():
    builder = (DOCKER / "build-image.sh").read_text(encoding="utf-8")
    assert "deploy/docker/Dockerfile" in builder
    assert "--build-context" in builder
    assert ".build/docker/context" not in builder
    assert "status --porcelain" in builder and "KVS3_BUILD_ID" in builder
    assert "--build-id" in builder
    assert "WITH_TEST_IMAGE" in builder
    script = (DOCKER / "scripts" / "build-artifacts.sh").read_text(encoding="utf-8")
    assert "rustup-init" in script and "sha256sum -c" in script
    assert "KVS3_BUILD_ID" in script and "verify_wheel.py" in script
    tv = (ROOT / "ci" / "tool-versions.toml").read_text(encoding="utf-8")
    env = (ROOT / "ci" / "versions.env").read_text(encoding="utf-8")
    assert "rustup_init_sha256" in tv and "KVS3_RUSTUP_INIT_SHA256" in env


def test_en17_verify_wheel_record_and_requires_python(tmp_path):
    good = tmp_path / "kvs3-1.0.0-cp312-abi3-manylinux_2_34_x86_64.whl"
    _make_wheel(good)
    res = _verify(good)
    assert res.returncode == 0, res.stderr

    (tmp_path / "badhash").mkdir()
    bad_hash = tmp_path / "badhash" / "kvs3-1.0.0-cp312-abi3-manylinux_2_34_x86_64.whl"
    _make_wheel(bad_hash, bad_record_hash=True)
    res = _verify(bad_hash)
    assert res.returncode == 1 and "RECORD hash mismatch" in res.stderr

    (tmp_path / "norecord").mkdir()
    no_record = tmp_path / "norecord" / "kvs3-1.0.0-cp312-abi3-manylinux_2_34_x86_64.whl"
    _make_wheel(no_record, omit_record=True)
    res = _verify(no_record)
    assert res.returncode == 1 and "RECORD" in res.stderr

    (tmp_path / "badpy").mkdir()
    bad_py = tmp_path / "badpy" / "kvs3-1.0.0-cp312-abi3-manylinux_2_34_x86_64.whl"
    _make_wheel(bad_py, requires_python=">=3.11")
    res = _verify(bad_py)
    assert res.returncode == 1 and "Requires-Python" in res.stderr


def test_env17_assert_image_script_checks_production_contents():
    text = (DOCKER / "scripts" / "assert_image.sh").read_text(encoding="utf-8")
    for needle in ("mocks3", "rustc", "cargo", "rustup", "maturin", "/src",
                   "/opt/rust", "/opt/build-venv", "dpkg-query", "base-setuid",
                   "creds.json", "*.token", "*.pem", "*.key", "setuid"):
        assert needle in text, needle
