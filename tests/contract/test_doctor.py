"""EN-13 doctor framework checks: injected failures, budget, redaction."""
from __future__ import annotations

import importlib.util
import sys
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("kvs3_doctor", ROOT / "scripts" / "kvs3_doctor.py")
doctor = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
# Python 3.14 dataclasses resolve ANSI annotations through sys.modules.
sys.modules[SPEC.name] = doctor
SPEC.loader.exec_module(doctor)


def base_ctx():
    return SimpleNamespace(
        secrets=["AKIA_TEST_SECRET", "super-secret-key"],
        cfg_error=None,
        local_build="abc123",
        remote_build="abc123",
        local_time=1_000_000.0,
        s3_date=1_000_000.0,
        kvcat_date=1_000_000.0,
        iam={"list": 200, "missing_get": 404, "probe_put": 200, "lease_get": 403},
        creds={"mode": 0o600, "owner_ok": True, "default_status": 403, "wrong_status": 403},
        nic={"speed_bytes_per_s": 100_000_000_000, "link_bytes_per_s": 10_000_000_000,
             "mtu": 9000},
        numa={"endpoint_node": 0, "cpu_node": 0},
        sysctl={"rmem_max": 268435456, "tcp_rmem": [4096, 131072, 134217728]},
        shm_bytes=100,
        cpu_bytes_to_use=50,
        madv_populate_write=True,
        cpu_has_avx2=True,
        permits={"read": 56, "put": 28},
        rdma={"mode": "off", "timeout_a": 60, "timeout_b": 60},
        kvcat={"ready": True, "claim_p99_ms": 1.0, "fencing_mode": "ok"},
        conditional={"first": 200, "second": 412, "missing_if_match": 404},
        read_latency_p99_ms=10.0,
        read_throughput={"empty": True, "best_bytes_per_s": 0, "link_bytes_per_s": 10},
    )


def by_id(findings):
    return {f.id: f for f in findings}


def test_clean_environment_has_no_fail_or_warn():
    findings = doctor.run(base_ctx(), budget_s=60)
    bad = [f for f in findings if f.level in ("FAIL", "WARN")]
    assert bad == [], bad


def test_injected_failures_report_expected_ids_and_levels():
    cases = [
        ("nic", lambda c: setattr(c, "nic", {"speed_bytes_per_s": 100_000_000_000,
                                             "link_bytes_per_s": 10_000_000_000, "mtu": 1500}),
         "WARN"),
        ("clock_skew", lambda c: setattr(c, "s3_date", c.local_time + 400), "FAIL"),
        ("shm", lambda c: setattr(c, "shm_bytes", 10), "FAIL"),
        ("permits", lambda c: setattr(c, "permits", {"read": 64, "put": 28}), "FAIL"),
        ("creds", lambda c: setattr(c, "creds", {"mode": 0o644, "owner_ok": True,
                                                 "default_status": 200, "wrong_status": 403}),
         "FAIL"),
        ("numa", lambda c: setattr(c, "numa", {"endpoint_node": 1, "cpu_node": 0}), "FAIL"),
        ("rdma_timeout", lambda c: setattr(c, "rdma", {"mode": "on", "timeout_a": 60,
                                                       "timeout_b": 30}), "FAIL"),
        ("kvcat", lambda c: setattr(c, "kvcat", {"ready": False, "claim_p99_ms": None,
                                                 "fencing_mode": "unknown"}), "FAIL"),
    ]
    for expected_id, mutate, expected_level in cases:
        ctx = base_ctx()
        mutate(ctx)
        found = by_id(doctor.run(ctx, budget_s=60))[expected_id]
        assert found.level == expected_level, (expected_id, found)


def test_budget_exhaustion_marks_remaining_skips():
    ctx = base_ctx()
    findings = doctor.run(ctx, budget_s=0.0)
    assert findings and all(f.level == "SKIP" for f in findings)
    assert [f.id for f in findings] == [c.id for c in doctor.CHECKS]


def test_output_redacts_credentials():
    f = doctor.Finding("creds", "FAIL", "bad", "expect", "token AKIA_TEST_SECRET failure")
    text = doctor.render([f], as_json=False, secrets=["AKIA_TEST_SECRET", "super-secret-key"])
    assert "AKIA_TEST_SECRET" not in text and "super-secret-key" not in text
    js = doctor.render([f], as_json=True, secrets=["AKIA_TEST_SECRET", "super-secret-key"])
    assert "AKIA_TEST_SECRET" not in js and "super-secret-key" not in js


def test_check_ids_match_design_set():
    expected = {"cfg", "build", "clock_skew", "iam", "creds", "nic", "numa", "sysctl",
                "shm", "kernel", "cpu", "permits", "rdma_timeout", "kvcat",
                "conditional_write", "read_latency", "read_throughput"}
    assert {c.id for c in doctor.CHECKS} == expected
