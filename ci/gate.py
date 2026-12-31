#!/usr/bin/env python3
"""Aggregate CI gate for kvs3 (EN-01, design/verification.md §2.3-2.4).

Inputs are deliberately local and offline:
  * the GitHub Actions `needs` JSON (via --needs-env), and
  * JUnit XML reports / nextest listings uploaded by each job.

The gate fails closed on non-success job results, missing/empty reports,
test-manifest drift, failed tests, unauthorized skips, unregistered xfails
and unauthorized Rust #[ignore] cases.  `--self-test` exercises the decision
logic with built-in fake inputs; `--check-config` validates the checked-in
configuration (gate.toml, ci.yml gate.needs, tool versions, manifests).
"""
from __future__ import annotations

import argparse
import copy
import datetime as dt
import json
import os
import re
import sys
import tempfile
import tomllib
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Any, Iterable

ROOT = Path(__file__).resolve().parents[1]
RANK = {"passed": 0, "xfailed": 1, "skipped": 2, "failed": 3}
BAD = {"failure", "error", "flakyFailure", "flakyError", "rerunFailure", "rerunError"}


def _local_tag(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def _short_node(node: str) -> str:
    """Normalize `tests.path.module::test[param]` to `module::test[param]`."""
    node = node.replace("\\", "/")
    if "::" in node:
        head, tail = node.split("::", 1)
        head = head.rsplit("/", 1)[-1]
        if head.endswith(".py"):
            head = head[:-3]
        return f"{head.rsplit('.', 1)[-1]}::{tail}"
    return node.rsplit("/", 1)[-1].removesuffix(".py").rsplit(".", 1)[-1]


def load_cases(xml: Path) -> dict[str, str]:
    """Load JUnit testcases keyed by `classname::name` with worst-case status."""
    out: dict[str, str] = {}
    root = ET.parse(xml).getroot()
    for tc in root.iter():
        if _local_tag(tc.tag) != "testcase":
            continue
        node = f'{tc.get("classname")}::{tc.get("name")}'
        children = {_local_tag(c.tag): c for c in tc}
        if BAD & set(children):
            res = "failed"  # a flaky/re-run failure is still a failure
        elif "skipped" in children:
            sk = children["skipped"]
            res = "xfailed" if (sk.get("type") or "") == "pytest.xfail" else "skipped"
        else:
            res = "passed"
        if node not in out or RANK[res] > RANK[out[node]]:
            out[node] = res
    return out


def _allow_entries(doc: dict[str, Any]) -> list[Any]:
    for key in ("allow", "skip", "entries"):
        val = doc.get(key)
        if isinstance(val, list):
            return val
    return []


def load_allow(path: Path, today: dt.date, errs: list[str]) -> set[str]:
    allow: set[str] = set()
    if not path.is_file():
        errs.append(f"缺跳过白名单 {path.name}")
        return allow
    try:
        doc = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        errs.append(f"跳过白名单无法解析: {exc}")
        return allow
    for i, entry in enumerate(_allow_entries(doc)):
        if not isinstance(entry, dict):
            errs.append(f"skip-allowlist[{i}]: 条目不是表")
            continue
        node = entry.get("node")
        reason = entry.get("reason")
        owner = entry.get("owner")
        expires = entry.get("expires")
        if not all(isinstance(v, str) and v.strip() for v in (node, reason, owner, expires)):
            errs.append(f"skip-allowlist[{i}]: 缺少 node/reason/owner/expires")
            continue
        try:
            exp = dt.date.fromisoformat(expires)
        except ValueError:
            errs.append(f"skip-allowlist: {node}: expires 不是 ISO 日期 ({expires})")
            continue
        if exp < today:
            errs.append(f"skip-allowlist: {node}: 已过期 {expires}")
            continue
        allow.add(node)
    return allow


def _validate_red_archive(entry: dict[str, Any], root: Path) -> list[str]:
    errs: list[str] = []
    rc = str(entry.get("rc", "?"))
    archive = str(entry.get("archive", ""))
    if not archive:
        return [f"red {rc}: 缺 archive 路径"]
    p = root / archive
    if not p.is_file():
        return [f"red {rc}: 缺存档 {archive}"]
    try:
        doc = json.loads(p.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return [f"red {rc}: 存档无法解析 {archive}: {exc}"]
    if not isinstance(doc, dict):
        return [f"red {rc}: 存档不是对象 {archive}"]
    if doc.get("schema") != "kvs3-result/1":
        errs.append(f"red {rc}: 存档 schema 不是 kvs3-result/1")
    if doc.get("valid") is not True:
        errs.append(f"red {rc}: 存档 valid 不是 true")
    bid = str(doc.get("build_id", ""))
    if not re.fullmatch(r"[0-9a-f]{40}", bid):
        errs.append(f"red {rc}: 存档 build_id 不是 40 位提交 ({bid!r})")
    asserts = [a for a in doc.get("asserts", []) if isinstance(a, dict)
               and str(a.get("id")) == rc]
    if not asserts:
        errs.append(f"red {rc}: 存档缺少 id={rc} 的断言")
    elif not any(a.get("pass") is False for a in asserts):
        errs.append(f"red {rc}: 存档断言 pass 不是 false（红证明必须失败）")
    entry_test = str(entry.get("test", ""))
    for a in asserts:
        atest = a.get("test")
        if atest and entry_test and _short_node(str(atest)) != _short_node(entry_test):
            errs.append(f"red {rc}: 存档 test 与登记不一致 ({atest} != {entry_test})")
    return errs


def load_red(path: Path, root: Path | None = None,
             errs: list[str] | None = None) -> list[dict[str, Any]]:
    if not path.is_file():
        return []
    try:
        doc = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        if errs is not None:
            errs.append(f"red 登记表无法解析: {path}")
        return []
    entries = doc.get("red", [])
    if not isinstance(entries, list):
        return []
    out = [e for e in entries if isinstance(e, dict)
           and str(e.get("state", "")).lower() == "red"]
    if root is not None and errs is not None:
        for entry in out:
            errs.extend(_validate_red_archive(entry, root))
    return out


def _is_allowed(node: str, allow: set[str]) -> bool:
    return node in allow or _short_node(node) in allow


def _is_registered_red(node: str, red: list[dict[str, Any]]) -> bool:
    short = _short_node(node)
    for entry in red:
        test = str(entry.get("test", ""))
        if not test:
            continue
        if node == test or short == _short_node(test):
            return True
    return False


def rust_ignored(listing: Path) -> set[str]:
    """Read `cargo nextest list --message-format json` ignored testcases."""
    doc = json.loads(listing.read_text(encoding="utf-8"))
    suites = doc.get("rust-suites")
    if not isinstance(suites, dict):
        raise ValueError("missing rust-suites object")
    out: set[str] = set()
    for sid, suite in suites.items():
        if not isinstance(suite, dict):
            continue
        cases = suite.get("testcases", {})
        if not isinstance(cases, dict):
            continue
        for name, meta in cases.items():
            if isinstance(meta, dict) and meta.get("ignored"):
                out.add(f"{sid}::{name}")
    return out


def _report_pairs(spec: dict[str, Any], job: str, errs: list[str]) -> list[tuple[str, str]]:
    pairs: list[tuple[str, str]] = []
    for report in spec.get("reports", []) or []:
        if isinstance(report, dict) and report.get("xml") and report.get("manifest"):
            pairs.append((str(report["xml"]), str(report["manifest"])))
        elif isinstance(report, (list, tuple)) and len(report) == 2:
            pairs.append((str(report[0]), str(report[1])))
        else:
            errs.append(f"{job}: 无效 reports 配置 {report!r}")
    return pairs


def parse_workflow_gate_needs(path: Path) -> list[str] | None:
    """Extract the `gate` job's `needs` list from a workflow YAML file."""
    lines = path.read_text(encoding="utf-8").splitlines()
    in_gate = False
    gate_indent = 0
    i = 0
    while i < len(lines):
        raw = lines[i]
        stripped = raw.strip()
        indent = len(raw) - len(raw.lstrip(" "))
        if stripped and not stripped.startswith("#"):
            if not in_gate:
                if re.match(r"^gate:\s*(?:#.*)?$", stripped):
                    in_gate = True
                    gate_indent = indent
                i += 1
                continue
            if indent <= gate_indent:
                break  # next job
            if stripped.startswith("needs:"):
                rest = stripped.split(":", 1)[1].strip()
                if rest.startswith("["):
                    inner = rest.strip("[]")
                    return [x.strip().strip("'\"") for x in inner.split(",") if x.strip()]
                if rest:
                    return [rest.strip("'\"")]
                out: list[str] = []
                i += 1
                while i < len(lines):
                    sub = lines[i]
                    sub_s = sub.strip()
                    sub_indent = len(sub) - len(sub.lstrip(" "))
                    if sub_s.startswith("#") or not sub_s:
                        i += 1
                        continue
                    if sub_indent <= indent:
                        break
                    if sub_s.startswith("- "):
                        out.append(sub_s[2:].strip().strip("'\""))
                    i += 1
                return out
        i += 1
    return None


def check(cfg: dict[str, Any], needs: dict[str, Any], results: Path, root: Path,
          today: dt.date, *, check_workflow: bool = True) -> list[str]:
    errs: list[str] = []
    jobs = cfg.get("jobs", {})
    if not isinstance(jobs, dict):
        return ["gate.toml: jobs 表缺失"]
    if set(jobs) != set(needs):
        errs.append(f"gate.needs 与 gate.toml 不一致: {sorted(set(jobs) ^ set(needs))}")
    if check_workflow:
        wf = root / ".github" / "workflows" / "ci.yml"
        if wf.is_file():
            wf_needs = parse_workflow_gate_needs(wf)
            if wf_needs is None:
                errs.append("ci.yml: 找不到 gate.needs")
            elif set(wf_needs) != set(jobs):
                errs.append(
                    "gate.needs 与 workflow 不一致: "
                    f"{sorted(set(jobs) ^ set(wf_needs))}"
                )
    for j in sorted(jobs):
        entry = needs.get(j)
        r = entry.get("result", "missing") if isinstance(entry, dict) else "missing"
        if r != "success":
            errs.append(f"{j}: {r}")
    allow = load_allow(root / "ci" / "skip-allowlist.toml", today, errs)
    red = load_red(root / "proof" / "red" / "index.toml", root, errs)
    for j in sorted(jobs):
        spec = jobs.get(j) or {}
        if not isinstance(spec, dict):
            errs.append(f"{j}: gate.toml 配置不是表")
            continue
        for xml, manifest in _report_pairs(spec, j, errs):
            p = results / f"result-{j}" / xml
            if not p.is_file():
                errs.append(f"{j}: 缺报告 {xml}")
                continue
            try:
                got = load_cases(p)
            except (OSError, ET.ParseError) as exc:
                errs.append(f"{j}: 报告无法解析 {xml}: {exc}")
                continue
            mp = root / "ci" / "test-manifest" / manifest
            if not mp.is_file():
                errs.append(f"{j}/{xml}: 缺清单 {manifest}")
                continue
            want = set(line.strip() for line in mp.read_text(encoding="utf-8").splitlines()
                       if line.strip())
            if not got:
                errs.append(f"{j}/{xml}: 执行 0 条")
            errs.extend(f"{j}/{xml}: 未执行 {n}" for n in sorted(want - set(got)))
            errs.extend(f"{j}/{xml}: 未登记 {n}" for n in sorted(set(got) - want))
            for n, res in sorted(got.items()):
                if res == "failed":
                    errs.append(f"{j}: failed {n}")
                elif res == "skipped" and not _is_allowed(n, allow):
                    errs.append(f"{j}: skipped {n}")
                elif res == "xfailed" and not _is_registered_red(n, red):
                    errs.append(f"{j}: xfailed {n}")
        for lst in spec.get("rust_listings", []) or []:
            lst = str(lst)
            p = results / f"result-{j}" / lst
            if not p.is_file():
                errs.append(f"{j}: 缺 {lst}")
                continue
            try:
                ignored = rust_ignored(p)
            except (OSError, ValueError, json.JSONDecodeError) as exc:
                errs.append(f"{j}: 无法解析 {lst}: {exc}")
                continue
            for n in sorted(ignored):
                if not _is_allowed(n, allow):
                    errs.append(f"{j}: 未授权 ignore {n}")
    perf_cfg = cfg.get("perf")
    if isinstance(perf_cfg, dict) and perf_cfg.get("enabled"):
        meta_rel = str(perf_cfg.get("meta", "perf-gate.json"))
        mp = results / "result-lint" / meta_rel
        if not mp.is_file():
            errs.append(f"perf: 缺性能门禁元数据 result-lint/{meta_rel}")
        else:
            try:
                meta = json.loads(mp.read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError) as exc:
                errs.append(f"perf: 元数据无法解析: {exc}")
            else:
                if not isinstance(meta, dict):
                    errs.append("perf: 元数据不是对象")
                elif not meta.get("ok"):
                    errs.append("perf: " + str(meta.get("message") or "performance gate failed"))
    return errs


def check_suite(suite: str, results: Path, root: Path, today: dt.date) -> list[str]:
    """Nightly-style single-suite verdict against ci/test-manifest/<suite>.txt."""
    errs: list[str] = []
    allow = load_allow(root / "ci" / "skip-allowlist.toml", today, errs)
    red = load_red(root / "proof" / "red" / "index.toml", root, errs)
    mp = root / "ci" / "test-manifest" / f"{suite}.txt"
    if not mp.is_file():
        return errs + [f"suite {suite}: 缺清单 {suite}.txt"]
    want = set(line.strip() for line in mp.read_text(encoding="utf-8").splitlines()
               if line.strip())
    got: dict[str, str] = {}
    xmls = sorted(p for p in results.rglob("*.xml") if p.is_file())
    for xml in xmls:
        try:
            cases = load_cases(xml)
        except (OSError, ET.ParseError) as exc:
            errs.append(f"suite {suite}: 报告无法解析 {xml}: {exc}")
            continue
        for node, res in cases.items():
            if node not in got or RANK[res] > RANK[got[node]]:
                got[node] = res
    if not got:
        errs.append(f"suite {suite}: 执行 0 条")
    errs.extend(f"suite {suite}: 未执行 {n}" for n in sorted(want - set(got)))
    errs.extend(f"suite {suite}: 未登记 {n}" for n in sorted(set(got) - want))
    for n, res in sorted(got.items()):
        if res == "failed":
            errs.append(f"suite {suite}: failed {n}")
        elif res == "skipped" and not _is_allowed(n, allow):
            errs.append(f"suite {suite}: skipped {n}")
        elif res == "xfailed" and not _is_registered_red(n, red):
            errs.append(f"suite {suite}: xfailed {n}")
    return errs


def update_manifests(cfg: dict[str, Any], results: Path, root: Path) -> int:
    by_manifest: dict[str, set[str]] = {}
    missing = 0
    for j, spec in (cfg.get("jobs") or {}).items():
        if not isinstance(spec, dict):
            continue
        errs: list[str] = []
        for xml, manifest in _report_pairs(spec, j, errs):
            p = results / f"result-{j}" / xml
            if not p.is_file():
                print(f"{j}: 缺报告 {xml}，跳过更新 {manifest}", file=sys.stderr)
                missing += 1
                continue
            by_manifest.setdefault(manifest, set()).update(load_cases(p).keys())
    outdir = root / "ci" / "test-manifest"
    outdir.mkdir(parents=True, exist_ok=True)
    for manifest, names in sorted(by_manifest.items()):
        (outdir / manifest).write_text("\n".join(sorted(names)) + "\n", encoding="utf-8")
        print(f"updated ci/test-manifest/{manifest}: {len(names)} cases", file=sys.stderr)
    return 1 if missing and not by_manifest else 0


def _parse_env_file(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, val = line.split("=", 1)
        out[key.strip()] = val.strip().strip('"').strip("'")
    return out


def check_governance(root: Path) -> list[str]:
    """EN-01 protection files: CODEOWNERS and the checked-in main ruleset."""
    errs: list[str] = []
    candidates = [root / ".github" / "CODEOWNERS", root / "CODEOWNERS",
                  root / "docs" / "CODEOWNERS"]
    owners = next((p for p in candidates if p.is_file()), None)
    if owners is None:
        errs.append("缺 CODEOWNERS（.github/CODEOWNERS、CODEOWNERS 或 docs/CODEOWNERS）")
    else:
        rules = []
        for line in owners.read_text(encoding="utf-8").splitlines():
            stripped = line.split("#", 1)[0].strip()
            if not stripped:
                continue
            parts = stripped.split()
            if len(parts) >= 2:
                rules.append(parts[0].lstrip("/"))
        for prefix in ("ci/", ".github/", "proof/red/"):
            covered = any(
                pat in ("*", "**", prefix, prefix.rstrip("/")) or pat.startswith(prefix)
                for pat in rules
            )
            if not covered:
                errs.append(f"CODEOWNERS 未覆盖 {prefix}")
    ruleset = root / "ci" / "ruleset-main.json"
    if not ruleset.is_file():
        errs.append("缺 ci/ruleset-main.json")
    else:
        try:
            doc = json.loads(ruleset.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            errs.append(f"ci/ruleset-main.json: {exc}")
            doc = None
        if isinstance(doc, dict):
            if doc.get("target") != "branch" or doc.get("enforcement") != "active":
                errs.append("ci/ruleset-main.json: target/enforcement 必须是 branch/active")
            types = {r.get("type") for r in doc.get("rules", []) if isinstance(r, dict)}
            for need in ("deletion", "non_fast_forward", "pull_request",
                         "required_status_checks"):
                if need not in types:
                    errs.append(f"ci/ruleset-main.json: 缺规则 {need}")
            status = next((r for r in doc.get("rules", [])
                           if isinstance(r, dict) and r.get("type") == "required_status_checks"),
                          {})
            checks = (status.get("parameters") or {}).get("required_status_checks") or []
            gate_check = next((c for c in checks if isinstance(c, dict)
                               and c.get("context") == "gate"), None)
            if gate_check is None:
                errs.append("ci/ruleset-main.json: required_status_checks 缺 gate")
            elif gate_check.get("integration_id") != 15368:
                errs.append("ci/ruleset-main.json: gate integration_id 必须为 GitHub Actions 15368")
            pr = next((r for r in doc.get("rules", [])
                       if isinstance(r, dict) and r.get("type") == "pull_request"), {})
            params = pr.get("parameters") or {}
            if not isinstance(params.get("required_approving_review_count"), int):
                errs.append("ci/ruleset-main.json: pull_request 缺 required_approving_review_count")
            if not isinstance(params.get("require_code_owner_review"), bool):
                errs.append("ci/ruleset-main.json: pull_request 缺 require_code_owner_review")
        elif doc is not None:
            errs.append("ci/ruleset-main.json: 顶层必须是对象")
    return errs


def nightly_suites(root: Path) -> set[str]:
    suites: set[str] = set()
    wf_dir = root / ".github" / "workflows"
    if not wf_dir.is_dir():
        return suites
    for wf in sorted(wf_dir.glob("*.yml")):
        text = wf.read_text(encoding="utf-8")
        suites.update(re.findall(r"gate\.py\s+--suite\s+([a-z0-9_-]+)", text))
    return suites


def check_suite_manifests(root: Path) -> list[str]:
    errs: list[str] = []
    for suite in sorted(nightly_suites(root)):
        mp = root / "ci" / "test-manifest" / f"{suite}.txt"
        if not mp.is_file():
            errs.append(f"nightly suite {suite}: 缺清单 ci/test-manifest/{suite}.txt")
            continue
        lines = [line.strip() for line in mp.read_text(encoding="utf-8").splitlines()
                 if line.strip()]
        if lines != sorted(set(lines)):
            errs.append(f"ci/test-manifest/{suite}.txt: 未排序或有重复")
    return errs


def check_config(root: Path, today: dt.date) -> list[str]:
    errs: list[str] = []
    tp = root / "ci" / "gate.toml"
    try:
        cfg = tomllib.loads(tp.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        return [f"gate.toml: {exc}"]
    jobs = cfg.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        errs.append("gate.toml: jobs 为空")
        return errs
    wf = root / ".github" / "workflows" / "ci.yml"
    if not wf.is_file():
        errs.append("缺 .github/workflows/ci.yml")
    else:
        wf_needs = parse_workflow_gate_needs(wf)
        if wf_needs is None:
            errs.append("ci.yml: 找不到 gate.needs")
        elif set(wf_needs) != set(jobs):
            errs.append(f"gate.needs 与 gate.toml 不一致: {sorted(set(jobs) ^ set(wf_needs))}")
    for j, spec in sorted(jobs.items()):
        if not isinstance(spec, dict):
            errs.append(f"gate.toml: jobs.{j} 不是表")
            continue
        for _xml, manifest in _report_pairs(spec, j, errs):
            mp = root / "ci" / "test-manifest" / manifest
            if not mp.is_file():
                errs.append(f"gate.toml: {j} 缺清单 {manifest}")
                continue
            lines = [line.strip() for line in mp.read_text(encoding="utf-8").splitlines()
                     if line.strip()]
            if lines != sorted(set(lines)):
                errs.append(f"ci/test-manifest/{manifest}: 未排序或有重复")
    load_allow(root / "ci" / "skip-allowlist.toml", today, errs)
    errs.extend(check_governance(root))
    errs.extend(check_suite_manifests(root))
    # Tool version parity across the checked-in sources.
    tv_path = root / "ci" / "tool-versions.toml"
    env_path = root / "ci" / "versions.env"
    try:
        tv = tomllib.loads(tv_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        return errs + [f"ci/tool-versions.toml: {exc}"]
    if not env_path.is_file():
        errs.append("缺 ci/versions.env")
    else:
        env = _parse_env_file(env_path)
        mapping = {
            "KVS3_RUST_VERSION": "rust",
            "KVS3_PYTHON_VERSION": "python",
            "KVS3_PYTHON_ARTIFACTS": "python_artifacts",
            "KVS3_MATURIN_VERSION": "maturin",
            "KVS3_NEXTEST_VERSION": "nextest",
            "KVS3_SHELLCHECK_VERSION": "shellcheck",
            "KVS3_ACTIONLINT_VERSION": "actionlint",
            "KVS3_RUFF_VERSION": "ruff",
            "KVS3_MYPY_VERSION": "mypy",
            "KVS3_PYTEST_VERSION": "pytest",
            "KVS3_PYTEST_COV_VERSION": "pytest-cov",
            "KVS3_NUMPY_VERSION": "numpy",
            "KVS3_MANYLINUX_IMAGE": "manylinux_image",
            "KVS3_MANYLINUX_DIGEST": "manylinux_digest",
            "KVS3_RUSTUP_INIT_SHA256": "rustup_init_sha256",
            "KVS3_LLVM_COV_VERSION": "llvm_cov",
            "KVS3_NIGHTLY_VERSION": "nightly",
            "KVS3_CARGO_FUZZ_VERSION": "cargo_fuzz",
            "KVS3_CARGO_DENY_VERSION": "cargo_deny",
            "KVS3_PIP_AUDIT_VERSION": "pip_audit",
        }
        for key, field in mapping.items():
            if str(tv.get(field, "")) != str(env.get(key, "")):
                errs.append(f"ci/versions.env {key}={env.get(key)!r} != tool-versions {field}={tv.get(field)!r}")
    rt_path = root / "rust-toolchain.toml"
    try:
        rt = tomllib.loads(rt_path.read_text(encoding="utf-8"))
        channel = rt.get("toolchain", {}).get("channel")
    except (OSError, tomllib.TOMLDecodeError) as exc:
        errs.append(f"rust-toolchain.toml: {exc}")
        channel = None
    if channel != tv.get("rust"):
        errs.append(f"rust-toolchain.toml channel={channel!r} != tool-versions rust={tv.get('rust')!r}")
    dockerfile = root / "deploy" / "docker" / "Dockerfile"
    if dockerfile.is_file():
        m = re.search(r"^ARG\s+RUST_VERSION=([^\s#]+)", dockerfile.read_text(encoding="utf-8"), re.M)
        if not m:
            errs.append("deploy/docker/Dockerfile: 缺 ARG RUST_VERSION")
        elif m.group(1) != tv.get("rust"):
            errs.append(f"Dockerfile RUST_VERSION={m.group(1)!r} != tool-versions rust={tv.get('rust')!r}")
    if wf.is_file():
        text = wf.read_text(encoding="utf-8")
        for py in (tv.get("python"), tv.get("python_artifacts")):
            if f'python-version: "{py}"' not in text:
                errs.append(f"ci.yml: 缺少 python-version: \"{py}\"")
        expected_container = f"{tv.get('manylinux_image')}@{tv.get('manylinux_digest')}"
        if expected_container not in text:
            errs.append("ci.yml: artifacts container 未固定到 manylinux digest")
        base_wf = root / ".github" / "workflows" / "baseline.yml"
        if not base_wf.is_file():
            errs.append("缺 .github/workflows/baseline.yml")
        elif expected_container not in base_wf.read_text(encoding="utf-8"):
            errs.append("baseline.yml: build container 未固定到 manylinux digest")
    return errs


# ---------------------------------------------------------------------------
# Built-in self-tests (EN01-1): fake inputs cover every red/green rule.
# ---------------------------------------------------------------------------

_DEFAULT_CFG: dict[str, Any] = {
    "jobs": {
        "lint": {},
        "rust-test": {
            "reports": [{"xml": "rust.xml", "manifest": "rust-test.txt"}],
            "rust_listings": ["rust-list.json"],
        },
        "py-unit": {
            "reports": [{"xml": "unit.xml", "manifest": "py-unit.txt"}],
        },
    }
}


def _junit_xml(cases: Iterable[tuple[str, str, str]]) -> str:
    root = ET.Element("testsuites")
    ts = ET.SubElement(root, "testsuite", name="pytest", tests="0")
    count = 0
    for cls, name, kind in cases:
        count += 1
        tc = ET.SubElement(ts, "testcase", classname=cls, name=name)
        if kind == "passed":
            pass
        elif kind == "failed":
            ET.SubElement(tc, "failure", message="failed")
        elif kind == "error":
            ET.SubElement(tc, "error", message="error")
        elif kind == "rerun":
            ET.SubElement(tc, "rerunFailure", message="flaky rerun failure")
        elif kind == "skipped":
            ET.SubElement(tc, "skipped", type="pytest.skip", message="skip")
        elif kind == "xfail":
            ET.SubElement(tc, "skipped", type="pytest.xfail", message="xfail")
        else:
            raise ValueError(kind)
    ts.set("tests", str(count))
    return ET.tostring(root, encoding="unicode")


def _self_test() -> list[str]:
    today = dt.date(2026, 1, 1)
    failures: list[str] = []
    passed = 0

    def run_case(name: str, *, needs: dict[str, Any] | None = None,
                 unit_cases: list[tuple[str, str, str]] | None = None,
                 rust_cases: list[tuple[str, str, str]] | None = None,
                 manifests: dict[str, str] | None = None,
                 allow: list[dict[str, str]] | None = None,
                 red: list[dict[str, str]] | None = None,
                 listing: dict[str, Any] | None = None,
                 drop_files: Iterable[str] = (),
                 workflow_needs: list[str] | None = None,
                 expect_count: int = 0, expect: Iterable[str] = ()) -> None:
        nonlocal passed
        with tempfile.TemporaryDirectory(prefix="kvs3-gate-selftest-") as td:
            root = Path(td)
            results = root / "out"
            (root / "ci" / "test-manifest").mkdir(parents=True)
            (root / "proof" / "red").mkdir(parents=True)
            (root / "out").mkdir(parents=True)
            cfg = copy.deepcopy(_DEFAULT_CFG)
            nd = copy.deepcopy(needs if needs is not None else {
                "lint": {"result": "success"},
                "rust-test": {"result": "success"},
                "py-unit": {"result": "success"},
            })
            allowed = copy.deepcopy(allow if allow is not None else [{
                "node": "kvs3-common::xxh3::tests::profile",
                "reason": "profile helper", "owner": "EN-10", "expires": "2027-01-01",
            }])
            reds = copy.deepcopy(red if red is not None else [{
                "rc": "RC-X", "suite": "gn01", "test": "tests.unit.test_a::test_xfail",
                "gate": "GN-01", "fixed_by": "X",
                "archive": "proof/red/RC-X.json", "state": "red",
            }])
            for entry in reds:
                if isinstance(entry, dict) and not entry.get("archive"):
                    entry["archive"] = f"proof/red/{entry.get('rc', 'RC-X')}.json"
            mf = copy.deepcopy(manifests if manifests is not None else {
                "rust-test.txt": "tests.rust::test_a\n",
                "py-unit.txt": "tests.unit.test_a::test_ok\n",
            })
            for filename, content in mf.items():
                (root / "ci" / "test-manifest" / filename).write_text(content, encoding="utf-8")
            allow_text = "".join(
                "[[allow]]\n" + "".join(f'{k} = "{v}"\n' for k, v in e.items()) + "\n"
                for e in allowed
            )
            (root / "ci" / "skip-allowlist.toml").write_text(allow_text, encoding="utf-8")
            red_text = "".join(
                "[[red]]\n" + "".join(f'{k} = "{v}"\n' for k, v in e.items()) + "\n"
                for e in reds
            )
            (root / "proof" / "red" / "index.toml").write_text(red_text, encoding="utf-8")
            for entry in reds:
                if not isinstance(entry, dict):
                    continue
                ap = root / str(entry.get("archive", ""))
                ap.parent.mkdir(parents=True, exist_ok=True)
                ap.write_text(json.dumps({
                    "schema": "kvs3-result/1",
                    "build_id": "a" * 40,
                    "valid": True,
                    "asserts": [{
                        "id": entry.get("rc", "RC-X"),
                        "op": "<=", "limit": 1, "pass": False,
                        "test": entry.get("test", ""),
                    }],
                }), encoding="utf-8")

            files: dict[str, str] = {
                "result-py-unit/unit.xml": _junit_xml(
                    unit_cases if unit_cases is not None
                    else [("tests.unit.test_a", "test_ok", "passed")]),
                "result-rust-test/rust.xml": _junit_xml(
                    rust_cases if rust_cases is not None
                    else [("tests.rust", "test_a", "passed")]),
                "result-rust-test/rust-list.json": json.dumps(
                    listing if listing is not None else {
                        "rust-suites": {
                            "kvs3-common": {
                                "testcases": {"xxh3::tests::profile": {"ignored": True}},
                            }
                        }
                    }),
            }
            for rel in drop_files:
                files.pop(rel, None)
            for rel, content in files.items():
                p = results / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(content, encoding="utf-8")
            if workflow_needs is not None:
                wf = root / ".github" / "workflows"
                wf.mkdir(parents=True)
                (wf / "ci.yml").write_text(
                    "jobs:\n  gate:\n    needs: [" + ", ".join(workflow_needs) + "]\n",
                    encoding="utf-8",
                )
            errs = check(cfg, nd, results, root, today)
            ok = len(errs) == expect_count and all(
                any(sub in e for e in errs) for sub in expect
            )
            if not ok:
                failures.append(
                    f"{name}: expected {expect_count} errors matching {list(expect)!r}, "
                    f"got {len(errs)}: {errs}"
                )
            else:
                passed += 1

    # 1. all green (including authorized Rust ignore)
    run_case("all-green")
    # 2-4. non-success job results
    run_case("job-failed", needs={"lint": {"result": "success"},
                                  "rust-test": {"result": "success"},
                                  "py-unit": {"result": "failure"}},
             expect_count=1, expect=["py-unit: failure"])
    run_case("job-cancelled", needs={"lint": {"result": "success"},
                                     "rust-test": {"result": "success"},
                                     "py-unit": {"result": "cancelled"}},
             expect_count=1, expect=["py-unit: cancelled"])
    run_case("job-skipped", needs={"lint": {"result": "success"},
                                   "rust-test": {"result": "success"},
                                   "py-unit": {"result": "skipped"}},
             expect_count=1, expect=["py-unit: skipped"])
    # 5-6. needs vs gate.toml mismatch
    run_case("needs-missing-job", needs={"lint": {"result": "success"},
                                         "rust-test": {"result": "success"}},
             expect_count=2, expect=["gate.needs 与 gate.toml 不一致", "py-unit: missing"])
    run_case("needs-extra-job", needs={"lint": {"result": "success"},
                                       "rust-test": {"result": "success"},
                                       "py-unit": {"result": "success"},
                                       "extra": {"result": "success"}},
             expect_count=1, expect=["gate.needs 与 gate.toml 不一致"])
    # 7. missing report
    run_case("missing-report", drop_files=["result-py-unit/unit.xml"],
             expect_count=1, expect=["py-unit: 缺报告 unit.xml"])
    # 8-10. manifest equality (zero / missing / extra)
    run_case("zero-cases", unit_cases=[], manifests={
        "rust-test.txt": "tests.rust::test_a\n", "py-unit.txt": ""},
        expect_count=1, expect=["py-unit/unit.xml: 执行 0 条"])
    run_case("manifest-unexecuted", manifests={
        "rust-test.txt": "tests.rust::test_a\n",
        "py-unit.txt": "tests.unit.test_a::test_ok\ntests.unit.test_a::test_second\n"},
        expect_count=1, expect=["未执行 tests.unit.test_a::test_second"])
    run_case("manifest-unregistered", unit_cases=[
        ("tests.unit.test_a", "test_ok", "passed"),
        ("tests.unit.test_a", "test_extra", "passed")],
        expect_count=1, expect=["未登记 tests.unit.test_a::test_extra"])
    # 11-13. skip whitelist
    run_case("skip-unauthorized", unit_cases=[
        ("tests.unit.test_a", "test_ok", "skipped")],
        expect_count=1, expect=["py-unit: skipped tests.unit.test_a::test_ok"])
    run_case("skip-authorized", unit_cases=[
        ("tests.unit.test_a", "test_ok", "skipped")],
        allow=[
            {"node": "kvs3-common::xxh3::tests::profile", "reason": "profile helper",
             "owner": "EN-10", "expires": "2027-01-01"},
            {"node": "tests.unit.test_a::test_ok", "reason": "conditional",
             "owner": "EN-01", "expires": "2027-01-01"},
        ],
        expect_count=0)
    run_case("allowlist-expired", allow=[
        {"node": "kvs3-common::xxh3::tests::profile", "reason": "profile helper",
         "owner": "EN-10", "expires": "2027-01-01"},
        {"node": "tests.unit.test_a::test_ok", "reason": "conditional",
         "owner": "EN-01", "expires": "2025-01-01"}],
        expect_count=1, expect=["已过期"])
    # 14-16. xfail registry and rerun failures
    run_case("xfail-unregistered", unit_cases=[
        ("tests.unit.test_a", "test_ok", "xfail")],
        expect_count=1, expect=["py-unit: xfailed tests.unit.test_a::test_ok"])
    run_case("xfail-registered", unit_cases=[
        ("tests.unit.test_a", "test_ok", "xfail")],
        red=[{"rc": "RC-X", "test": "tests.unit.test_a::test_ok", "state": "red",
              "archive": "proof/red/RC-X.json"}],
        expect_count=0)
    run_case("rerun-failure", unit_cases=[
        ("tests.unit.test_a", "test_ok", "rerun")],
        expect_count=1, expect=["py-unit: failed tests.unit.test_a::test_ok"])
    # 17-19. Rust ignored whitelist and listing presence
    run_case("rust-ignore-unauthorized", listing={
        "rust-suites": {"kvs3-common": {"testcases": {"xxh3::tests::other": {"ignored": True}}}}},
        expect_count=1, expect=["rust-test: 未授权 ignore kvs3-common::xxh3::tests::other"])
    run_case("rust-ignore-authorized", listing={
        "rust-suites": {"kvs3-common": {"testcases": {"xxh3::tests::other": {"ignored": True}}}}},
        allow=[{"node": "kvs3-common::xxh3::tests::other", "reason": "profile",
                "owner": "EN-10", "expires": "2027-01-01"}],
        expect_count=0)
    run_case("rust-listing-missing", drop_files=["result-rust-test/rust-list.json"],
             expect_count=1, expect=["rust-test: 缺 rust-list.json"])
    # 20. workflow gate.needs must match gate.toml
    run_case("workflow-needs-mismatch", workflow_needs=["lint", "rust-test"],
             expect_count=1, expect=["gate.needs 与 workflow 不一致"])

    if failures:
        for msg in failures:
            print(msg, file=sys.stderr)
        print(f"gate self-test: {passed} passed, {len(failures)} failed", file=sys.stderr)
    else:
        print(f"gate self-test: {passed} cases passed")
    return failures


def _write_summary(errs: list[str]) -> None:
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if not summary:
        return
    try:
        with open(summary, "a", encoding="utf-8") as fh:
            if errs:
                fh.write("### gate: failed\n\n" + "".join(f"- {e}\n" for e in errs))
            else:
                fh.write("### gate: passed\n\nAll required jobs and test manifests matched.\n")
    except OSError:
        pass


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="gate")
    parser.add_argument("--needs-env", default="NEEDS",
                        help="environment variable holding GitHub needs JSON")
    parser.add_argument("--results", default="out", help="downloaded result-* directory")
    parser.add_argument("--root", default=str(ROOT), help="repository root")
    parser.add_argument("--today", default=None, help="override date (YYYY-MM-DD)")
    parser.add_argument("--suite", default=None, help="nightly single-suite mode")
    parser.add_argument("--update", action="store_true", help="regenerate manifests from reports")
    parser.add_argument("--self-test", action="store_true", help="run built-in gate self-tests")
    parser.add_argument("--check-config", action="store_true",
                        help="validate gate.toml, workflow needs and tool versions")
    args = parser.parse_args(argv)
    today = dt.date.fromisoformat(args.today) if args.today else dt.date.today()
    root = Path(args.root).resolve()
    results = Path(args.results)
    if not results.is_absolute():
        results = Path.cwd() / results

    if args.self_test:
        return 1 if _self_test() else 0
    if args.check_config:
        errs = check_config(root, today)
        for e in errs:
            print(e, file=sys.stderr)
        return 1 if errs else 0
    if args.update:
        cfg = tomllib.loads((root / "ci" / "gate.toml").read_text(encoding="utf-8"))
        return update_manifests(cfg, results, root)
    if args.suite:
        errs = check_suite(args.suite, results, root, today)
        for e in errs:
            print(e, file=sys.stderr)
        _write_summary(errs)
        return 1 if errs else 0

    try:
        cfg = tomllib.loads((root / "ci" / "gate.toml").read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        print(f"gate.toml: {exc}", file=sys.stderr)
        return 1
    raw = os.environ.get(args.needs_env)
    if raw is None:
        errs = [f"环境变量 {args.needs_env} 未设置"]
    else:
        try:
            needs = json.loads(raw)
            if not isinstance(needs, dict):
                raise ValueError("needs JSON is not an object")
            errs = check(cfg, needs, results, root, today)
        except (json.JSONDecodeError, ValueError) as exc:
            errs = [f"needs JSON 无法解析: {exc}"]
    for e in errs:
        print(e, file=sys.stderr)
    _write_summary(errs)
    if not errs:
        print("gate: ok")
    return 1 if errs else 0


if __name__ == "__main__":
    raise SystemExit(main())
