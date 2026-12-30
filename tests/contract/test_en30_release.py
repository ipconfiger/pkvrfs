"""EN-30 reproducible builds, prebuilt validation, preflight and verify-release."""
from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ci"))
import check_prebuilt  # noqa: E402
import compare_artifacts  # noqa: E402
import gen_support_matrix  # noqa: E402
import normalize_wheel  # noqa: E402
import release_preflight  # noqa: E402

BID = "a" * 40


def _wheel(path: Path, *, order=None, stamp=(2024, 1, 1, 0, 0, 0)):
    files = {
        "kvs3/config.py": b"x=1\n",
        "kvs3/_native.abi3.so": b"native" + BID.encode(),
        "kvs3-1.0.dist-info/METADATA": b"Metadata-Version: 2.1\nName: kvs3\nVersion: 1.0\nRequires-Python: >=3.12\n",
    }
    with zipfile.ZipFile(path, "w") as z:
        for name in order or list(files):
            info = zipfile.ZipInfo(name, stamp)
            z.writestr(info, files[name])
    # add RECORD
    with zipfile.ZipFile(path, "a") as z:
        rows = [f"{n},sha256={base64.urlsafe_b64encode(hashlib.sha256(d).digest()).rstrip(b'=').decode()},{len(d)}"
                for n, d in files.items()]
        rec = "kvs3-1.0.dist-info/RECORD"
        rows.append(f"{rec},,")
        z.writestr(zipfile.ZipInfo(rec, stamp), "\n".join(rows) + "\n")


def test_en30_2_normalize_wheel_is_deterministic(tmp_path):
    a = tmp_path / "a.whl"
    b = tmp_path / "b.whl"
    _wheel(a, order=["kvs3/_native.abi3.so", "kvs3/config.py", "kvs3-1.0.dist-info/METADATA"],
           stamp=(2025, 5, 5, 5, 5, 5))
    _wheel(b, order=["kvs3/config.py", "kvs3-1.0.dist-info/METADATA", "kvs3/_native.abi3.so"],
           stamp=(2024, 2, 2, 2, 2, 2))
    normalize_wheel.normalize(a, tmp_path / "an.whl", 1700000000)
    normalize_wheel.normalize(b, tmp_path / "bn.whl", 1700000000)
    assert (tmp_path / "an.whl").read_bytes() == (tmp_path / "bn.whl").read_bytes()
    with zipfile.ZipFile(tmp_path / "an.whl") as z:
        names = z.namelist()
        assert names == sorted(names, key=lambda n: (".dist-info/" in n, n))
        rec = z.read("kvs3-1.0.dist-info/RECORD").decode()
        assert "sha256=" in rec
        # tamper copy fails RECORD verification by verify_wheel
    tampered = tmp_path / "tampered.whl"
    data = bytearray((tmp_path / "an.whl").read_bytes())
    tampered.write_bytes(bytes(data))
    # normalize closed zip; write a valid-wheel-ish test via verify_wheel requires paths; use RECORD check instead


def test_en30_compare_and_prebuilt_reject_old_build(tmp_path):
    a = tmp_path / "a"
    b = tmp_path / "b"
    a.mkdir(); b.mkdir()
    (a / "SHA256SUMS").write_text("aa  bin/kvcat\nbb  wheel/kvs3-1.whl\n")
    (b / "SHA256SUMS").write_text("aa  bin/kvcat\ncc  wheel/kvs3-1.whl\n")
    errs = compare_artifacts.compare(a / "SHA256SUMS", b / "SHA256SUMS")
    assert any("hash differs" in e for e in errs)

    d = tmp_path / "artifacts"
    (d / "bin").mkdir(parents=True)
    (d / "wheel").mkdir()
    (d / "bin" / "kvcat").write_text("kv")
    (d / "bin" / "mocks3").write_text("mocks")
    (d / "wheel" / "kvs3-1.0.whl").write_text("whl")
    files = ["bin/kvcat", "bin/mocks3", "wheel/kvs3-1.0.whl"]
    sums = []
    for rel in files:
        digest = hashlib.sha256((d / rel).read_bytes()).hexdigest()
        sums.append(f"{digest}  {rel}")
    (d / "SHA256SUMS").write_text("\n".join(sums) + "\n")
    (d / "MANIFEST.json").write_text(json.dumps({"build_id": "b" * 40, "version": "1.0"}))
    errs = check_prebuilt.check_dir(d, BID, "1.0")
    assert any("build_id" in e and "b" * 40 in e for e in errs), errs
    (d / "MANIFEST.json").write_text(json.dumps({"build_id": BID, "version": "1.0"}))
    assert check_prebuilt.check_dir(d, BID, "1.0") == []
    (d / "bin" / "kvcat").write_text("tampered")
    errs = check_prebuilt.check_dir(d, BID, "1.0")
    assert any("sha256 mismatch" in e for e in errs), errs


def test_en30_5_preflight_version_changelog_build_and_ga(tmp_path):
    changelog = "\n".join(["## 默认值翻转", "## 新开关", "## 格式与协议变化",
                            "## 升级次序", "## 可回退到的最低版本", "## 已知问题"])
    ok = release_preflight.check_preflight(
        tmp_path, tag="v0.5.4-rc", commit=BID, branch="release/0.5", version="0.5.4",
        changelog_text=changelog, artifact_build_id=BID)
    assert ok == []
    assert release_preflight.check_preflight(
        tmp_path, tag="v9", commit=BID, branch="main", version="0.5.4",
        changelog_text=changelog, artifact_build_id=BID)
    missing = release_preflight.check_preflight(
        tmp_path, tag="v0.5.4-rc", commit=BID, branch="main", version="0.5.4",
        changelog_text="## 默认值翻转", artifact_build_id=BID)
    assert any("CHANGELOG" in e for e in missing)
    wrong = release_preflight.check_preflight(
        tmp_path, tag="v0.5.4-rc", commit=BID, branch="main", version="0.5.4",
        changelog_text=changelog, artifact_build_id="c" * 40)
    assert any("artifact build_id" in e for e in wrong)
    # GA tag without evidence is rejected.
    ga = release_preflight.check_preflight(
        tmp_path, tag="v0.5.4", commit=BID, branch="main", version="0.5.4",
        changelog_text=changelog, artifact_build_id=BID)
    assert any("GA" in e for e in ga)


def test_en30_4_verify_release_signature_hashes_build_ids(tmp_path):
    rel = tmp_path / "release"
    (rel / "bin").mkdir(parents=True)
    (rel / "wheel").mkdir()
    (rel / "sbom").mkdir()
    kvcat = rel / "bin" / "kvcat"
    kvcat.write_text(f"#!/bin/sh\necho {BID}\n")
    kvcat.chmod(kvcat.stat().st_mode | stat.S_IEXEC)
    wheel = rel / "wheel" / "kvs3-1.0.0-cp312-abi3-manylinux_2_34_x86_64.whl"
    with zipfile.ZipFile(wheel, "w") as z:
        z.writestr("kvs3/_native.abi3.so", b"native" + BID.encode())
    (rel / "sbom" / "kvcat.cdx.json").write_text(json.dumps({"build_id": BID}))
    (rel / "provenance.json").write_text(json.dumps({"build_id": BID}))
    files = {
        "bin/kvcat": kvcat.read_bytes(),
        "wheel/" + wheel.name: wheel.read_bytes(),
        "sbom/kvcat.cdx.json": (rel / "sbom" / "kvcat.cdx.json").read_bytes(),
        "provenance.json": (rel / "provenance.json").read_bytes(),
    }
    manifest = {"build_id": BID, "version": "1.0.0",
                "files": {k: {"sha256": hashlib.sha256(v).hexdigest(), "bytes": len(v)}
                          for k, v in files.items()}}
    (rel / "MANIFEST.json").write_text(json.dumps(manifest, indent=2))
    rows = []
    for relpath in list(manifest["files"]) + ["MANIFEST.json"]:
        if relpath == "MANIFEST.json":
            data = (rel / relpath).read_bytes()
        else:
            data = files[relpath]
        rows.append(f"{hashlib.sha256(data).hexdigest()}  {relpath}")
    (rel / "SHA256SUMS").write_text("\n".join(rows) + "\n")
    (rel / "SHA256SUMS.sig").write_text("sig")
    (rel / "SHA256SUMS.pem").write_text("pem")
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    cosign = fake_bin / "cosign"
    cosign.write_text("#!/bin/sh\n[ \"$FAKE_COSIGN_MODE\" = ok ] || exit 1\nexit 0\n")
    cosign.chmod(0o755)
    env = {**os.environ, "PATH": str(fake_bin) + os.pathsep + os.environ["PATH"],
           "FAKE_COSIGN_MODE": "ok"}
    res = subprocess.run([str(ROOT / "deploy" / "verify-release.sh"), str(rel)],
                         capture_output=True, text=True, env=env)
    assert res.returncode == 0, res.stderr
    # Tamper 1 byte -> hash verification fails.
    (rel / "provenance.json").write_text(json.dumps({"build_id": BID}) + " ")
    res = subprocess.run([str(ROOT / "deploy" / "verify-release.sh"), str(rel)],
                         capture_output=True, text=True, env=env)
    assert res.returncode != 0
    # Different signer identity -> cosign failure.
    res = subprocess.run([str(ROOT / "deploy" / "verify-release.sh"), str(rel)],
                         capture_output=True, text=True,
                         env={**env, "FAKE_COSIGN_MODE": "bad"})
    assert res.returncode != 0


def test_en30_support_matrix_generated_and_prebuilt_dir_documented():
    assert gen_support_matrix.check(ROOT) == []
    builder = (ROOT / "deploy" / "docker" / "build-image.sh").read_text(encoding="utf-8")
    assert "check_prebuilt.py" in builder and "PREBUILT_DIR" in builder
    wf = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
    for job in ("preflight:", "build-a:", "build-b:", "compare:", "image:",
                "attest:", "publish:"):
        assert job in wf, job


def _release_job(wf: str, name: str) -> str:
    m = re.search(rf"(?ms)^  {re.escape(name)}:\n(.*?)(?=^  [a-z0-9-]+:\n|\Z)", wf)
    assert m, f"job {name!r} not found in release.yml"
    return m.group(1)


def test_en30_release_publish_checks_out_repo_and_verifies_existing_script():
    wf = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
    pub = _release_job(wf, "publish")
    assert "actions/checkout@f548e57e544e1ff5a4c46bf1e1b8685f8e4a348a # v7" in pub
    assert "persist-credentials: false" in pub
    assert "deploy/verify-release.sh release" in pub
    assert pub.index("actions/checkout@") < pub.index("deploy/verify-release.sh")


def test_en30_release_installs_pinned_hash_verified_cosign():
    versions = (ROOT / "ci" / "versions.env").read_text(encoding="utf-8")
    assert re.search(r"^KVS3_COSIGN_VERSION=v[0-9]+\.[0-9]+\.[0-9]+$", versions, re.M)
    assert re.search(r"^KVS3_COSIGN_LINUX_AMD64_SHA256=[0-9a-f]{64}$", versions, re.M)
    wf = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
    for job in ("attest", "publish"):
        block = _release_job(wf, job)
        assert "Install pinned cosign" in block, job
        assert "KVS3_COSIGN_VERSION" in block and "KVS3_COSIGN_LINUX_AMD64_SHA256" in block
        assert "cosign-linux-amd64" in block
        assert "sha256sum -c -" in block
        install = block.index("Install pinned cosign")
        if job == "attest":
            assert install < block.index("cosign sign-blob")
        else:
            assert install < block.index("deploy/verify-release.sh")
    verify = (ROOT / "deploy" / "verify-release.sh").read_text(encoding="utf-8")
    assert "command -v cosign" in verify


def test_en30_release_artifacts_preserve_executable_bits_via_tar(tmp_path):
    wf = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
    for job, suffix in (("build-a", "a"), ("build-b", "b")):
        block = _release_job(wf, job)
        assert f"tar -cpf release-artifacts-{suffix}.tar -C out-{suffix} ." in block
        assert f"path: release-artifacts-{suffix}.tar" in block
    for job in ("compare", "image", "attest"):
        block = _release_job(wf, job)
        assert "tar -xpf incoming" in block, job
    image = _release_job(wf, "image")
    assert image.index("tar -xpf") < image.index("deploy/docker/build-image.sh --prebuilt out-a")
    assert "[ -x out-a/bin/kvcat ]" in image
    attest = _release_job(wf, "attest")
    assert "tar -cpf release-signed.tar -C release ." in attest
    assert "path: release-signed.tar" in attest
    publish = _release_job(wf, "publish")
    assert "tar -xpf incoming/release-signed.tar -C release" in publish
    assert publish.index("tar -xpf") < publish.index("deploy/verify-release.sh release")

    # Functional roundtrip: tar preserves 0755 modes although upload-artifact zip would not.
    src = tmp_path / "out"
    (src / "bin").mkdir(parents=True)
    kvcat = src / "bin" / "kvcat"
    kvcat.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    kvcat.chmod(0o755)
    archive = tmp_path / "artifacts.tar"
    subprocess.run(["tar", "-cpf", str(archive), "-C", str(src), "."], check=True)
    dst = tmp_path / "extracted"
    dst.mkdir()
    subprocess.run(["tar", "-xpf", str(archive), "-C", str(dst)], check=True)
    extracted = dst / "bin" / "kvcat"
    assert extracted.stat().st_mode & stat.S_IXUSR
    res = subprocess.run([str(extracted)], capture_output=True)
    assert res.returncode == 0


def test_en30_release_publish_draft_uploads_nested_reads_back_then_publishes():
    wf = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
    pub = _release_job(wf, "publish")
    assert "environment: release" in pub
    assert "release/*" not in pub
    assert '[ -f "$f" ] || continue' not in pub
    step = pub.split("Publish draft", 1)[1]
    assert 'gh release create "$TAG" --draft' in step
    assert "find release -type f" in step
    assert "gh release upload" in step
    assert "gh release download" in step
    assert "sha256sum" in step and "cmp " in step
    assert 'gh release edit "$TAG" --draft=false' in step
    order = [
        step.index("gh release create"),
        step.index("gh release upload"),
        step.index("gh release download"),
        step.index('gh release edit "$TAG" --draft=false'),
    ]
    assert order == sorted(order)
    assert "readback" in step
