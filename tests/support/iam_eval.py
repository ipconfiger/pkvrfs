"""Least-privilege IAM policy evaluator and §3.1 key-family matrix (SE-01)."""
from __future__ import annotations

import copy
import fnmatch
import json
import re
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
IAM_DIR = ROOT / "deploy" / "iam"

DATA_BUCKET = "kv-tier1"
META_BUCKET = "kvcat-meta"
NS16 = "0123456789abcdef"
INST16 = "0123456789abcdef"
HASH64 = "0" * 64

ACTIONS = {
    "Get": "s3:GetObject",
    "Put": "s3:PutObject",
    "Delete": "s3:DeleteObject",
    "List": "s3:ListBucket",
    "Abort": "s3:AbortMultipartUpload",
}


@dataclass(frozen=True)
class KeyFamily:
    id: str
    bucket_kind: str  # "data" or "meta"
    key: str
    engine: frozenset[str]
    kvcat: frozenset[str]
    migrate_kvcat: frozenset[str] | None = None

    def bucket(self) -> str:
        if self.bucket_kind == "data":
            return DATA_BUCKET
        if self.bucket_kind == "meta":
            return META_BUCKET
        raise ValueError(self.bucket_kind)


def _key_family(fid: str, bucket_kind: str, key: str, engine=(), kvcat=(),
                migrate_kvcat=None) -> KeyFamily:
    return KeyFamily(
        fid, bucket_kind, key, frozenset(engine), frozenset(kvcat),
        None if migrate_kvcat is None else frozenset(migrate_kvcat),
    )


# Each row mirrors the key-family table in R5_DEV_PLAN §3.1. Expected sets are
# over the five tested actions: Get, Put, Delete, List, Abort.
KEY_FAMILIES = [
    _key_family("row", "data",
                f"kv/{NS16}/00/00/{HASH64}-g0.kv",
                engine=("Get", "Put", "Abort"), kvcat=("Get", "Delete")),
    _key_family("probe", "data",
                f"kv/_kvs3_probe/{INST16}",
                engine=("Get", "Put"), kvcat=("Get", "Delete")),
    _key_family("ns-descriptor", "data",
                f"_ns/{NS16}.json",
                engine=("Get", "Put"), kvcat=("Get",)),
    _key_family("epoch", "meta",
                f"_epoch/{DATA_BUCKET}.json",
                kvcat=("Get", "Put")),
    _key_family("epoch-legacy", "meta",
                "_epoch.json",
                kvcat=(), migrate_kvcat=("Get",)),
    _key_family("meta-state-v1", "meta",
                f"kvcat-meta/{DATA_BUCKET}/{NS16}/state-latest.zst",
                kvcat=("Get", "Put", "Delete")),
    _key_family("meta-wal-v1", "meta",
                f"kvcat-meta/{DATA_BUCKET}/{NS16}/wal/000001.zst",
                kvcat=("Get", "Put", "Delete")),
    _key_family("meta-snap-v1", "meta",
                f"kvcat-meta/{DATA_BUCKET}/{NS16}/snap-latest",
                engine=("Get",), kvcat=("Get", "Put", "Delete")),
    _key_family("meta-v2-state", "meta",
                f"kvcat-meta/{DATA_BUCKET}/{NS16}/v2/state-latest.zst",
                kvcat=("Get", "Put", "Delete")),
    _key_family("meta-v2-snap", "meta",
                f"kvcat-meta/{DATA_BUCKET}/{NS16}/v2/snap-latest",
                engine=("Get",), kvcat=("Get", "Put", "Delete")),
    _key_family("lease", "meta",
                f"kvcat-meta/{DATA_BUCKET}/LEASE",
                kvcat=("Get", "Put")),
    _key_family("rules", "meta",
                f"kvcat-meta/{DATA_BUCKET}/RULES",
                kvcat=("Get", "Put")),
    _key_family("meta-probe", "meta",
                f"kvcat-meta/{DATA_BUCKET}/_probe/{INST16}",
                kvcat=("Get", "Put", "Delete")),
    _key_family("v1-frozen", "meta",
                f"kvcat-meta/{DATA_BUCKET}/v1-frozen/{NS16}/state-latest.zst",
                kvcat=("Get", "Put", "Delete")),
    _key_family("seg2", "data",
                f"seg2/{NS16}/00/00/1700000000000-{INST16}-00000000-1.seg"),
    _key_family("seg-v1", "data",
                f"seg/{NS16}/00/00/1700000000000-{INST16}-00000000-1.seg",
                engine=("Put", "Delete")),
]


def as_list(v):
    return v if isinstance(v, list) else [v]


def wildcard_match(pattern: str, value: str) -> bool:
    # IAM wildcard: * matches any sequence (including /), ? matches one character.
    regex = "^" + re.escape(pattern).replace(r"\*", ".*").replace(r"\?", ".") + "$"
    return re.match(regex, value) is not None


def condition_allows(stmt: dict, action: str, context: dict) -> bool:
    cond = stmt.get("Condition")
    if not cond:
        return True
    for op, clauses in cond.items():
        for key, expected in clauses.items():
            actual = context.get(key)
            if actual is None:
                return False
            if op == "StringLike":
                if not any(fnmatch.fnmatch(str(actual), pat) for pat in as_list(expected)):
                    return False
            elif op == "StringEquals":
                if str(actual) not in [str(x) for x in as_list(expected)]:
                    return False
            else:
                return False
    return True


def policy_allows(policy: dict, action: str, resource: str,
                  context: dict | None = None) -> bool:
    """Evaluate an IAM policy; explicit Deny always wins over Allow."""
    ctx = context or {}
    allowed = False
    for stmt in policy.get("Statement", []):
        effect = stmt.get("Effect")
        actions = as_list(stmt.get("Action", []))
        resources = as_list(stmt.get("Resource", []))
        if not any(wildcard_match(a, action) for a in actions):
            continue
        if not any(wildcard_match(r, resource) for r in resources):
            continue
        if not condition_allows(stmt, action, ctx):
            continue
        if effect == "Deny":
            return False
        if effect == "Allow":
            allowed = True
    return allowed


def arn(bucket: str, key: str | None = None) -> str:
    return f"arn:aws:s3:::{bucket}" if key is None else f"arn:aws:s3:::{bucket}/{key}"


def load_policy(name_or_path) -> dict:
    path = Path(name_or_path)
    if not path.is_absolute() and not path.exists():
        path = IAM_DIR / path
    return json.loads(path.read_text(encoding="utf-8"))


def has_list_bucket_prefix_condition(policy: dict) -> bool:
    for stmt in policy.get("Statement", []):
        actions = as_list(stmt.get("Action", []))
        if not any(wildcard_match(a, "s3:ListBucket") for a in actions):
            continue
        cond = stmt.get("Condition") or {}
        for clauses in cond.values():
            if any(k.lower() == "s3:prefix" for k in clauses):
                return True
    return False


def with_migrate_epoch(policy: dict, meta_bucket: str = META_BUCKET) -> dict:
    """Return a copy with the temporary legacy epoch read grant."""
    out = copy.deepcopy(policy)
    out.setdefault("Statement", []).append({
        "Sid": "EpochLegacy",
        "Effect": "Allow",
        "Action": ["s3:GetObject"],
        "Resource": [f"arn:aws:s3:::{meta_bucket}/_epoch.json"],
    })
    return out


def account_expected(family: KeyFamily, account: str, migrate_epoch: bool = False):
    if account == "engine":
        return family.engine
    if account == "kvcat":
        if migrate_epoch and family.migrate_kvcat is not None:
            return family.migrate_kvcat
        return family.kvcat
    raise ValueError(account)


def evaluate_account(policy: dict, account: str, *,
                     migrate_epoch: bool = False) -> list[dict]:
    """Return one result cell per key family x action for an account.

    ListBucket applies to the bucket ARN (not the object key); object actions
    use the key-family resource ARN.
    """
    cells = []
    for family in KEY_FAMILIES:
        key_res = arn(family.bucket(), family.key)
        bucket_res = arn(family.bucket())
        expected = account_expected(family, account, migrate_epoch)
        for action_name, action in ACTIONS.items():
            if action_name == "List":
                res = bucket_res
                expected_allowed = family.bucket_kind == "data" or account == "kvcat"
            else:
                res = key_res
                expected_allowed = action_name in expected
            allowed = policy_allows(policy, action, res)
            cells.append({
                "family": family.id,
                "account": account,
                "action": action_name,
                "resource": res,
                "allowed": allowed,
                "expected": expected_allowed,
            })
    return cells


def evaluate_matrix(policy: dict, account: str, *,
                    migrate_epoch: bool = False) -> list[dict]:
    return [c for c in evaluate_account(policy, account, migrate_epoch=migrate_epoch)
            if c["allowed"] != c["expected"]]