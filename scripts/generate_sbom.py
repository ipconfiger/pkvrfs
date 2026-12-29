#!/usr/bin/env python3
"""Generate CycloneDX SBOMs for release components (EN-15/EN-30).

Reads cargo metadata JSON and writes kvcat/mocks3/wheel SBOMs deterministically.
Image-layer SBOMs are produced by the image scanner.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "ci"))
import check_sbom  # noqa: E402

COMPONENTS = {
    "kvcat": "kvs3-kvcat",
    "mocks3": "kvs3-mocks3",
    "wheel": "kvs3-engine",
}


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="generate_sbom")
    p.add_argument("--metadata", required=True)
    p.add_argument("--build-id", required=True)
    p.add_argument("--out-dir", required=True)
    p.add_argument("--components", default="kvcat,mocks3,wheel")
    args = p.parse_args(argv)
    metadata = json.loads(Path(args.metadata).read_text(encoding="utf-8"))
    out = Path(args.out_dir)
    out.mkdir(parents=True, exist_ok=True)
    for name in [c.strip() for c in args.components.split(",") if c.strip()]:
        if name not in COMPONENTS:
            print(f"generate_sbom: unknown component {name}", file=sys.stderr)
            return 2
        pkg = COMPONENTS[name]
        doc = check_sbom.generate(metadata, pkg, args.build_id)
        comps = check_sbom.cargo_components(metadata, pkg)
        if not comps:
            print(f"generate_sbom: package {pkg} absent in cargo metadata", file=sys.stderr)
            return 1
        path = out / f"{name}.cdx.json"
        path.write_text(json.dumps(doc, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(f"generate_sbom: wrote {path} ({len(comps)} components)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
