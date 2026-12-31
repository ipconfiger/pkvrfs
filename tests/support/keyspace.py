"""Key-family classification and §3.1 authorization matrix for the EN-09 gate.

The key-family table is loaded from the authoritative EN-25 registry
(`ci/keyspace.toml`) so the least-privilege recording proxy, the Python matrix
checks and `ci/gen_iam.py` cannot drift on family ids, actions or `since`
values.  `KVS3_KEYSPACE_TOML` can point at an alternate registry file (used by
contract tests).
"""
from __future__ import annotations

import os
import re
import tomllib
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
KEYSPACE_TOML = Path(os.environ.get("KVS3_KEYSPACE_TOML", ROOT / "ci" / "keyspace.toml"))

META_BUCKET_DEFAULT = "kvcat-meta"
DATA_BUCKET_DEFAULT = "kv-tier1"
NS16 = "0123456789abcdef"
INST16 = "0123456789abcdef"
HASH64 = "0" * 64

# Short action names used in the policy matrix.
ACTIONS = ("Get", "Put", "Delete", "List", "Abort")

SHORT_TO_AWS = {
    "Get": "GetObject",
    "Put": "PutObject",
    "Delete": "DeleteObject",
    "List": "ListBucket",
    "Abort": "AbortMultipartUpload",
}
AWS_TO_SHORT = {v: k for k, v in SHORT_TO_AWS.items()}

# Bucket-list pseudo families: ListBucket has no object key.
BUCKET_LIST_DATA = "bucket-list-data"
BUCKET_LIST_META = "bucket-list-meta"


@dataclass(frozen=True)
class KeyFamily:
    id: str
    bucket_kind: str  # "data" or "meta"
    key: str
    engine: frozenset[str]
    kvcat: frozenset[str]
    since: str = "R5.0"
    migrate_kvcat: frozenset[str] | None = None
    # Kept for parity with iam_eval; regex templates are below.
    sample: str | None = None


def _render_sample(pattern: str) -> str:
    return pattern.format_map({
        "ns16": NS16,
        "inst16": INST16,
        "hash64": HASH64,
        "h0h1": "00",
        "h2h3": "00",
        "group": "0",
        "bucket": DATA_BUCKET_DEFAULT,
        "seq": "000001",
        "ms": "1700000000000",
        "job8": "00000000",
        "part": "1",
    })


def _load_key_families(path: Path = KEYSPACE_TOML) -> list[KeyFamily]:
    doc = tomllib.loads(Path(path).read_text(encoding="utf-8"))
    out: list[KeyFamily] = []
    for row in doc.get("family", []):
        fid = str(row["id"])
        bucket = str(row.get("bucket", "data"))
        if bucket not in ("data", "meta"):
            raise ValueError(f"keyspace family {fid}: bad bucket {bucket!r}")
        key = _render_sample(str(row["pattern"]))
        # The temporary legacy epoch read grant is the only migration-only
        # exception in the R5 design (see delivery.md migration section).
        migrate = ("Get",) if fid == "epoch-legacy" else None
        out.append(KeyFamily(
            id=fid,
            bucket_kind=bucket,
            key=key,
            engine=frozenset(row.get("engine", [])),
            kvcat=frozenset(row.get("kvcat", [])),
            since=str(row.get("since", "R5.0")),
            migrate_kvcat=None if migrate is None else frozenset(migrate),
            sample=key,
        ))
    return out


KEY_FAMILIES = _load_key_families()

FAMILY_BY_ID = {f.id: f for f in KEY_FAMILIES}

# Design exemption (delivery.md LP-10): the only allowed cell with no current
# caller in the R5.0 gate is kvcat reading `_ns/` (rebuild is AV-12).  Every
# other allowed cell must be observed; do not add blanket exemptions here.
NO_CURRENT_CALLER = {
    ("kvcat", "Get", "ns-descriptor"),
}

# Patterns are checked in order; meta patterns must not be shadowed by data
# ones.  The old snapshot key (kvcat-meta/{ns16}/snap-latest) is intentionally
# in the snapshot family per EN-09 design §3.
_META_PREFIX = r"^kvcat-meta/"
_META_SNAP_NEW = re.compile(
    r"^kvcat-meta/[^/]+/[0-9a-f]{16}/snap-latest$")
_META_SNAP_OLD = re.compile(
    r"^kvcat-meta/[0-9a-f]{16}/snap-latest$")
_META_STATE = re.compile(
    r"^kvcat-meta/[^/]+/[0-9a-f]{16}/state-latest.zst$")
_META_STATE_OLD = re.compile(
    r"^kvcat-meta/[0-9a-f]{16}/state-latest.zst$")
_META_WAL = re.compile(
    r"^kvcat-meta/[^/]+/[0-9a-f]{16}/(?:wal/[^/]+.zst|wal-latest.zst)$")
_META_V2_SNAP = re.compile(
    r"^kvcat-meta/[^/]+/[0-9a-f]{16}/v2/snap-latest$")
_META_V2_STATE = re.compile(
    r"^kvcat-meta/[^/]+/[0-9a-f]{16}/v2/state-latest.zst$")
_META_V2_OTHER = re.compile(
    r"^kvcat-meta/[^/]+/[0-9a-f]{16}/v2/.+$")
_META_EPOCH = re.compile(r"^_epoch/[^/]+.json$")
_META_LEASE = re.compile(r"^kvcat-meta/[^/]+/LEASE$")
_META_RULES = re.compile(r"^kvcat-meta/[^/]+/RULES$")
_META_PROBE = re.compile(
    r"^kvcat-meta/[^/]+/_probe/[0-9a-f]{16}$")
_META_FROZEN = re.compile(
    r"^kvcat-meta/[^/]+/v1-frozen/[0-9a-f]{16}/.+$")

_DATA_ROW = re.compile(
    r"^kv/[0-9a-f]{16}/[0-9a-f]{2}/[0-9a-f]{2}/[0-9a-f]{64}-g[0-9]+.kv$")
_DATA_PROBE = re.compile(r"^kv/_kvs3_probe/[0-9a-f]{16}$")
_DATA_NS = re.compile(r"^_ns/[0-9a-f]{16}.json$")
_DATA_SEG2 = re.compile(
    r"^seg2/[0-9a-f]{16}/[0-9a-f]{2}/[0-9a-f]{2}/"
    r"[0-9]{13}-[0-9a-f]{16}-[0-9a-f]{8}-[0-9]+\.seg$")
_DATA_SEG_V1 = re.compile(r"^seg/[0-9a-f]{16}/.+\.seg$")


def normalize_action(action: str | None) -> str | None:
    if action is None:
        return None
    a = str(action)
    if a in AWS_TO_SHORT:
        return AWS_TO_SHORT[a]
    if a.startswith("s3:"):
        a = a[3:]
    if a in ACTIONS:
        return a
    if a in ("GetObject", "PutObject", "DeleteObject", "ListBucket",
             "AbortMultipartUpload"):
        return AWS_TO_SHORT[a]
    return None


def classify_key(key: str, bucket: str | None = None, action: str | None = None,
                 ns16: str | None = None,
                 meta_bucket: str = META_BUCKET_DEFAULT) -> str:
    """Classify an S3 object key into a §3.1 key family.

    `bucket` is the concrete bucket name; when given, meta-only families are
    rejected on data buckets and vice versa.  `action` is accepted for callers
    that classify bucket-level operations: an empty key with ListBucket returns
    `bucket-list-data` or `bucket-list-meta`.  Unmatched keys return
    `UNKNOWN`.
    """
    key = key or ""
    short = normalize_action(action)
    if not key:
        if short == "List" and bucket is not None:
            return BUCKET_LIST_META if bucket == meta_bucket else BUCKET_LIST_DATA
        return "UNKNOWN"

    meta = bucket == meta_bucket if bucket is not None else None
    is_data_bucket = bucket is not None and bucket != meta_bucket

    def expect(kind: str) -> bool:
        if bucket is None:
            return True
        return (kind == "meta") == bool(meta)

    # Data-bucket key models.
    if _DATA_PROBE.match(key):
        return "probe" if expect("data") else "UNKNOWN"
    m = _DATA_ROW.match(key)
    if m:
        if ns16 is not None and m.group(0).split("/")[1] != ns16:
            return "UNKNOWN"
        return "row" if expect("data") else "UNKNOWN"
    m = _DATA_NS.match(key)
    if m:
        if ns16 is not None and key.split("/")[1].split(".")[0] != ns16:
            return "UNKNOWN"
        return "ns-descriptor" if expect("data") else "UNKNOWN"
    if _DATA_SEG2.match(key):
        return "seg2" if expect("data") else "UNKNOWN"
    if _DATA_SEG_V1.match(key):
        return "seg-v1" if expect("data") else "UNKNOWN"

    # Metadata-bucket key models.
    if not expect("meta"):
        return "UNKNOWN"
    if key in ("_epoch.json", "kvcat-meta/_epoch.json"):
        return "epoch-legacy"
    if _META_EPOCH.match(key):
        return "epoch"
    if _META_LEASE.match(key):
        return "lease"
    if _META_RULES.match(key):
        return "rules"
    if _META_PROBE.match(key):
        return "meta-probe"
    if _META_FROZEN.match(key):
        return "v1-frozen"
    if _META_V2_SNAP.match(key):
        return "meta-v2-snap"
    if _META_V2_STATE.match(key):
        return "meta-v2-state"
    if _META_V2_OTHER.match(key):
        return "meta-v2-state"  # other v2 directory objects share the grant
    if _META_SNAP_NEW.match(key) or _META_SNAP_OLD.match(key):
        return "meta-snap-v1"
    if _META_STATE.match(key) or _META_STATE_OLD.match(key):
        return "meta-state-v1"
    if _META_WAL.match(key):
        return "meta-wal-v1"
    return "UNKNOWN"


def family(family_id: str) -> KeyFamily:
    return FAMILY_BY_ID[family_id]


def account_allows(family_id: str, account: str, action: str,
                   *, migrate_epoch: bool = False,
                   release: str | None = None) -> bool:
    """Return whether §3.1 allows `account` to perform `action` on family."""
    fam = FAMILY_BY_ID.get(family_id)
    if fam is None:
        return False
    short = normalize_action(action)
    if short is None:
        return False
    if release is not None and release_rank(fam.since) > release_rank(release):
        # Grant may still exist in a wildcard policy for future families; the
        # matrix check filters by release separately.  Here report the §3.1
        # grant itself.
        pass
    if short == "List":
        return fam.bucket_kind == "data" or account == "kvcat"
    if account == "engine":
        return short in fam.engine
    if account == "kvcat":
        if migrate_epoch and fam.migrate_kvcat is not None:
            return short in fam.migrate_kvcat
        return short in fam.kvcat
    raise ValueError(account)


def _release_tuple(rel: str) -> tuple[int, ...]:
    body = rel.removeprefix("R")
    return tuple(int(x) for x in body.split("."))


def release_rank(rel: str) -> tuple[int, ...]:
    return _release_tuple(rel)


def families_for_release(release: str = "R5.0") -> list[KeyFamily]:
    r = release_rank(release)
    return [f for f in KEY_FAMILIES if release_rank(f.since) <= r]


def expected_cells(account: str, *, release: str = "R5.0",
                   migrate_epoch: bool = False) -> list[dict]:
    """Return allow/deny cells (family x action) for the release."""
    cells = []
    for fam in families_for_release(release):
        for action in ACTIONS:
            allowed = account_allows(fam.id, account, action,
                                     migrate_epoch=migrate_epoch)
            cells.append({
                "family": fam.id,
                "account": account,
                "action": action,
                "bucket_kind": fam.bucket_kind,
                "allowed": allowed,
                "since": fam.since,
            })
    return cells


def allowed_object_cells(account: str, *, release: str = "R5.0") -> set[tuple[str, str, str]]:
    """(account, short_action, family) allowed cells excluding ListBucket."""
    out = set()
    for cell in expected_cells(account, release=release):
        if cell["allowed"] and cell["action"] != "List":
            out.add((account, cell["action"], cell["family"]))
    return out


def all_allowed_object_cells(*, release: str = "R5.0") -> set[tuple[str, str, str]]:
    return (allowed_object_cells("engine", release=release)
            | allowed_object_cells("kvcat", release=release))


def sample_key(family_id: str, bucket: str = DATA_BUCKET_DEFAULT) -> str:
    """Concrete sample key for a family, replacing the bucket placeholder."""
    fam = FAMILY_BY_ID[family_id]
    return fam.key.replace(DATA_BUCKET_DEFAULT, bucket)
