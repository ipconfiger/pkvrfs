#!/usr/bin/env python3
"""Local documentation link/reference checker (EN-01 / GP-01).

Checks README.md, docs/**/*.md and deploy/**/*.md for:
  * relative Markdown links and reference definitions that point to missing
    local files/directories;
  * explicit `path:line[-line]` references in prose whose path or line number
    does not exist.

External URLs, anchors, absolute system paths and port-like `host:port`
strings are ignored.  No network access is performed.
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
LINK_RE = re.compile(r"!?\[[^\]\n]*\]\(([^)\n]+)\)")
REF_RE = re.compile(r"^\s*\[[^\]\n]+\]:\s*(\S+)", re.M)
PATH_LINE_RE = re.compile(
    r"(?<![A-Za-z0-9_./:-])"
    r"((?:[A-Za-z0-9_.-]+/)*[A-Za-z0-9_.-]+\.(?:rs|py|sh|md|toml|json|yml|yaml|txt|env|csv|service|conf|ini|cfg))"
    r":(\d+)(?:-(\d+))?"
)
FENCE_RE = re.compile(r"^[ \t]*```.*?^[ \t]*```[^\n]*$", re.M | re.S)
SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")


def _strip_fences(text: str) -> str:
    return FENCE_RE.sub("", text)


def _clean_link(raw: str) -> str:
    target = raw.strip()
    if target.startswith("<") and ">" in target:
        target = target[1:target.index(">")]
    else:
        target = target.split()[0] if target.split() else ""
    target = target.strip("\"'")
    if not target or target.startswith("#"):
        return ""
    if SCHEME_RE.match(target) or target.startswith("//"):
        return ""
    if "#" in target:
        target = target.split("#", 1)[0]
    return unquote(target)


def _exists(base: Path, target: str, root: Path) -> bool:
    if not target:
        return True
    cand = base / target
    if cand.exists():
        return True
    if target.startswith("/"):
        return (root / target.lstrip("/")).exists()
    return False


def check_file(path: Path, root: Path) -> list[str]:
    errors: list[str] = []
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        return [f"{path}: cannot read: {exc}"]
    visible = _strip_fences(text)
    rel_doc = path.relative_to(root) if path.is_relative_to(root) else path

    for m in LINK_RE.finditer(visible):
        target = _clean_link(m.group(1))
        if target and not _exists(path.parent, target, root):
            errors.append(f"{rel_doc}: broken link {m.group(1)!r}")

    for m in REF_RE.finditer(visible):
        target = _clean_link(m.group(1))
        if target and not _exists(path.parent, target, root):
            errors.append(f"{rel_doc}: broken reference link {m.group(1)!r}")

    for m in PATH_LINE_RE.finditer(visible):
        ref_path, start_s, end_s = m.group(1), m.group(2), m.group(3)
        if ref_path.startswith("/"):
            continue
        candidates = [root / ref_path, path.parent / ref_path]
        found = next((p for p in candidates if p.is_file()), None)
        if found is None:
            errors.append(f"{rel_doc}: missing path:line target {m.group(0)}")
            continue
        try:
            line_count = len(found.read_text(encoding="utf-8", errors="ignore").splitlines())
        except OSError as exc:
            errors.append(f"{rel_doc}: cannot read {ref_path}: {exc}")
            continue
        numbers = [int(start_s)]
        if end_s:
            numbers.append(int(end_s))
        for n in numbers:
            if n < 1 or n > line_count:
                errors.append(
                    f"{rel_doc}: {m.group(0)} line {n} out of range "
                    f"({ref_path} has {line_count} lines)"
                )
    return errors


def default_files(root: Path) -> list[Path]:
    files: list[Path] = []
    readme = root / "README.md"
    if readme.is_file():
        files.append(readme)
    for base in (root / "docs", root / "deploy"):
        if base.is_dir():
            files.extend(sorted(base.rglob("*.md")))
    return files


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="check_docs")
    parser.add_argument("--root", default=str(ROOT))
    parser.add_argument("paths", nargs="*", help="optional explicit markdown files")
    args = parser.parse_args(argv)
    root = Path(args.root).resolve()
    files = [Path(p).resolve() for p in args.paths] if args.paths else default_files(root)
    errors: list[str] = []
    for p in files:
        errors.extend(check_file(p, root))
    for e in errors:
        print(e, file=sys.stderr)
    if errors:
        print(f"check_docs: {len(errors)} error(s)", file=sys.stderr)
        return 1
    print(f"check_docs: ok ({len(files)} files)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
