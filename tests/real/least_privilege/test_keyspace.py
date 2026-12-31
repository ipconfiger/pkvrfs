"""Unit tests for tests/support/keyspace.py (§3.1 key families and matrix)."""
from __future__ import annotations

import pytest

from support import keyspace
from support import iam_eval


def test_classify_all_section_3_1_families():
    b = "kv-lp"
    m = "kvcat-meta"
    ns = keyspace.NS16
    h = keyspace.HASH64
    inst = keyspace.INST16
    cases = [
        (f"kv/{ns}/00/00/{h}-g0.kv", b, "PutObject", "row"),
        (f"kv/_kvs3_probe/{inst}", b, "GetObject", "probe"),
        (f"_ns/{ns}.json", b, "PutObject", "ns-descriptor"),
        (f"_epoch/{b}.json", m, "PutObject", "epoch"),
        ("_epoch.json", m, "GetObject", "epoch-legacy"),
        (f"kvcat-meta/{b}/{ns}/state-latest.zst", m, "DeleteObject", "meta-state-v1"),
        (f"kvcat-meta/{b}/{ns}/wal/123-1-2.zst", m, "GetObject", "meta-wal-v1"),
        (f"kvcat-meta/{b}/{ns}/snap-latest", m, "GetObject", "meta-snap-v1"),
        (f"kvcat-meta/{ns}/snap-latest", m, "GetObject", "meta-snap-v1"),
        (f"kvcat-meta/{b}/{ns}/v2/state-latest.zst", m, "DeleteObject", "meta-v2-state"),
        (f"kvcat-meta/{b}/{ns}/v2/snap-latest", m, "GetObject", "meta-v2-snap"),
        (f"kvcat-meta/{b}/LEASE", m, "PutObject", "lease"),
        (f"kvcat-meta/{b}/RULES", m, "GetObject", "rules"),
        (f"kvcat-meta/{b}/_probe/{inst}", m, "DeleteObject", "meta-probe"),
        (f"kvcat-meta/{b}/v1-frozen/{ns}/state-latest.zst", m, "GetObject", "v1-frozen"),
        (f"seg2/{ns}/00/00/1700000000000-{inst}-00000000-1.seg", b, "PutObject", "seg2"),
        (f"seg/{ns}/00/00/1.seg", b, "GetObject", "seg-v1"),
    ]
    for key, bucket, action, expected in cases:
        assert keyspace.classify_key(key, bucket, action) == expected, (key, bucket)
        assert keyspace.classify_key(key, action=action) == expected


def test_classify_unknown_and_bucket_kind_checks():
    assert keyspace.classify_key("random/thing", "kv-lp", "GetObject") == "UNKNOWN"
    assert keyspace.classify_key("kv/_kvs3_probe/0123456789abcdef",
                                 "kvcat-meta", "GetObject") == "UNKNOWN"
    assert keyspace.classify_key("kvcat-meta/kv-lp/0123456789abcdef/snap-latest",
                                 "kv-lp", "GetObject") == "UNKNOWN"
    # Bucket-level list has no object key.
    assert keyspace.classify_key("", "kv-lp", "ListBucket") == keyspace.BUCKET_LIST_DATA
    assert keyspace.classify_key("", "kvcat-meta", "ListBucket") == keyspace.BUCKET_LIST_META
    assert keyspace.classify_key("", "kv-lp", "GetObject") == "UNKNOWN"


def test_keyspace_matrix_matches_se01_iam_matrix():
    assert {f.id for f in keyspace.KEY_FAMILIES} == {
        f.id for f in iam_eval.KEY_FAMILIES
    }
    for fam in iam_eval.KEY_FAMILIES:
        for account in ("engine", "kvcat"):
            for action in ("Get", "Put", "Delete", "Abort"):
                expected = action in iam_eval.account_expected(fam, account)
                assert keyspace.account_allows(fam.id, account, action) == expected, (
                    fam.id, account, action)
            expected_list = fam.bucket_kind == "data" or account == "kvcat"
            assert keyspace.account_allows(fam.id, account, "List") == expected_list
    # Migrate epoch affects only the legacy key's kvcat Get.
    assert not keyspace.account_allows("epoch-legacy", "kvcat", "Get")
    assert keyspace.account_allows("epoch-legacy", "kvcat", "Get", migrate_epoch=True)
    assert not keyspace.account_allows("epoch-legacy", "engine", "Get", migrate_epoch=True)


def test_release_filter_and_allowed_cells():
    r50 = {f.id for f in keyspace.families_for_release("R5.0")}
    assert "row" in r50 and "meta-snap-v1" in r50 and "epoch" in r50
    # C216/C028: the authoritative TOML makes these R5.0 families; seg2 stays
    # R5.5 while legacy seg-v1 is an opt-in engine Put/Delete grant.
    assert "lease" in r50 and "meta-v2-state" in r50 and "seg-v1" in r50
    assert "seg2" not in r50
    cells = keyspace.all_allowed_object_cells(release="R5.0")
    assert ("engine", "Put", "row") in cells
    assert ("kvcat", "Delete", "row") in cells
    assert ("engine", "Get", "meta-snap-v1") in cells
    assert ("kvcat", "Get", "ns-descriptor") in cells
    assert ("engine", "Put", "seg-v1") in cells
    assert ("engine", "Delete", "seg-v1") in cells
    assert ("engine", "Get", "seg-v1") not in cells
    # C027: row grant includes AbortMultipartUpload for the RDMA PUT abort
    # path; probe keeps no Abort grant (explicit Deny in the engine policy).
    assert ("engine", "Abort", "row") in cells
    assert ("engine", "Abort", "probe") not in cells
    assert not any(fam == "seg2" for _, _, fam in cells)
    assert ("engine", "Get", "epoch") not in cells
    # No allowed cell is classified as UNKNOWN by its own sample key.
    for fam in keyspace.families_for_release("R5.0"):
        key = keyspace.sample_key(fam.id, "kv-lp")
        bucket = "kv-lp" if fam.bucket_kind == "data" else "kvcat-meta"
        assert keyspace.classify_key(key, bucket, "GetObject") == fam.id
