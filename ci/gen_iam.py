#!/usr/bin/env python3
"""Generate deploy/iam policies and tests/iam/matrix.json from ci/keyspace.toml.

EN-25: deterministic output, self-checks every family x account x action cell,
automatically appends explicit Deny statements for wildcard overlaps, and fails
if grants do not cover the family pattern.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SAMPLE = {
    "ns16": "0123456789abcdef",
    "inst16": "0123456789abcdef",
    "h0h1": "00",
    "h2h3": "00",
    "hash64": "0" * 64,
    "group": "0",
    "bucket": "kv-tier1",
    "seq": "000001",
    "ms": "1700000000000",
    "job8": "00000000",
    "part": "1",
}
ACTIONS = {"Get": "s3:GetObject", "Put": "s3:PutObject", "Delete": "s3:DeleteObject",
           "List": "s3:ListBucket", "Abort": "s3:AbortMultipartUpload"}


def version_tuple(text: str) -> tuple[int, ...]:
    m = re.match(r"^[Rr]?(\d+)(?:\.(\d+))?", str(text))
    return (int(m.group(1)), int(m.group(2) or 0)) if m else (0, 0)


def wild(pattern: str, value: str) -> bool:
    p = pattern.encode()
    s = value.encode()
    pi = si = 0
    star = None
    mark = 0
    while si < len(s):
        if pi < len(p) and (p[pi] == ord("?") or p[pi] == s[si]):
            pi += 1
            si += 1
        elif pi < len(p) and p[pi] == ord("*"):
            star = pi
            pi += 1
            mark = si
        elif star is not None:
            pi = star + 1
            mark += 1
            si = mark
        else:
            return False
    while pi < len(p) and p[pi] == ord("*"):
        pi += 1
    return pi == len(p)


def render_pattern(pattern: str, wild_all: bool = False) -> str:
    def repl(m: re.Match) -> str:
        key = m.group(1)
        if key == "bucket":
            return "kv-*"
        if key in ("ns16", "inst16"):
            return "*" if wild_all else SAMPLE[key]
        if key == "hash64":
            return "*" if wild_all else SAMPLE[key]
        if key in ("seq", "ms", "job8", "part", "group"):
            return "*" if wild_all else SAMPLE[key]
        return "*" if wild_all else SAMPLE.get(key, "*")
    return re.sub(r"\{([a-z0-9]+)\}", repl, pattern)


def resource_for(family: dict, bucket_cfg: dict) -> str:
    if family.get("bucket") == "meta":
        return f"arn:aws:s3:::{bucket_cfg['meta']}/{family['grant']}"
    return f"arn:aws:s3:::{bucket_cfg['data']}/{family['grant']}"


def sample_key(family: dict, bucket_cfg: dict) -> str:
    bucket = bucket_cfg["meta"] if family.get("bucket") == "meta" else "kv-tier1"
    return f"arn:aws:s3:::{bucket}/{render_pattern(family['pattern'])}"


def deny_resource(family: dict, bucket_cfg: dict) -> str:
    if family.get("bucket") == "meta":
        return f"arn:aws:s3:::{bucket_cfg['meta']}/{render_pattern(family['pattern'], True)}"
    return f"arn:aws:s3:::{bucket_cfg['data']}/{render_pattern(family['pattern'], True)}"


def load_registry(path: Path | None = None) -> dict:
    return tomllib.loads((path or ROOT / "ci" / "keyspace.toml").read_text(encoding="utf-8"))


def validate_keyspace(reg: dict) -> list[str]:
    errors = []
    ids = set()
    for f in reg.get("family", []):
        if f.get("id") in ids:
            errors.append(f"duplicate family id {f.get('id')}")
        ids.add(f.get("id"))
        if f.get("bucket") not in ("data", "meta"):
            errors.append(f"{f.get('id')}: bucket must be data/meta")
            continue
        # grant wildcard must cover the rendered sample pattern
        bucket = "kv-tier1" if f["bucket"] == "data" else reg["bucket"]["meta"]
        key = render_pattern(f["pattern"])
        grant_key = key if f["bucket"] == "data" else key
        if not wild(f.get("grant", ""), key.replace("kv-tier1/", "", 1) if f["bucket"] == "data" else (key[len("kvcat-meta/"):] if key.startswith("kvcat-meta/") else key)):
            # meta families with key prefix kvcat-meta/ are checked against grant pattern directly
            if not wild(f.get("grant", ""), key):
                errors.append(f"{f.get('id')}: grant {f.get('grant')!r} does not cover pattern {f['pattern']!r}")
        _ = bucket, grant_key
    return errors


def _policy_eval(policy: dict, action: str, resource: str) -> bool:
    allowed = False
    for st in policy.get("Statement", []):
        actions = st.get("Action", [])
        actions = [actions] if isinstance(actions, str) else actions
        resources = st.get("Resource", [])
        resources = [resources] if isinstance(resources, str) else resources
        if not any(wild(a, action) for a in actions):
            continue
        if not any(wild(r, resource) for r in resources):
            continue
        if st.get("Effect") == "Deny":
            return False
        if st.get("Effect") == "Allow":
            allowed = True
    return allowed


def expected(reg: dict, family: dict, account: str, action_name: str) -> bool:
    if action_name == "List":
        if family.get("bucket") == "data":
            return True
        return account == "kvcat"
    return action_name in (family.get(account) or [])


def _add_statement(stmts: list, sid: str, effect: str, actions: list[str], resources: list[str]) -> None:
    key = (effect, tuple(sorted(actions)), tuple(sorted(resources)))
    for st in stmts:
        if (st["Effect"], tuple(sorted(st["Action"])), tuple(sorted(st["Resource"]))) == key:
            return
    stmts.append({"Sid": sid, "Effect": effect,
                  "Action": sorted(actions), "Resource": sorted(resources)})


def build_policy(reg: dict, account: str, release: str) -> tuple[dict, list[dict], list[str]]:
    target = version_tuple(release)
    families = [f for f in reg.get("family", []) if version_tuple(f.get("since", "R5.0")) <= target]
    bucket_cfg = reg["bucket"]
    stmts: list[dict] = []
    # Bucket-level ListBucket
    _add_statement(stmts, f"{account.capitalize()}DataList", "Allow", ["s3:ListBucket"],
                   [f"arn:aws:s3:::{bucket_cfg['data']}"])
    if account == "kvcat":
        _add_statement(stmts, "MetaList", "Allow", ["s3:ListBucket"],
                       [f"arn:aws:s3:::{bucket_cfg['meta']}"])
    for f in families:
        acts = [ACTIONS[a] for a in f.get(account) or [] if a in ACTIONS]
        if not acts:
            continue
        res = resource_for(f, bucket_cfg)
        _add_statement(stmts, f"Allow_{f['id']}", "Allow", acts, [res])
    policy = {"Version": "2012-10-17", "Statement": stmts}
    errors: list[str] = []
    # Self-check every cell; auto-add explicit Deny where wildcard grants overlap.
    denials_added = 0
    while True:
        mismatches = []
        for f in families:
            key_arn = sample_key(f, bucket_cfg)
            bucket_arn = f"arn:aws:s3:::{bucket_cfg['meta'] if f.get('bucket') == 'meta' else 'kv-tier1'}"
            for act_name, action in ACTIONS.items():
                want = expected(reg, f, account, act_name)
                res = bucket_arn if act_name == "List" else key_arn
                got = _policy_eval(policy, action, res)
                if got != want:
                    mismatches.append((f, act_name, action, want, got, res))
        wrong = [m for m in mismatches if m[4] and not m[3]]
        if not wrong:
            break
        for f, act_name, action, _want, _got, _res in wrong:
            if act_name == "List":
                errors.append(f"{account}/{f['id']}: List mismatch cannot auto-deny")
                continue
            _add_statement(policy["Statement"], f"Deny_{f['id']}", "Deny", [action],
                           [deny_resource(f, bucket_cfg)])
            denials_added += 1
        if denials_added > 64:
            errors.append(f"{account}: too many automatic denies")
            break
    # Re-check final
    for f in families:
        key_arn = sample_key(f, bucket_cfg)
        bucket_arn = f"arn:aws:s3:::{bucket_cfg['meta'] if f.get('bucket') == 'meta' else 'kv-tier1'}"
        for act_name, action in ACTIONS.items():
            want = expected(reg, f, account, act_name)
            res = bucket_arn if act_name == "List" else key_arn
            got = _policy_eval(policy, action, res)
            if got != want:
                errors.append(
                    f"{account}/{f['id']}/{act_name}: expected {want}, got {got}"
                )
    # Deterministic order: Allows, explicit deny, sorted by Sid for stability
    policy["Statement"].sort(key=lambda s: (s["Effect"] != "Allow", s["Sid"], s["Resource"]))
    cells = []
    for f in reg.get("family", []):
        key_arn = sample_key(f, bucket_cfg)
        bucket_arn = f"arn:aws:s3:::{bucket_cfg['meta'] if f.get('bucket') == 'meta' else 'kv-tier1'}"
        for act_name, action in ACTIONS.items():
            res = bucket_arn if act_name == "List" else key_arn
            cells.append({
                "family": f["id"],
                "account": account,
                "action": act_name,
                "resource": res,
                "allowed": _policy_eval(policy, action, res),
                "expected": expected(reg, f, account, act_name),
            })
    return policy, cells, errors


def generate(reg: dict, release: str) -> tuple[dict[str, dict], dict, list[str]]:
    errors = validate_keyspace(reg)
    policies = {}
    matrix = {"schema": 1, "release": release, "cells": []}
    for account, filename in (("engine", "instance-policy.json"), ("kvcat", "kvcat-policy.json")):
        policy, cells, perrs = build_policy(reg, account, release)
        errors.extend(f"{filename}: {e}" for e in perrs)
        policies[filename] = policy
        matrix["cells"].extend(cells)
    return policies, matrix, errors


def _render(policy: dict) -> str:
    return json.dumps(policy, indent=2, ensure_ascii=False) + "\n"


def check(reg: dict, iam_dir: Path, matrix_path: Path, release: str) -> list[str]:
    policies, matrix, errors = generate(reg, release)
    for name, doc in policies.items():
        p = iam_dir / name
        if not p.is_file() or p.read_text(encoding="utf-8") != _render(doc):
            errors.append(f"deploy/iam/{name} differs from generated output")
    if not matrix_path.is_file() or matrix_path.read_text(encoding="utf-8") != json.dumps(matrix, indent=2, sort_keys=True) + "\n":
        errors.append("tests/iam/matrix.json differs from generated output")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="gen_iam")
    p.add_argument("--release", default="R5.0")
    p.add_argument("--keyspace", default=str(ROOT / "ci" / "keyspace.toml"))
    p.add_argument("--iam-dir", default=str(ROOT / "deploy" / "iam"))
    p.add_argument("--matrix", default=str(ROOT / "tests" / "iam" / "matrix.json"))
    p.add_argument("--write", action="store_true")
    p.add_argument("--check", action="store_true")
    args = p.parse_args(argv)
    reg = load_registry(Path(args.keyspace))
    policies, matrix, errors = generate(reg, args.release)
    if errors:
        for e in errors:
            print(e, file=sys.stderr)
        return 1
    if args.write:
        iam = Path(args.iam_dir)
        iam.mkdir(parents=True, exist_ok=True)
        for name, doc in policies.items():
            (iam / name).write_text(_render(doc), encoding="utf-8")
        mp = Path(args.matrix)
        mp.parent.mkdir(parents=True, exist_ok=True)
        mp.write_text(json.dumps(matrix, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(f"gen_iam: wrote {len(policies)} policies and {len(matrix['cells'])} matrix cells")
        return 0
    errors = check(reg, Path(args.iam_dir), Path(args.matrix), args.release)
    for e in errors:
        print(e, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
