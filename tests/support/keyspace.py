"""Key-family classification and §3.1 authorization matrix for the EN-09 gate.

This module is the small, test-side stand-in for the EN-25 registry
(`ci/keyspace.toml`).  It intentionally mirrors the R5_DEV_PLAN §3.1 table and
the IAM matrix in tests/support/iam_eval.py so that the recording proxy and the
least-privilege tests classify every S3 key the same way the policies do.
"""
from __future__ import annotations

import re
from dataclasses import dataclass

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


def _family(fid: str, bucket_kind: str, key: str, *, engine=(), kvcat=(),
            since: str = "R5.0", migrate_kvcat=None) -> KeyFamily:
    return KeyFamily(
        id=fid,
        bucket_kind=bucket_kind,
        key=key,
        engine=frozenset(engine),
        kvcat=frozenset(kvcat),
        since=since,
        migrate_kvcat=None if migrate_kvcat is None else frozenset(migrate_kvcat),
        sample=key,
    )


# Keep the family ids/action sets identical to tests/support/iam_eval.py for the
# families shared with the SE-01 contract matrix.  "since" follows the EN-25
# registry design: only families available at the current R5.0 release are
# required to have observed allow cells in LP-10.
KEY_FAMILIES = [
    _family("row", "data",
            f"kv/{NS16}/00/00/{HASH64}-g0.kv",
            engine=("Get", "Put"), kvcat=("Get", "Delete"), since="R5.0"),
    _family("probe", "data",
            f"kv/_kvs3_probe/{INST16}",
            engine=("Get", "Put"), kvcat=("Get", "Delete"), since="R5.0"),
    _family("ns-descriptor", "data",
            f"_ns/{NS16}.json",
            engine=("Get", "Put"), kvcat=("Get",), since="R5.0"),
    _family("epoch", "meta",
            f"_epoch/{DATA_BUCKET_DEFAULT}.json",
            kvcat=("Get", "Put"), since="R5.0"),
    _family("epoch-legacy", "meta",
            "_epoch.json",
            kvcat=(), since="R5.0", migrate_kvcat=("Get",)),
    _family("meta-state-v1", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/{NS16}/state-latest.zst",
            kvcat=("Get", "Put", "Delete"), since="R5.0"),
    _family("meta-wal-v1", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/{NS16}/wal/000001.zst",
            kvcat=("Get", "Put", "Delete"), since="R5.0"),
    _family("meta-snap-v1", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/{NS16}/snap-latest",
            engine=("Get",), kvcat=("Get", "Put", "Delete"), since="R5.0"),
    _family("meta-v2-state", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/{NS16}/v2/state-latest.zst",
            kvcat=("Get", "Put", "Delete"), since="R5.1"),
    _family("meta-v2-snap", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/{NS16}/v2/snap-latest",
            engine=("Get",), kvcat=("Get", "Put", "Delete"), since="R5.1"),
    _family("lease", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/LEASE",
            kvcat=("Get", "Put"), since="R5.2"),
    _family("rules", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/RULES",
            kvcat=("Get", "Put"), since="R5.3"),
    _family("meta-probe", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/_probe/{INST16}",
            kvcat=("Get", "Put", "Delete"), since="R5.2"),
    _family("v1-frozen", "meta",
            f"kvcat-meta/{DATA_BUCKET_DEFAULT}/v1-frozen/{NS16}/state-latest.zst",
            kvcat=("Get", "Put", "Delete"), since="R5.2"),
    _family("seg2", "data",
            f"seg2/{NS16}/00/00/1700000000000-{INST16}-00000000-1.seg",
            since="R5.5"),
    _family("seg-v1", "data",
            f"seg/{NS16}/00/00/1.seg",
            since="R5.5"),
]

FAMILY_BY_ID = {f.id: f for f in KEY_FAMILIES}

# Allowed cells with no production caller in the R5.0 gate.  LP-06/LP-07
# exercise every other R5.0 allow cell; kvcat deliberately never reads `_ns/`
# (rebuild is AV-12), and the wildcard-covered probe/own-snapshot cells have no
# caller on the kvcat side in current code.
NO_CURRENT_CALLER = {
    ("kvcat", "Get", "ns-descriptor"),
    ("kvcat", "Get", "probe"),
    ("kvcat", "Delete", "probe"),
    ("kvcat", "Get", "meta-snap-v1"),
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
    if key == "_epoch.json":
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
