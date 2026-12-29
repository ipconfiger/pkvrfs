#!/usr/bin/env python3
"""GP-04 feature registry/doc/code consistency check (EN-04)."""
from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path
from typing import Any, Optional

ROOT = Path(__file__).resolve().parents[1]
PY_ROOT = ROOT / "python"
if str(PY_ROOT) not in sys.path:
    sys.path.insert(0, str(PY_ROOT))

from kvs3 import features as features_mod  # noqa: E402

_MARKER_RE = re.compile(
    r"<!--\s*(?:(?:BEGIN|START)[\s:_-]*FEATURES|FEATURES[\s:_-]*(?:BEGIN|START))\s*-->"
    r"(.*?)"
    r"<!--\s*(?:(?:END|STOP)[\s:_-]*FEATURES|FEATURES[\s:_-]*(?:END|STOP))\s*-->",
    re.IGNORECASE | re.DOTALL,
)


def _version_tuple(text: str) -> tuple[int, ...]:
    m = re.match(r"^[Rr]?(\d+)(?:\.(\d+))?", str(text).strip())
    if not m:
        return (999999,)
    return (int(m.group(1)), int(m.group(2) or 0))


def _same_value(a: Any, b: Any) -> bool:
    if isinstance(a, bool) or isinstance(b, bool):
        return type(a) is type(b) and a == b
    return a == b and type(a) is type(b) if isinstance(a, (str, list, dict)) else a == b


def load_registry(path: Path) -> dict:
    with open(path, "rb") as fh:
        return tomllib.load(fh)


def check_registry(data: dict, registry: dict = features_mod.REGISTRY) -> list[str]:
    errors: list[str] = []
    entries = data.get("feature", []) if isinstance(data, dict) else []
    if not isinstance(entries, list):
        return ["registry: feature must be an array of tables"]
    seen: set[str] = set()
    tier_entries: dict[str, dict] = {}
    for entry in entries:
        if not isinstance(entry, dict) or not isinstance(entry.get("name"), str):
            errors.append("registry: feature entry missing name")
            continue
        name = entry["name"]
        if name in seen:
            errors.append(f"registry: duplicate feature {name}")
        seen.add(name)
        if entry.get("side", "tier") == "tier":
            tier_entries[name] = entry
    for name in sorted(set(registry) - set(tier_entries)):
        errors.append(f"registry: missing tier feature {name!r}")
    for name in sorted(set(tier_entries) - set(registry)):
        errors.append(f"registry: unknown tier feature {name!r} (not in features.REGISTRY)")
    for name in sorted(set(tier_entries) & set(registry)):
        entry = tier_entries[name]
        spec = registry[name]
        if entry.get("kind") != spec.kind:
            errors.append(
                f"registry: {name}: kind {entry.get('kind')!r} != features.REGISTRY {spec.kind!r}"
            )
        if not _same_value(entry.get("default"), spec.default):
            errors.append(
                f"registry: {name}: default {entry.get('default')!r} != "
                f"features.REGISTRY {spec.default!r}"
            )
    return errors


def check_kvcat_registry(data: dict, kvcat_path: Path) -> list[str]:
    errors: list[str] = []
    entries = [e for e in data.get("feature", []) if isinstance(e, dict)
               and e.get("side") == "kvcat"]
    try:
        payload = json.loads(kvcat_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return [f"kvcat-registry: {exc}"]
    raw_entries: Any
    if isinstance(payload, dict):
        raw_entries = payload.get("features", payload)
        if isinstance(raw_entries, dict):
            raw_entries = [
                dict(v, name=k) if isinstance(v, dict) else {"name": k}
                for k, v in raw_entries.items()
            ]
    else:
        raw_entries = payload
    if not isinstance(raw_entries, list):
        return ["kvcat-registry: expected list or object of features"]
    kvcat: dict[str, dict] = {}
    for item in raw_entries:
        if isinstance(item, dict) and isinstance(item.get("name"), str):
            kvcat[item["name"]] = item
    listed = {e["name"]: e for e in entries if "name" in e}
    for name in sorted(set(listed) - set(kvcat)):
        errors.append(f"kvcat-registry: missing feature {name!r}")
    for name in sorted(set(kvcat) - set(listed)):
        errors.append(f"kvcat-registry: unknown feature {name!r} not in ci/features.toml")
    for name in sorted(set(listed) & set(kvcat)):
        entry, item = listed[name], kvcat[name]
        if "kind" in item and item["kind"] != entry.get("kind"):
            errors.append(f"kvcat-registry: {name}: kind mismatch")
        if "default" in item and not _same_value(item["default"], entry.get("default")):
            errors.append(f"kvcat-registry: {name}: default mismatch")
    return errors


def extract_markdown(docs_text: str) -> Optional[str]:
    m = _MARKER_RE.search(docs_text)
    if not m:
        return None
    return m.group(1).strip()


def check_docs(docs_path: Path, expected_markdown: Optional[str] = None) -> list[str]:
    markdown = expected_markdown if expected_markdown is not None else features_mod.markdown()
    try:
        text = docs_path.read_text(encoding="utf-8")
    except OSError as exc:
        return [f"docs: cannot read {docs_path}: {exc}"]
    block = extract_markdown(text)
    if block is None:
        return [f"docs: feature table markers not found in {docs_path}"]
    if block != markdown.strip():
        return [f"docs: feature table in {docs_path} differs from features --markdown"]
    return []


def _code_references(name: str, root: Path = ROOT) -> bool:
    if name in features_mod.REGISTRY:
        return True
    pattern = re.compile(rf"\b{re.escape(name)}\b")
    for base in (root / "python" / "kvs3", root / "crates" / "kvs3-engine" / "src"):
        if not base.is_dir():
            continue
        for path in base.rglob("*"):
            if path.suffix not in (".py", ".rs") or path.name == "features.py":
                continue
            try:
                if pattern.search(path.read_text(encoding="utf-8", errors="ignore")):
                    return True
            except OSError:
                continue
    return False


def check_lifecycle(data: dict, root: Path = ROOT) -> list[str]:
    errors: list[str] = []
    current = str(data.get("current", ""))
    if not current:
        errors.append("registry: missing current release")
        return errors
    cur_v = _version_tuple(current)
    entries = data.get("feature", [])
    if not isinstance(entries, list):
        return errors
    for entry in entries:
        if not isinstance(entry, dict) or not isinstance(entry.get("name"), str):
            continue
        name = entry["name"]
        remove_in = str(entry.get("remove_in", "never"))
        if remove_in != "never":
            try:
                expired = _version_tuple(remove_in) <= cur_v
            except ValueError:
                expired = False
            if expired and _code_references(name, root):
                errors.append(
                    f"registry: {name}: remove_in={remove_in} <= current={current} "
                    "but code still references it"
                )
        flip = str(entry.get("flip", ""))
        if flip and _version_tuple(flip) == cur_v:
            old = entry.get("flipped_from", entry.get("default_before"))
            if old is None or _same_value(old, entry.get("default")):
                errors.append(
                    f"registry: {name}: flip equals current={current} but default unchanged"
                )
    return errors


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="check_features")
    parser.add_argument("--registry", default=str(ROOT / "ci" / "features.toml"))
    parser.add_argument("--docs", default=str(ROOT / "docs" / "config-reference.md"))
    parser.add_argument("--kvcat-registry", default=None)
    args = parser.parse_args(argv)
    try:
        data = load_registry(Path(args.registry))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        print(f"registry: {exc}", file=sys.stderr)
        return 1
    errors = check_registry(data)
    errors.extend(check_lifecycle(data))
    errors.extend(check_docs(Path(args.docs)))
    if args.kvcat_registry:
        errors.extend(check_kvcat_registry(data, Path(args.kvcat_registry)))
    for err in errors:
        print(err, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
