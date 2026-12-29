#!/usr/bin/env bash
# Third-party release verification (EN-30): signature -> hashes -> build ids -> SBOM/provenance.
set -euo pipefail
dir="${1:-}"
[ -n "$dir" ] || { echo "usage: verify-release.sh <release-dir>" >&2; exit 2; }
[ -d "$dir" ] || { echo "verify-release: not a directory: $dir" >&2; exit 2; }
cd "$dir"
fail() { echo "verify-release: $*" >&2; exit 1; }
for f in MANIFEST.json SHA256SUMS SHA256SUMS.sig SHA256SUMS.pem bin/kvcat provenance.json; do
  [ -f "$f" ] || fail "missing $f"
done
command -v cosign >/dev/null 2>&1 || fail "cosign is required to verify release signatures"
identity="${COSIGN_IDENTITY_REGEXP:-^https://github\\.com/ipconfiger/pkvrfs/\\.github/workflows/release\\.yml@refs/tags/}"
issuer="${COSIGN_OIDC_ISSUER:-https://token.actions.githubusercontent.com}"
cosign verify-blob --signature SHA256SUMS.sig --certificate SHA256SUMS.pem \
  --certificate-identity-regexp "$identity" --certificate-oidc-issuer "$issuer" SHA256SUMS >/dev/null \
  || fail "signature identity verification failed"
sha256sum -c SHA256SUMS >/dev/null || fail "SHA256SUMS verification failed"
python3 - <<'PY'
import hashlib, json, sys, zipfile
from pathlib import Path
root = Path(".")
manifest = json.loads((root / "MANIFEST.json").read_text(encoding="utf-8"))
build_id = manifest.get("build_id")
version = manifest.get("version")
if not build_id:
    print("verify-release: MANIFEST missing build_id", file=sys.stderr); sys.exit(1)
for rel, meta in (manifest.get("files") or {}).items():
    p = root / rel
    if not p.is_file():
        print(f"verify-release: missing manifest file {rel}", file=sys.stderr); sys.exit(1)
    data = p.read_bytes()
    if len(data) != int(meta.get("bytes", len(data))) or hashlib.sha256(data).hexdigest() != meta.get("sha256"):
        print(f"verify-release: manifest hash/size mismatch for {rel}", file=sys.stderr); sys.exit(1)
wheels = list((root / "wheel").glob("kvs3-*.whl")) if (root / "wheel").is_dir() else []
if len(wheels) != 1:
    print(f"verify-release: expected one wheel, found {len(wheels)}", file=sys.stderr); sys.exit(1)
with zipfile.ZipFile(wheels[0]) as zf:
    native = zf.read("kvs3/_native.abi3.so")
if build_id.encode() not in native:
    print("verify-release: wheel native build id mismatch", file=sys.stderr); sys.exit(1)
sboms = list((root / "sbom").glob("*.json")) if (root / "sbom").is_dir() else []
if not sboms:
    print("verify-release: missing SBOM files", file=sys.stderr); sys.exit(1)
for s in sboms:
    if build_id not in s.read_text(encoding="utf-8"):
        print(f"verify-release: SBOM {s.name} lacks build id", file=sys.stderr); sys.exit(1)
prov = json.loads((root / "provenance.json").read_text(encoding="utf-8"))
if prov.get("build_id") != build_id:
    print("verify-release: provenance build_id mismatch", file=sys.stderr); sys.exit(1)
Path("/tmp/kvs3-verify-build-id").write_text(build_id)
PY
got="$(./bin/kvcat --build-id)"
expected="$(cat /tmp/kvs3-verify-build-id)"
[ "$got" = "$expected" ] || fail "kvcat build id $got != $expected"
rm -f /tmp/kvs3-verify-build-id
echo "verify-release: ok (build_id=$expected)"
