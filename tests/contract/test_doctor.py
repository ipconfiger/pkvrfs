"""EN-13 doctor framework checks: injected failures, budget, redaction."""
from __future__ import annotations

import datetime as dt
import importlib.util
import json
import os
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


def test_missing_inputs_are_explicit_skips_not_false_ok():
    for attr, check_id in (
        ("remote_build", "build"),
        ("numa", "numa"),
        ("rdma", "rdma_timeout"),
        ("read_latency_p99_ms", "read_latency"),
        ("read_throughput", "read_throughput"),
    ):
        ctx = base_ctx()
        setattr(ctx, attr, None)
        f = by_id(doctor.run(ctx, budget_s=60))[check_id]
        assert f.level == "SKIP", (attr, f)
    # shm without configured cpu_bytes_to_use must be SKIP, not OK.
    ctx = base_ctx()
    ctx.cpu_bytes_to_use = None
    f = by_id(doctor.run(ctx, budget_s=60))["shm"]
    assert f.level == "SKIP", f
    ctx.cpu_bytes_to_use = 0
    assert by_id(doctor.run(ctx, budget_s=60))["shm"].level == "SKIP"
    # Partial NUMA/rdma inputs skip instead of comparing None == None.
    ctx = base_ctx()
    ctx.numa = {"endpoint_node": None, "cpu_node": None}
    assert by_id(doctor.run(ctx, budget_s=60))["numa"].level == "SKIP"
    ctx = base_ctx()
    ctx.rdma = {"mode": "on", "timeout_a": 60, "timeout_b": None}
    assert by_id(doctor.run(ctx, budget_s=60))["rdma_timeout"].level == "SKIP"
    ctx = base_ctx()
    ctx.nic = {"speed_bytes_per_s": None, "link_bytes_per_s": 1, "mtu": 9000}
    assert by_id(doctor.run(ctx, budget_s=60))["nic"].level == "SKIP"


def _fake_read_text(path: str) -> str:
    if path == "/proc/cpuinfo":
        return "flags\t: fpu avx2\n"
    if path.endswith("/speed"):
        return "100000\n"
    if path.endswith("/mtu"):
        return "9000\n"
    if path == "/proc/sys/net/core/rmem_max":
        return "268435456\n"
    if path == "/proc/sys/net/ipv4/tcp_rmem":
        return "4096 131072 134217728\n"
    raise OSError(path)


def test_real_context_populates_probes_from_config_http_s3(tmp_path, monkeypatch):
    cfgp = tmp_path / "vllm-config.json"
    cfgp.write_text(json.dumps({
        "kv_connector_extra_config": {
            "cpu_bytes_to_use": 5000,
            "secondary_tiers": [{
                "type": "RustFSKVTier",
                "io": {"cpu_list": "0-1"},
                "rdma": {"mode": "rdma", "transfer_timeout_ms": 60000},
            }],
        },
    }), encoding="utf-8")
    credsf = tmp_path / "creds.json"
    credsf.write_text(json.dumps({"access_key_id": "ak", "secret_access_key": "sk"}),
                      encoding="utf-8")
    os.chmod(credsf, 0o600)
    monkeypatch.setattr(doctor, "READ_LATENCY_BUDGET_S", 0.05)
    monkeypatch.setattr(doctor, "READ_THROUGHPUT_BUDGET_S", 0.05)
    monkeypatch.setattr(doctor, "READ_THROUGHPUT_PHASES", ((2, 0.01), (2, 0.01)))
    monkeypatch.setattr(doctor, "READ_LATENCY_GETS", 3)
    monkeypatch.setattr(doctor, "_default_route_iface", lambda: "eth0")
    monkeypatch.setattr(doctor, "_nic_numa_node", lambda iface: 0)
    monkeypatch.setattr(doctor, "_cpu_numa_node", lambda cpu: 0)
    monkeypatch.setattr(doctor, "_read_text", _fake_read_text)
    monkeypatch.setattr(doctor.os, "statvfs",
                        lambda p: SimpleNamespace(f_bavail=10, f_frsize=100))
    monkeypatch.delenv("RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS", raising=False)
    date_hdr = dt.datetime.now(dt.timezone.utc).strftime("%a, %d %b %Y %H:%M:%S GMT")

    class FakeReal(doctor.RealContext):
        def __init__(self, args):
            self._cond_calls = 0
            super().__init__(args)

        def _http(self, method, url, headers=None, body=None):
            if url.endswith("/v1/healthz"):
                return 200, {"date": date_hdr}, b""
            if url.endswith("/metrics"):
                return 200, {}, (
                    b'kvs3_kvcat_build_info{build_id="abc"} 1\n'
                    b"get_permits_total 10\nput_permits_total 5\n")
            return 404, {}, b""

        def _s3(self, method, bucket, key="", query="", extra=None, body=b"",
                ak=None, sk=None):
            hdr = {k.lower(): v for k, v in (extra or {}).items()}
            if method == "HEAD":
                return 200, {"date": date_hdr}, b""
            if ak == "minioadmin" or sk == "wrong":
                return 403, {}, b""
            if method == "GET" and key == "" and "max-keys=64" in query:
                return 200, {}, (
                    b'<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">'
                    b"<Contents><Key>kv/a.kv</Key></Contents></ListBucketResult>")
            if method == "GET" and key == "":
                return 200, {}, b"<ListBucketResult/>"
            if method == "GET" and key.startswith("kvcat-meta/"):
                return 403, {}, b""
            if method == "GET" and key in ("kv/_kvs3_probe/missing",
                                           "kv/_kvs3_probe/missingcond"):
                return 404, {}, b""
            if method == "PUT":
                if "if-none-match" in hdr:
                    self._cond_calls += 1
                    return (200 if self._cond_calls == 1 else 412), {}, b""
                if "if-match" in hdr:
                    return 404, {}, b""
                return 200, {}, b""
            if method == "GET":
                return 200, {}, b"x" * 4096
            return 404, {}, b""

    args = doctor.build_parser().parse_args([
        "--endpoint", "http://s3:9000", "--bucket", "kv-tier1",
        "--meta-bucket", "kvcat-meta", "--creds-file", str(credsf),
        "--config", str(cfgp), "--kvcat-url", "http://kvcat:7070",
        "--region", "us-east-1", "--role", "edge", "--build-id", "abc",
        "--link-bytes-per-s", "1", "--budget-s", "5",
    ])
    ctx = FakeReal(args)
    assert ctx.cfg_error is None
    assert ctx.local_build == "abc" and ctx.remote_build == "abc"
    assert ctx.cpu_bytes_to_use == 5000
    assert ctx.shm_bytes == 1000
    assert ctx.numa == {"endpoint_node": 0, "cpu_node": 0, "iface": "eth0", "cpu": 0}
    assert ctx.rdma == {"mode": "on", "timeout_a": 60.0, "timeout_b": 60.0}
    assert ctx.read_latency_p99_ms is not None
    assert ctx.read_throughput and ctx.read_throughput["empty"] is False
    assert ctx.kvcat["ready"] is True
    assert ctx.permits == {"read": 10, "put": 5}
    findings = by_id(doctor.run(ctx, budget_s=60))
    assert findings["build"].level == "OK"
    assert findings["numa"].level == "OK"
    assert findings["rdma_timeout"].level == "OK"
    assert findings["read_latency"].level == "OK"
    assert findings["read_throughput"].level == "OK"
    assert findings["shm"].level == "FAIL"
    assert findings["shm"].value == {"shm": 1000, "need": 5000}
    # Empty bucket is an explicit read_throughput SKIP.
    class EmptyReal(FakeReal):
        def _s3(self, method, bucket, key="", query="", extra=None, body=b"",
                ak=None, sk=None):
            if method == "GET" and key == "" and "max-keys=64" in query:
                return 200, {}, b"<ListBucketResult/>"
            return super()._s3(method, bucket, key, query, extra, body, ak, sk)
    ectx = EmptyReal(args)
    assert ectx.read_throughput and ectx.read_throughput["empty"] is True
    assert doctor.check_read_throughput(ectx, 1.0).level == "SKIP"
