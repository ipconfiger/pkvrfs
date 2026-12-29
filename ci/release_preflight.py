#!/usr/bin/env python3
"""Release preflight checks (EN-30): version/tag, changelog sections, artifacts,
and GA evidence (delegated to ci/ga_report.py)."""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHANGELOG_SECTIONS = [
    ("default-flip", ("默认值翻转", "default flip", "defaults")),
    ("new-switches", ("新开关", "new switches", "new switch")),
    ("format-protocol", ("格式与协议", "格式", "协议变化", "format", "protocol")),
    ("upgrade-order", ("升级次序", "upgrade order", "upgrade")),
    ("rollback-min", ("可回退", "rollback", "最低版本")),
    ("known-issues", ("已知问题", "known issues", "known issue")),
]


def check_changelog(text: str) -> list[str]:
    errors = []
    for label, variants in CHANGELOG_SECTIONS:
        if not any(v.lower() in text.lower() for v in variants):
            errors.append(f"CHANGELOG missing section: {label}")
    return errors


def check_preflight(root: Path, *, tag: str, commit: str, branch: str,
                    version: str, changelog_text: str,
                    artifact_build_id: str, ga_check: bool = True) -> list[str]:
    errors: list[str] = []
    if tag not in (f"v{version}", f"v{version}-rc"):
        errors.append(f"tag {tag!r} != v{version} or v{version}-rc")
    if not (branch == "main" or branch.startswith("release/0.5")):
        errors.append(f"commit branch {branch!r} is not main or release/0.5")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        errors.append(f"commit {commit!r} is not a 40-char commit")
    errors.extend(check_changelog(changelog_text))
    if artifact_build_id != commit:
        errors.append(f"artifact build_id {artifact_build_id!r} != tag commit {commit!r}")
    is_ga = not tag.endswith("-rc")
    if is_ga and ga_check:
        script = root / "ci" / "ga_report.py"
        if not script.is_file():
            errors.append("GA tag requires ci/ga_report.py evidence")
        else:
            res = subprocess.run(
                [sys.executable, str(script), "--root", str(root),
                 "--version", version, "--build-id", commit],
                capture_output=True, text=True,
            )
            if res.returncode != 0:
                errors.append(
                    "GA evidence check failed: " + (res.stderr.strip().splitlines()[-1]
                                                    if res.stderr.strip() else "ga_report failed")
                )
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="release_preflight")
    p.add_argument("--root", default=str(ROOT))
    p.add_argument("--tag", required=True)
    p.add_argument("--commit", required=True)
    p.add_argument("--branch", default="main")
    p.add_argument("--version", required=True)
    p.add_argument("--changelog", default=None)
    p.add_argument("--artifact-manifest", required=True)
    args = p.parse_args(argv)
    root = Path(args.root).resolve()
    changelog_path = Path(args.changelog) if args.changelog else root / "CHANGELOG.md"
    try:
        changelog = changelog_path.read_text(encoding="utf-8")
    except OSError as exc:
        print(f"release_preflight: changelog: {exc}", file=sys.stderr)
        return 1
    try:
        manifest = json.loads(Path(args.artifact_manifest).read_text(encoding="utf-8"))
        artifact_build = str(manifest.get("build_id", ""))
    except (OSError, json.JSONDecodeError) as exc:
        print(f"release_preflight: artifact manifest: {exc}", file=sys.stderr)
        return 1
    errors = check_preflight(root, tag=args.tag, commit=args.commit, branch=args.branch,
                             version=args.version, changelog_text=changelog,
                             artifact_build_id=artifact_build)
    for e in errors:
        print(e, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
