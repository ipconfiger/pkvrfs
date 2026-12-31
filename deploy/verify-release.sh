#!/usr/bin/env bash
# Third-party release verification (EN-30): signature -> hashes -> build ids -> SBOM/provenance subjects.
set -euo pipefail
dir="${1:-}"
[ -n "$dir" ] || { echo "usage: verify-release.sh <release-dir>" >&2; exit 2; }
[ -d "$dir" ] || { echo "verify-release: not a directory: $dir" >&2; exit 2; }
cd "$dir"
fail() { echo "verify-release: $*" >&2; exit 1; }
for f in MANIFEST.json SHA256SUMS SHA256SUMS.sig SHA256SUMS.pem \
         IMAGE_DIGEST IMAGE_DIGEST.sig IMAGE_DIGEST.pem bin/kvcat provenance.json; do
  [ -f "$f" ] || fail "missing $f"
done
command -v cosign >/dev/null 2>&1 || fail "cosign is required to verify release signatures"
identity="${COSIGN_IDENTITY_REGEXP:-^https://github\\.com/ipconfiger/pkvrfs/\\.github/workflows/release\\.yml@refs/tags/}"
issuer="${COSIGN_OIDC_ISSUER:-https://token.actions.githubusercontent.com}"
verify_signed_blob() {
  local sig="$1" cert="$2" blob="$3"
  cosign verify-blob --signature "$sig" --certificate "$cert" \
    --certificate-identity-regexp "$identity" --certificate-oidc-issuer "$issuer" "$blob" >/dev/null \
    || fail "signature identity verification failed for $blob"
}
verify_signed_blob SHA256SUMS.sig SHA256SUMS.pem SHA256SUMS
verify_signed_blob IMAGE_DIGEST.sig IMAGE_DIGEST.pem IMAGE_DIGEST
sha256sum -c SHA256SUMS >/dev/null || fail "SHA256SUMS verification failed"
expected="$(python3 - <<'PY'
import hashlib, json, re, sys, zipfile
from pathlib import Path
root = Path(".")
fail = lambda msg: sys.exit(f"verify-release: {msg}")
manifest = json.loads((root / "MANIFEST.json").read_text(encoding="utf-8"))
build_id = manifest.get("build_id")
if not build_id or not isinstance(build_id, str) or not re.fullmatch(r"[0-9a-f]{40}", build_id):
    fail("MANIFEST missing valid 40-hex build_id")
if not isinstance(manifest.get("epoch"), int) or isinstance(manifest.get("epoch"), bool):
    fail("MANIFEST missing integer epoch")
image_digest = manifest.get("image_digest")
if not isinstance(image_digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", image_digest):
    fail("MANIFEST missing valid image_digest")
if (root / "IMAGE_DIGEST").read_text(encoding="utf-8").strip() != image_digest:
    fail("IMAGE_DIGEST does not match MANIFEST image_digest")
files = manifest.get("files") or {}
if not isinstance(files, dict) or not files:
    fail("MANIFEST files table is empty")
hashes = {}
for rel, meta in files.items():
    p = root / rel
    if not p.is_file():
        fail(f"missing manifest file {rel}")
    data = p.read_bytes()
    got = hashlib.sha256(data).hexdigest()
    if len(data) != int(meta.get("bytes", len(data))) or got != meta.get("sha256"):
        fail(f"manifest hash/size mismatch for {rel}")
    hashes[rel] = got
for need in ("bin/kvcat", "bin/mocks3"):
    if need not in hashes:
        fail(f"MANIFEST missing {need}")
wheels = list((root / "wheel").glob("kvs3-*.whl")) if (root / "wheel").is_dir() else []
if len(wheels) != 1:
    fail(f"expected one wheel, found {len(wheels)}")
wheel_rel = wheels[0].relative_to(root).as_posix()
if wheel_rel not in hashes:
    fail(f"MANIFEST missing {wheel_rel}")
with zipfile.ZipFile(wheels[0]) as zf:
    native = zf.read("kvs3/_native.abi3.so")
if build_id.encode() not in native:
    fail("wheel native build id mismatch")
sbom_dir = root / "sbom"
want_sboms = {
    "kvcat.cdx.json": hashes["bin/kvcat"],
    "mocks3.cdx.json": hashes["bin/mocks3"],
    "wheel.cdx.json": hashes[wheel_rel],
}
present = {p.name for p in sbom_dir.glob("*.json")} if sbom_dir.is_dir() else set()
if present != set(want_sboms):
    fail(f"expected SBOMs {sorted(want_sboms)}, found {sorted(present)}")
for name, subject_sha in want_sboms.items():
    raw = (sbom_dir / name).read_text(encoding="utf-8")
    if build_id not in raw:
        fail(f"SBOM {name} lacks build id")
    try:
        doc = json.loads(raw)
    except json.JSONDecodeError as exc:
        fail(f"SBOM {name} is not JSON: {exc}")
    props = ((doc.get("metadata") or {}).get("properties")) or []
    values = {p.get("name"): p.get("value") for p in props if isinstance(p, dict)}
    if values.get("kvs3:build_id") != build_id:
        fail(f"SBOM {name} build_id mismatch")
    if values.get("kvs3:subject_sha256") != subject_sha:
        fail(f"SBOM {name} subject digest mismatch")
prov = json.loads((root / "provenance.json").read_text(encoding="utf-8"))
if prov.get("build_id") != build_id:
    fail("provenance build_id mismatch")
if prov.get("image_digest") != image_digest:
    fail("provenance image_digest mismatch")
subjects = prov.get("subject")
if not isinstance(subjects, list) or not subjects:
    fail("provenance missing subject digests")
seen = {}
for item in subjects:
    if not isinstance(item, dict):
        fail("invalid provenance subject entry")
    name = item.get("name")
    digest = (item.get("digest") or {}).get("sha256")
    if not isinstance(name, str) or not isinstance(digest, str):
        fail("provenance subject entry missing name/sha256")
    p = root / name
    if not p.is_file():
        fail(f"provenance subject file missing: {name}")
    if hashlib.sha256(p.read_bytes()).hexdigest() != digest:
        fail(f"provenance subject digest mismatch for {name}")
    seen[name] = digest
for rel in hashes:
    if seen.get(rel) != hashes[rel]:
        fail(f"provenance missing/mismatched subject for {rel}")
print(build_id)
PY
)"
got="$(./bin/kvcat --build-id)"
[ "$got" = "$expected" ] || fail "kvcat build id $got != $expected"
echo "verify-release: ok (build_id=$expected)"
