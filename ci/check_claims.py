#!/usr/bin/env python3
"""Proof claims registry and documentation claim checker (EN-10 / GP-11).

Validates `proof/claims.toml` and scans README.md, docs/**/*.md and
deploy/**/*.md for performance numbers or verification statements that are not
marked with `<!-- claim:<id> -->` or `<!-- no-claim: <reason> -->`.

Configuration-reference tables are exempt (path list below, reviewed with the
script).  The checker is offline and never contacts the network.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import sys
import tomllib
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]

# Whole-file exemptions are intentionally empty: configuration-reference tables
# are exempt only inside generated marker blocks (see GENERATED_BLOCKS), so
# hand-written numbers/claims in the same file are still scanned.
EXEMPT_PATHS: set[str] = set()

# Generated blocks skipped by the docs scanner: file -> list of (begin, end).
GENERATED_BLOCKS: dict[str, tuple[tuple[str, str], ...]] = {
    "docs/config-reference.md": (
        ("<!-- BEGIN CONFIG SCHEMA -->", "<!-- END CONFIG SCHEMA -->"),
        ("<!-- BEGIN FEATURES -->", "<!-- END FEATURES -->"),
    ),
}

# Minimum meaningful no-claim reason length and generic boilerplate denylist.
MIN_NOCLAIM_REASON = 6
GENERIC_NOCLAIM_REASONS = {
    "非性能结论",
    "非性能/证明声明",
    "非证明声明",
    "配置说明",
    "历史说明",
    "ok",
    "n/a",
    "tbd",
}
# Blanket completion/verification statements are not excused by no-claim.
COMPLETION_CLAIM_RE = re.compile(
    r"(implemented and checked|checked by local gates|all .*implemented|已完成|全部完成|全部实现|验收通过|verified complete)",
    re.IGNORECASE,
)

ALLOWED_GATES = {
    *[f"GP-{i:02d}" for i in range(1, 12)],
    *[f"GN-{i:02d}" for i in range(1, 12)],
    "GW-01",
    "GW-02",
    *[f"GR-{i:02d}" for i in range(1, 5)],
}

# unit -> (dimension, scale to canonical dimension unit).  Decimal and binary
# units have distinct dimensions so GiB never silently equals GB.
UNITS: dict[str, tuple[str, float]] = {
    "GB/s": ("rate_dec", 1e9),
    "TB/s": ("rate_dec", 1e12),
    "MB/s": ("rate_dec", 1e6),
    "GiB/s": ("rate_bin", float(2**30)),
    "MiB/s": ("rate_bin", float(2**20)),
    "Gbps": ("rate_bits", 1e9),
    "Mbps": ("rate_bits", 1e6),
    "ms": ("time", 1e-3),
    "µs": ("time", 1e-6),
    "us": ("time", 1e-6),
    "ns": ("time", 1e-9),
    "s": ("time", 1.0),
    "倍": ("ratio", 1.0),
    "x": ("ratio", 1.0),
    "%": ("percent", 1.0),
    "percent": ("percent", 1.0),
    "CPU·s/GB": ("cost", 1.0),
    "B/token": ("bytes_per_token", 1.0),
    "ratio": ("ratio", 1.0),
}

_UNIT_ALT = "|".join(re.escape(u) for u in sorted(UNITS, key=len, reverse=True))
NUM_RE = re.compile(
    rf"(?<![A-Za-z0-9_.])(\d+(?:\.\d+)?)\s*({_UNIT_ALT})(?![A-Za-z0-9_])"
)
CLAIM_WORD_RE = re.compile(r"(实测|已验证|tested|verified|benchmark|benchmarked)", re.IGNORECASE)
CLAIM_MARK_RE = re.compile(r"<!--\s*claim\s*:\s*([A-Za-z0-9_.-]+)\s*-->")
NOCLAIM_MARK_RE = re.compile(r"<!--\s*no-claim\s*:\s*(.+?)\s*-->")
CLAIMS_FIELDS = ("id", "metric", "op", "value", "unit", "gate", "status")


def convert(value: float, from_unit: str, to_unit: str) -> float | None:
    a = UNITS.get(from_unit)
    b = UNITS.get(to_unit)
    if a is None or b is None:
        return None
    if a[0] != b[0]:
        return None
    if from_unit == to_unit:
        return value
    return value * a[1] / b[1]


def _satisfies(actual: float, op: str, limit: float) -> bool:
    if op == ">=":
        return actual >= limit
    if op == "<=":
        return actual <= limit
    if op == ">":
        return actual > limit
    if op == "<":
        return actual < limit
    if op == "==":
        return actual == limit
    return False


def _parse_day(value: Any) -> dt.date | None:
    if not isinstance(value, str) or not value.strip():
        return None
    text = value.strip()
    try:
        return dt.datetime.fromisoformat(text.replace("Z", "+00:00")).date()
    except ValueError:
        try:
            return dt.date.fromisoformat(text[:10])
        except ValueError:
            return None


def _evidence_value(doc: dict[str, Any], metric: str) -> float | int | None:
    for key in ("metrics", "measured", "results"):
        container = doc.get(key)
        if isinstance(container, dict) and metric in container:
            val = container[metric]
            if isinstance(val, (int, float)) and not isinstance(val, bool):
                return val
    val = doc.get(metric, doc.get("value"))
    if isinstance(val, (int, float)) and not isinstance(val, bool):
        return val
    return None


def validate_claims(
    doc: dict[str, Any], root: Path, today: dt.date
) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    warnings: list[str] = []
    entries = doc.get("claim")
    if not isinstance(entries, list):
        return ["claims: [[claim]] 数组缺失"], warnings
    seen: set[str] = set()
    for i, c in enumerate(entries):
        if not isinstance(c, dict):
            errors.append(f"claim[{i}]: 不是表")
            continue
        missing = [k for k in CLAIMS_FIELDS if k not in c]
        if missing:
            errors.append(f"claim[{i}]: 缺少字段 {missing}")
            continue
        cid = str(c.get("id", ""))
        if not cid or cid in seen:
            errors.append(f"claim[{i}]: id 为空或重复 ({cid!r})")
        seen.add(cid)
        if c.get("gate") not in ALLOWED_GATES:
            errors.append(f"claim {cid}: gate {c.get('gate')!r} 不在门禁编号集合内")
        if c.get("unit") not in UNITS:
            errors.append(f"claim {cid}: unit {c.get('unit')!r} 不在固定单位表内")
        if c.get("op") not in (">=", "<=", ">", "<", "=="):
            errors.append(f"claim {cid}: 不支持的 op {c.get('op')!r}")
        if not isinstance(c.get("value"), (int, float)) or isinstance(c.get("value"), bool):
            errors.append(f"claim {cid}: value 必须是数字")
        status = c.get("status")
        if status not in ("target", "proven"):
            errors.append(f"claim {cid}: status 必须是 target 或 proven")
            continue
        max_age = c.get("max_age_days", 90)
        if not isinstance(max_age, int) or max_age <= 0 or max_age > 3650:
            errors.append(f"claim {cid}: max_age_days 非法 {max_age!r}")
            max_age = 90
        if status == "target":
            continue
        # proven requirements
        evidence_rel = c.get("evidence") or ""
        if not isinstance(evidence_rel, str) or not evidence_rel.strip():
            errors.append(f"claim {cid}: proven 缺证据文件")
            continue
        evidence_path = (root / evidence_rel).resolve()
        if not evidence_path.is_file():
            errors.append(f"claim {cid}: 证据文件不存在 {evidence_rel}")
            continue
        try:
            ev = json.loads(evidence_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"claim {cid}: 证据无法解析 {evidence_rel}: {exc}")
            continue
        if not isinstance(ev, dict) or ev.get("valid") is not True:
            errors.append(f"claim {cid}: 证据 valid != true ({evidence_rel})")
        build_id = c.get("build_id") or ""
        if not build_id:
            errors.append(f"claim {cid}: proven 缺 build_id")
        elif ev.get("build_id") != build_id:
            errors.append(
                f"claim {cid}: build_id 不符 claim={build_id!r} evidence={ev.get('build_id')!r}"
            )
        actual = _evidence_value(ev, str(c.get("metric", "")))
        if actual is None:
            errors.append(f"claim {cid}: 证据缺少指标 {c.get('metric')!r}")
        elif not _satisfies(actual, str(c.get("op")), float(c.get("value"))):
            errors.append(
                f"claim {cid}: 指标 {actual} 不满足 {c.get('op')} {c.get('value')} {c.get('unit')}"
            )
        measured_day = _parse_day(c.get("measured_at") or ev.get("measured_at"))
        if measured_day is None:
            errors.append(f"claim {cid}: measured_at 缺失或非法")
        else:
            age = (today - measured_day).days
            if age > max_age:
                errors.append(f"claim {cid}: 证据过期 ({age} 天 > {max_age} 天)")
            elif age > max_age - 14:
                warnings.append(
                    f"claim {cid}: 证据将在 {max_age - age} 天内到期"
                )
    return errors, warnings


def _doc_files(root: Path, explicit: list[str] | None = None) -> list[Path]:
    if explicit:
        return [root / p if not Path(p).is_absolute() else Path(p) for p in explicit]
    files: list[Path] = []
    readme = root / "README.md"
    if readme.is_file():
        files.append(readme)
    for base in (root / "docs", root / "deploy"):
        if base.is_dir():
            files.extend(sorted(base.rglob("*.md")))
    return files


def check_docs(
    doc: dict[str, Any], root: Path, files: list[Path] | None = None
) -> list[str]:
    errors: list[str] = []
    claims: dict[str, dict[str, Any]] = {}
    for c in doc.get("claim", []) if isinstance(doc.get("claim"), list) else []:
        if isinstance(c, dict) and isinstance(c.get("id"), str):
            claims[c["id"]] = c
    for path in files or _doc_files(root):
        try:
            rel = path.resolve().relative_to(root.resolve()).as_posix()
        except ValueError:
            rel = path.as_posix()
        if rel in EXEMPT_PATHS:
            continue
        try:
            lines = path.read_text(encoding="utf-8").splitlines()
        except OSError as exc:
            errors.append(f"{rel}: 无法读取: {exc}")
            continue
        blocks = GENERATED_BLOCKS.get(rel, ())
        in_generated = False
        in_fence = False
        for lineno, line in enumerate(lines, 1):
            stripped_line = line.strip()
            if any(stripped_line == begin for begin, _ in blocks):
                in_generated = True
                continue
            if any(stripped_line == end for _, end in blocks):
                in_generated = False
                continue
            if in_generated:
                continue
            if stripped_line.startswith("```"):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            nums = [(float(m.group(1)), m.group(2)) for m in NUM_RE.finditer(line)]
            words = CLAIM_WORD_RE.search(line)
            if not nums and not words:
                continue
            claim_ids = CLAIM_MARK_RE.findall(line)
            no_claim = NOCLAIM_MARK_RE.search(line)
            if not claim_ids:
                if no_claim:
                    reason = no_claim.group(1).strip()
                    if len(reason) < MIN_NOCLAIM_REASON:
                        errors.append(
                            f"{rel}:{lineno}: no-claim 理由过短（至少 {MIN_NOCLAIM_REASON} 字符）: {reason!r}"
                        )
                    elif reason in GENERIC_NOCLAIM_REASONS:
                        errors.append(
                            f"{rel}:{lineno}: no-claim 理由过于笼统，请说明具体依据: {reason!r}"
                        )
                    elif COMPLETION_CLAIM_RE.search(line):
                        errors.append(
                            f"{rel}:{lineno}: 完成/验收类陈述不能用 no-claim 豁免: {line.strip()[:100]}"
                        )
                    continue
                errors.append(
                    f"{rel}:{lineno}: 未登记的性能数字/验证陈述（需 claim 或 no-claim）: "
                    f"{line.strip()[:100]}"
                )
                continue
            for cid in claim_ids:
                c = claims.get(cid)
                if c is None:
                    errors.append(f"{rel}:{lineno}: 未知 claim id {cid!r}")
                    continue
                if c.get("status") == "target" and "目标" not in line:
                    errors.append(
                        f"{rel}:{lineno}: claim {cid} 状态为 target，文档必须写成“目标”"
                    )
                if nums:
                    unit = str(c.get("unit"))
                    want = float(c.get("value", 0.0))
                    matched = False
                    for val, u in nums:
                        conv = convert(val, u, unit)
                        if conv is None:
                            continue
                        if abs(conv - want) <= max(1e-9, abs(want) * 1e-6):
                            matched = True
                            break
                    if not matched:
                        rendered = ", ".join(f"{v} {u}" for v, u in nums)
                        errors.append(
                            f"{rel}:{lineno}: claim {cid} 数值不符: 文档 [{rendered}] "
                            f"vs 登记 {want} {unit}"
                        )
    return errors


def load_claims(path: Path) -> dict[str, Any]:
    return tomllib.loads(path.read_text(encoding="utf-8"))


def run(root: Path, today: dt.date, claims_path: Path | None = None,
        doc_paths: list[str] | None = None) -> tuple[list[str], list[str]]:
    claims_path = claims_path or root / "proof" / "claims.toml"
    try:
        doc = load_claims(claims_path)
    except (OSError, tomllib.TOMLDecodeError) as exc:
        return [f"claims: {exc}"], []
    errors, warnings = validate_claims(doc, root, today)
    files = _doc_files(root, doc_paths)
    errors.extend(check_docs(doc, root, files))
    return errors, warnings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="check_claims")
    parser.add_argument("--root", default=str(ROOT))
    parser.add_argument("--claims", default=None)
    parser.add_argument("--today", default=None)
    parser.add_argument("docs", nargs="*")
    args = parser.parse_args(argv)
    root = Path(args.root).resolve()
    today = dt.date.fromisoformat(args.today) if args.today else dt.date.today()
    claims_path = Path(args.claims) if args.claims else None
    errors, warnings = run(root, today, claims_path, args.docs or None)
    for w in warnings:
        print(f"warning: {w}", file=sys.stderr)
    for e in errors:
        print(e, file=sys.stderr)
    if errors:
        print(f"check_claims: {len(errors)} error(s)", file=sys.stderr)
        return 1
    print("check_claims: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
