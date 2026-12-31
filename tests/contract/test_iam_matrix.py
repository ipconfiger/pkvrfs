"""SE-01 IAM least-privilege matrix over R5_DEV_PLAN §3.1 key families."""
from __future__ import annotations

from pathlib import Path

import pytest

from support.iam_eval import (
    ACTIONS,
    DATA_BUCKET,
    KEY_FAMILIES,
    META_BUCKET,
    arn,
    evaluate_account,
    evaluate_matrix,
    has_list_bucket_prefix_condition,
    load_policy,
    policy_allows,
    with_migrate_epoch,
)

ROOT = Path(__file__).resolve().parents[2]
INSTANCE = ROOT / "deploy" / "iam" / "instance-policy.json"
KVCAT = ROOT / "deploy" / "iam" / "kvcat-policy.json"


@pytest.fixture(scope="module")
def policies():
    return {
        "engine": load_policy(INSTANCE),
        "kvcat": load_policy(KVCAT),
    }


def test_policy_versions_and_list_bucket_without_prefix(policies):
    for policy in policies.values():
        assert policy["Version"] == "2012-10-17"
        assert not has_list_bucket_prefix_condition(policy)


@pytest.mark.parametrize("account,path", [
    ("engine", INSTANCE), ("kvcat", KVCAT),
])
def test_iam_matrix_matches_section_3_1(account, path):
    import sys
    if str(ROOT / "ci") not in sys.path:
        sys.path.insert(0, str(ROOT / "ci"))
    import gen_iam

    policy = load_policy(path)
    reg = gen_iam.load_registry(ROOT / "ci" / "keyspace.toml")
    fams = {f["id"]: f for f in reg["family"]}
    cells = evaluate_account(policy, account)
    mismatches = []
    for cell in cells:
        fam = fams[cell["family"]]
        if cell["action"] == "List":
            expected = fam.get("bucket") == "data" or account == "kvcat"
        else:
            expected = cell["action"] in fam.get(account, [])
        if cell["allowed"] != expected:
            mismatches.append({**cell, "expected": expected})
    assert mismatches == [], f"{account} policy matrix mismatches: {mismatches}"


def test_matrix_covers_every_family_and_action(policies):
    for account, policy in policies.items():
        cells = evaluate_account(policy, account)
        assert {c["family"] for c in cells} == {f.id for f in KEY_FAMILIES}
        for family in KEY_FAMILIES:
            fam_cells = [c for c in cells if c["family"] == family.id]
            assert {c["action"] for c in fam_cells} == set(ACTIONS)


def test_bucket_list_grants(policies):
    # Both accounts retain ListBucket on data buckets (404 vs 403 distinction).
    assert policy_allows(policies["engine"], "s3:ListBucket", arn(DATA_BUCKET))
    assert policy_allows(policies["kvcat"], "s3:ListBucket", arn(DATA_BUCKET))
    # Only kvcat may list the metadata bucket.
    assert policy_allows(policies["kvcat"], "s3:ListBucket", arn(META_BUCKET))
    assert not policy_allows(policies["engine"], "s3:ListBucket", arn(META_BUCKET))


def test_no_extra_kvcat_or_instance_writes_and_no_segments(policies):
    engine = policies["engine"]
    kvcat = policies["kvcat"]
    # kvcat no longer writes rows or namespace descriptors; engine cannot mutate meta.
    assert not policy_allows(kvcat, "s3:PutObject",
                             arn(DATA_BUCKET, "kv/ns/00/00/hash-g0.kv"))
    assert not policy_allows(kvcat, "s3:PutObject",
                             arn(DATA_BUCKET, "_ns/0123456789abcdef.json"))
    assert not policy_allows(engine, "s3:PutObject",
                             arn(META_BUCKET, "_epoch/kv-tier1.json"))
    assert not policy_allows(engine, "s3:GetObject",
                             arn(META_BUCKET, "_epoch/kv-tier1.json"))
    # C028: legacy seg/* is opt-in and writable/deletable by the engine only;
    # seg2 and kvcat seg/* access stay denied in R5.0.
    seg_key = arn(DATA_BUCKET, "seg/0123456789abcdef/00/00/1.seg")
    assert policy_allows(engine, "s3:PutObject", seg_key)
    assert policy_allows(engine, "s3:DeleteObject", seg_key)
    assert not policy_allows(engine, "s3:GetObject", seg_key)
    for policy in (engine, kvcat):
        for key in ("seg/0123456789abcdef/00/00/1.seg",
                    "seg2/0123456789abcdef/00/00/x.seg"):
            for name in ("Get", "Put", "Delete", "Abort"):
                if policy is engine and key.startswith("seg/"):
                    continue
                assert not policy_allows(policy, ACTIONS[name], arn(DATA_BUCKET, key))


def test_c027_engine_abort_multipart_on_row_keys_only(policies):
    engine = policies["engine"]
    kvcat = policies["kvcat"]
    row = arn(DATA_BUCKET, "kv/0123456789abcdef/00/00/" + "0" * 64 + "-g0.kv")
    assert policy_allows(engine, "s3:PutObject", row)
    assert policy_allows(engine, "s3:AbortMultipartUpload", row)
    assert not policy_allows(kvcat, "s3:AbortMultipartUpload", row)
    # Abort is not granted on metadata/snapshot keys.
    assert not policy_allows(engine, "s3:AbortMultipartUpload",
                             arn(META_BUCKET, "kvcat-meta/kv-tier1/LEASE"))


def test_lease_and_rules_delete_explicitly_denied(policies):
    kvcat = policies["kvcat"]
    for name in ("LEASE", "RULES"):
        key = f"kvcat-meta/{DATA_BUCKET}/{name}"
        assert policy_allows(kvcat, "s3:GetObject", arn(META_BUCKET, key))
        assert policy_allows(kvcat, "s3:PutObject", arn(META_BUCKET, key))
        assert not policy_allows(kvcat, "s3:DeleteObject", arn(META_BUCKET, key))


def test_legacy_snapshot_key_is_explicitly_authorized(policies):
    # C214: the engine fallback probes kvcat-meta/{ns16}/snap-latest; the IAM
    # registry grants it via the meta-snap-v1 wildcard so the 403 observed by
    # the tap is only the allowed missing-object 403, not a policy denial.
    legacy = arn(META_BUCKET, "kvcat-meta/0123456789abcdef/snap-latest")
    new = arn(META_BUCKET, f"kvcat-meta/{DATA_BUCKET}/0123456789abcdef/snap-latest")
    for policy in (policies["engine"], policies["kvcat"]):
        assert policy_allows(policy, "s3:GetObject", new)
        assert policy_allows(policy, "s3:GetObject", legacy)
    # kvcat keeps explicit Deny for LEASE/RULES only; legacy snapshot is readable.
    assert not policy_allows(policies["kvcat"], "s3:DeleteObject",
                             arn(META_BUCKET, f"kvcat-meta/{DATA_BUCKET}/LEASE"))


def test_meta_state_delete_granted_and_legacy_epoch_is_migrate_only(policies):
    kvcat = policies["kvcat"]
    assert policy_allows(kvcat, "s3:DeleteObject",
                         arn(META_BUCKET, f"kvcat-meta/{DATA_BUCKET}/ns/snap-latest"))
    assert not policy_allows(kvcat, "s3:GetObject", arn(META_BUCKET, "_epoch.json"))
    migrated = with_migrate_epoch(kvcat, META_BUCKET)
    assert policy_allows(migrated, "s3:GetObject", arn(META_BUCKET, "_epoch.json"))
    assert evaluate_matrix(migrated, "kvcat", migrate_epoch=True) == []
