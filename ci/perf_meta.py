#!/usr/bin/env python3
"""Collect offline inputs for ci/perf_guard.py from the GitHub API (EN-10).

Writes changed-files, commit statuses, PR labels and the stable git patch-id
of the changed performance-path files.  All GitHub API calls are read-only;
the aggregate gate itself remains offline.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def _run(cmd: list[str], *, input_text: str | None = None) -> str:
    res = subprocess.run(cmd, input=input_text, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"{' '.join(cmd)} failed: {res.stderr.strip()[:400]}")
    return res.stdout


def _gh(*args: str) -> str:
    return _run(["gh", *args])


def collect_changed(repo: str, pr: str) -> list[str]:
    out = _gh("api", "--paginate",
              f"repos/{repo}/pulls/{pr}/files?per_page=100",
              "--jq", ".[].filename")
    seen: list[str] = []
    for line in out.splitlines():
        name = line.strip()
        if name and name not in seen:
            seen.append(name)
    return seen


def collect_labels(repo: str, pr: str) -> list[str]:
    out = _gh("api", f"repos/{repo}/pulls/{pr}",
              "--jq", "[.labels[].name] | join(\",\")")
    return [x.strip() for x in out.strip().split(",") if x.strip()]


def collect_statuses(repo: str, pr: str) -> list[dict]:
    shas = [ln.strip() for ln in _gh(
        "api", "--paginate", f"repos/{repo}/pulls/{pr}/commits?per_page=100",
        "--jq", ".[].sha").splitlines() if ln.strip()]
    statuses: list[dict] = []
    for sha in shas:
        raw = _gh("api", "--paginate", f"repos/{repo}/commits/{sha}/statuses")
        try:
            doc = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if isinstance(doc, list):
            statuses.extend(x for x in doc if isinstance(x, dict))
    return statuses


def compute_patch_id(base_sha: str, head_sha: str, paths: list[str]) -> str:
    if not paths:
        return ""
    diff = _run(["git", "-C", str(ROOT), "diff", f"{base_sha}...{head_sha}", "--", *paths])
    if not diff.strip():
        return ""
    out = _run(["git", "patch-id", "--stable"], input_text=diff)
    first = out.strip().splitlines()
    return first[0].split()[0] if first else ""


def load_paths(path: Path) -> list[str]:
    out = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            out.append(line)
    return out


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="perf_meta")
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("collect")
    c.add_argument("--repo", required=True)
    c.add_argument("--pr", required=True)
    c.add_argument("--base-sha", required=True)
    c.add_argument("--head-sha", required=True)
    c.add_argument("--outdir", required=True)
    c.add_argument("--paths", default=str(ROOT / "ci" / "perf-paths.txt"))
    args = p.parse_args(argv)
    outdir = Path(args.outdir)
    outdir.mkdir(parents=True, exist_ok=True)
    try:
        changed = collect_changed(args.repo, args.pr)
        labels = collect_labels(args.repo, args.pr)
        statuses = collect_statuses(args.repo, args.pr)
        patch_id = compute_patch_id(args.base_sha, args.head_sha, load_paths(Path(args.paths)))
    except RuntimeError as exc:
        print(f"perf_meta: {exc}", file=sys.stderr)
        return 1
    (outdir / "perf-changed.txt").write_text("\n".join(changed) + ("\n" if changed else ""),
                                              encoding="utf-8")
    (outdir / "perf-statuses.json").write_text(json.dumps(statuses, indent=2) + "\n",
                                               encoding="utf-8")
    (outdir / "perf-labels.txt").write_text(",".join(labels), encoding="utf-8")
    (outdir / "perf-patch-id.txt").write_text(patch_id, encoding="utf-8")
    print(f"perf_meta: changed={len(changed)} statuses={len(statuses)} "
          f"labels={len(labels)} patch_id={patch_id[:12] or '-'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
