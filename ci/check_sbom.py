#!/usr/bin/env python3
"""CycloneDX SBOM generation/verification helpers (EN-15).

`--check SBOM METADATA` compares component names/versions against
`cargo metadata --locked` output and requires build id metadata.  `--generate`
emits a minimal deterministic CycloneDX JSON from cargo metadata (kvcat/mocks3/
wheel); image SBOMs are produced by the image scanner.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path


def cargo_components(metadata: dict, package_name: str, target: str = "x86_64-unknown-linux-gnu") -> set[tuple[str, str]]:
    packages = {p["id"]: p for p in metadata.get("packages", [])}
    resolve = metadata.get("resolve") or {}
    nodes = {n["id"]: n for n in resolve.get("nodes", [])}
    roots = [pid for pid, p in packages.items() if p.get("name") == package_name]
    if not roots:
        return set()
    root = roots[0]
    out: dict[str, tuple[str, str]] = {}
    stack = [root]
    while stack:
        pid = stack.pop()
        p = packages.get(pid)
        if not p:
            continue
        out[pid] = (str(p.get("name")), str(p.get("version")))
        for dep in nodes.get(pid, {}).get("deps", []) or []:
            did = dep.get("pkg") if isinstance(dep, dict) else dep
            if did not in out:
                stack.append(did)
    return set(out.values())


def sbom_components(sbom: dict) -> set[tuple[str, str]]:
    out = set()
    for comp in sbom.get("components", []) or []:
        if isinstance(comp, dict):
            out.add((str(comp.get("name")), str(comp.get("version"))))
    return out


def generate(metadata: dict, package_name: str, build_id: str) -> dict:
    comps = sorted(cargo_components(metadata, package_name))
    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "component": {"name": package_name, "type": "application"},
            "properties": [{"name": "kvs3:build_id", "value": build_id}],
        },
        "components": [
            {"type": "library", "name": name, "version": version}
            for name, version in comps
        ],
    }


def check_sbom(sbom: dict, metadata: dict, package_name: str,
               expected_build_id: str | None = None) -> list[str]:
    errors: list[str] = []
    want = cargo_components(metadata, package_name)
    got = sbom_components(sbom)
    missing = sorted(want - got)
    extra = sorted(got - want)
    if missing:
        errors.append(f"SBOM missing components: {missing[:8]}")
    if extra:
        errors.append(f"SBOM has extra components: {extra[:8]}")
    props = ((sbom.get("metadata") or {}).get("properties")) or []
    build = None
    for prop in props:
        if isinstance(prop, dict) and prop.get("name") == "kvs3:build_id":
            build = prop.get("value")
    if not build:
        errors.append("SBOM metadata missing kvs3:build_id")
    elif expected_build_id is not None and build != expected_build_id:
        errors.append(f"SBOM build_id {build!r} != expected {expected_build_id!r}")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="check_sbom")
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("check")
    c.add_argument("sbom")
    c.add_argument("metadata")
    c.add_argument("--package", required=True)
    c.add_argument("--build-id", default=None)
    g = sub.add_parser("generate")
    g.add_argument("metadata")
    g.add_argument("--package", required=True)
    g.add_argument("--build-id", required=True)
    g.add_argument("--out", default="-")
    args = p.parse_args(argv)
    metadata = json.loads(Path(args.metadata).read_text(encoding="utf-8"))
    if args.cmd == "generate":
        doc = generate(metadata, args.package, args.build_id)
        text = json.dumps(doc, indent=2, sort_keys=True)
        if args.out == "-":
            print(text)
        else:
            Path(args.out).write_text(text + "\n", encoding="utf-8")
        return 0
    sbom = json.loads(Path(args.sbom).read_text(encoding="utf-8"))
    errors = check_sbom(sbom, metadata, args.package, args.build_id)
    for e in errors:
        print(e, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
