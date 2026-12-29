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
    policy = load_policy(path)
    mismatches = evaluate_matrix(policy, account)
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
    # No seg/seg2 object permissions are granted in R5.0 (bucket ListBucket is separate).
    for policy in (engine, kvcat):
        for key in ("seg/a/b/x.seg", "seg2/a/b/x.seg"):
            for name in ("Get", "Put", "Delete", "Abort"):
                assert not policy_allows(policy, ACTIONS[name], arn(DATA_BUCKET, key))


def test_lease_and_rules_delete_explicitly_denied(policies):
    kvcat = policies["kvcat"]
    for name in ("LEASE", "RULES"):
        key = f"kvcat-meta/{DATA_BUCKET}/{name}"
        assert policy_allows(kvcat, "s3:GetObject", arn(META_BUCKET, key))
        assert policy_allows(kvcat, "s3:PutObject", arn(META_BUCKET, key))
        assert not policy_allows(kvcat, "s3:DeleteObject", arn(META_BUCKET, key))


def test_meta_state_delete_granted_and_legacy_epoch_is_migrate_only(policies):
    kvcat = policies["kvcat"]
    assert policy_allows(kvcat, "s3:DeleteObject",
                         arn(META_BUCKET, f"kvcat-meta/{DATA_BUCKET}/ns/snap-latest"))
    assert not policy_allows(kvcat, "s3:GetObject", arn(META_BUCKET, "_epoch.json"))
    migrated = with_migrate_epoch(kvcat, META_BUCKET)
    assert policy_allows(migrated, "s3:GetObject", arn(META_BUCKET, "_epoch.json"))
    assert evaluate_matrix(migrated, "kvcat", migrate_epoch=True) == []
