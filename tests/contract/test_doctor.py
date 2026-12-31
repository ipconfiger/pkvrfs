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
    from conftest import tier_cfg_dict
    credsf = tmp_path / "creds.json"
    credsf.write_text(json.dumps({"access_key_id": "ak", "secret_access_key": "sk"}),
                      encoding="utf-8")
    os.chmod(credsf, 0o600)
    tier = tier_cfg_dict(str(credsf))
    tier["io"] = {"threads": 1, "cpu_list": "0-1"}
    tier["rdma"] = {"mode": "rdma", "transfer_timeout_ms": 60000}
    tier["features"] = {"rdma_unsafe": True}
    cfgp = tmp_path / "vllm-config.json"
    cfgp.write_text(json.dumps({
        "kv_connector": "OffloadingConnector",
        "kv_role": "kv_both",
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {
            "spec_name": "TieringOffloadingSpec",
            "cpu_bytes_to_use": 5000,
            "secondary_tiers": [tier],
        },
    }), encoding="utf-8")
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
            if url.endswith("/v1/readyz"):
                return 200, {}, json.dumps({"ready": True, "degraded": []}).encode()
            if url.endswith("/metrics"):
                return 200, {}, (
                    b'kvs3_kvcat_build_info{build_id="abc"} 1\n'
                    b"get_permits_total 10\nput_permits_total 5\n"
                    b"kvs3_kvcat_fencing_mode 1\n"
                    b'kvs3_kvcat_http_request_seconds_bucket{route="/v1/ns/{ns}/claim",le="500"} 100\n'
                    b'kvs3_kvcat_http_request_seconds_bucket{route="/v1/ns/{ns}/claim",le="+Inf"} 100\n')
            if url.endswith("/v1/healthz"):
                return 200, {"date": date_hdr}, b""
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


def _recording_real(monkeypatch, tmp_path, extra_args=None, kvcat_urls=None):
    from conftest import tier_cfg_dict
    credsf = tmp_path / "creds.json"
    credsf.write_text(json.dumps({"access_key_id": "ak", "secret_access_key": "sk"}),
                      encoding="utf-8")
    os.chmod(credsf, 0o600)
    date_hdr = dt.datetime.now(dt.timezone.utc).strftime("%a, %d %b %Y %H:%M:%S GMT")

    class RecReal(doctor.RealContext):
        def __init__(self, args):
            self.s3_calls = []
            self.http_calls = []
            self._cond_puts = 0
            super().__init__(args)

        def _http(self, method, url, headers=None, body=None):
            self.http_calls.append((method, url))
            if url.endswith("/v1/readyz"):
                return 200, {"date": date_hdr}, json.dumps(
                    {"ready": True, "degraded": []}).encode()
            if url.endswith("/metrics"):
                return 200, {}, (
                    b'kvs3_kvcat_build_info{build_id="abc"} 1\n'
                    b"kvs3_kvcat_fencing_mode 1\n"
                    b'kvs3_kvcat_http_request_seconds_bucket{route="/v1/ns/{ns}/claim",le="500"} 100\n'
                    b'kvs3_kvcat_http_request_seconds_bucket{route="/v1/ns/{ns}/claim",le="+Inf"} 100\n'
                    b"kvs3_kvcat_get_permits_total 30\n"
                    b"kvs3_kvcat_put_permits_total 15\n")
            return 404, {}, b""

        def _s3(self, method, bucket, key="", query="", extra=None, body=b"",
                ak=None, sk=None):
            hdr = {k.lower(): v for k, v in (extra or {}).items()}
            self.s3_calls.append((method, bucket, key, hdr, ak, sk))
            if method == "HEAD":
                return 200, {"date": date_hdr}, b""
            if ak == "minioadmin" or sk == "wrong":
                return 403, {}, b""
            if method == "GET" and key == "kv/_kvs3_probe/missing":
                return 404, {}, b""
            if method == "GET" and key.startswith("kvcat-meta/"):
                return 403, {}, b""
            if method == "PUT":
                if "if-none-match" in hdr:
                    self._cond_puts += 1
                    return (200 if self._cond_puts == 1 else 412), {}, b""
                if "if-match" in hdr:
                    return 404, {}, b""
                return 200, {}, b""
            return 200, {}, b""

    argv = [
        "--endpoint", "http://s3:9000", "--bucket", "kv-tier1",
        "--meta-bucket", "kvcat-meta", "--creds-file", str(credsf),
        "--region", "us-east-1", "--role", "edge", "--build-id", "abc",
        "--link-bytes-per-s", "1", "--budget-s", "5",
    ]
    for u in (kvcat_urls or []):
        argv.extend(["--kvcat-url", u])
    if extra_args:
        argv.extend(extra_args)
    return RecReal(doctor.build_parser().parse_args(argv))


def test_c188_conditional_probe_key_distinct_from_iam_probe(monkeypatch, tmp_path):
    ctx = _recording_real(monkeypatch, tmp_path)
    iam_puts = [c for c in ctx.s3_calls
                if c[0] == "PUT" and c[3].get("if-none-match") is None
                and c[3].get("if-match") is None and c[2].startswith("kv/_kvs3_probe/")]
    cond_puts = [c for c in ctx.s3_calls if c[0] == "PUT" and "if-none-match" in c[3]]
    assert iam_puts and cond_puts
    assert cond_puts[0][2] != iam_puts[0][2]
    assert cond_puts[0][2] == cond_puts[1][2]
    assert ctx.conditional == {"first": 200, "second": 412, "missing_if_match": 404}
    assert by_id(doctor.run(ctx, budget_s=60))["conditional_write"].level == "OK"


def test_c189_sigv4_canonical_path_matches_request_url(monkeypatch, tmp_path):
    ctx = doctor.RealContext.__new__(doctor.RealContext)
    ctx.endpoint = "http://s3:9000"
    ctx.host = "s3:9000"
    ctx.ak = "ak"
    ctx.sk = "sk"
    ctx.region = "us-east-1"
    ctx._deadline = 1e18
    paths = []
    urls = []
    real_sign = doctor._s3_sign

    def spy(method, host, path, query, headers, body, ak, sk, region="us-east-1"):
        paths.append(path)
        return real_sign(method, host, path, query, headers, body, ak, sk, region)

    def http_spy(method, url, headers=None, body=None):
        urls.append(url)
        return 200, {}, b""

    monkeypatch.setattr(doctor, "_s3_sign", spy)
    ctx._http = http_spy
    doctor.RealContext._s3(ctx, "HEAD", "kv-tier1", "")
    doctor.RealContext._s3(ctx, "GET", "kv-tier1", "")
    doctor.RealContext._s3(ctx, "GET", "kv-tier1", "kv/a.kv")
    assert paths == ["/kv-tier1", "/kv-tier1", "/kv-tier1/kv/a.kv"]
    assert urls == [
        "http://s3:9000/kv-tier1",
        "http://s3:9000/kv-tier1",
        "http://s3:9000/kv-tier1/kv/a.kv",
    ]


def test_c190_kvcat_readyz_p99_and_fencing():
    ctx = base_ctx()
    ctx.kvcat = {"ready": None, "claim_p99_ms": None, "fencing_mode": "unknown"}
    assert doctor.check_kvcat(ctx, 1.0).level == "SKIP"
    ctx.kvcat = {"ready": False, "claim_p99_ms": None, "fencing_mode": "unknown"}
    assert doctor.check_kvcat(ctx, 1.0).level == "FAIL"
    ctx.kvcat = {"ready": True, "claim_p99_ms": 15.0, "fencing_mode": "ok"}
    assert doctor.check_kvcat(ctx, 1.0).level == "FAIL"
    ctx.kvcat = {"ready": True, "claim_p99_ms": 1.0, "fencing_mode": "degraded"}
    assert doctor.check_kvcat(ctx, 1.0).level == "WARN"
    ctx.kvcat = {"ready": True, "claim_p99_ms": None, "fencing_mode": "ok"}
    assert doctor.check_kvcat(ctx, 1.0).level == "OK"
    ctx.kvcat = {"ready": True, "claim_p99_ms": None, "fencing_mode": "unknown"}
    assert doctor.check_kvcat(ctx, 1.0).level == "SKIP"


def test_c190_collect_kvcat_uses_readyz_and_metrics(monkeypatch, tmp_path):
    ctx = _recording_real(monkeypatch, tmp_path, kvcat_urls=["http://k1:7070"])
    assert ctx.kvcat["ready"] is True
    assert ctx.kvcat["claim_p99_ms"] == 0.5
    assert ctx.kvcat["fencing_mode"] == "ok"

    class Down(doctor.RealContext):
        pass

    # readyz 503 must fail even if healthz would return 200.
    class FailReady(type(ctx)):
        def _http(self, method, url, headers=None, body=None):
            if url.endswith("/v1/readyz"):
                return 503, {}, json.dumps(
                    {"ready": False, "reasons": ["loading"]}).encode()
            if url.endswith("/metrics"):
                return 200, {}, b"kvs3_kvcat_fencing_mode 2\n"
            return 200, {}, b""

    ctx2 = FailReady(doctor.build_parser().parse_args([
        "--creds-file", str(tmp_path / "creds.json"), "--kvcat-url", "http://k:7070",
        "--role", "edge",
    ]))
    assert ctx2.kvcat["ready"] is False
    assert ctx2.kvcat["fencing_mode"] == "degraded"
    assert doctor.check_kvcat(ctx2, 1.0).level == "FAIL"


def test_c191_multiple_kvcat_urls_sum_permits(monkeypatch, tmp_path):
    ctx = _recording_real(
        monkeypatch, tmp_path,
        kvcat_urls=["http://k1:7070", "http://k2:7070"])
    assert ctx.permits == {"read": 60, "put": 30}
    assert doctor.check_permits(ctx, 1.0).level == "FAIL"
    assert doctor.RealContext._parse_permits_text(
        "kvs3_kvcat_get_permits_total 56\nkvs3_kvcat_put_permits_total 28\n"
    ) == {"read": 56, "put": 28}


def test_c193_cfg_absent_skip_invalid_fail_and_host_before_creds(monkeypatch, tmp_path):
    # No --config -> SKIP.
    ctx = _recording_real(monkeypatch, tmp_path)
    assert by_id(doctor.run(ctx, budget_s=60))["cfg"].level == "SKIP"
    # Present but schema-invalid JSON -> FAIL.
    bad = tmp_path / "bad.json"
    bad.write_text(json.dumps({"kv_connector": "OffloadingConnector"}),
                   encoding="utf-8")
    ctx_bad = _recording_real(monkeypatch, tmp_path, extra_args=["--config", str(bad)])
    assert ctx_bad.cfg_error
    assert by_id(doctor.run(ctx_bad, budget_s=60))["cfg"].level == "FAIL"
    # Missing credentials still run host and kvcat collection.
    class HostReal(doctor.RealContext):
        def _http(self, method, url, headers=None, body=None):
            if url.endswith("/v1/readyz"):
                return 200, {}, b'{"ready":true,"degraded":[]}'
            if url.endswith("/metrics"):
                return 200, {}, b""
            return 404, {}, b""

    monkeypatch.setattr(doctor, "_read_text", lambda path: "avx2" if path == "/proc/cpuinfo"
                        else ("268435456" if path.endswith("rmem_max")
                              else "4096 131072 134217728"))
    args = doctor.build_parser().parse_args([
        "--creds-file", str(tmp_path / "missing-creds.json"),
        "--kvcat-url", "http://k:7070", "--role", "edge",
    ])
    hctx = HostReal(args)
    assert hctx.sk == ""
    assert hctx.sysctl is not None
    assert hctx.cpu_has_avx2 is True
    assert hctx.kvcat is not None and hctx.kvcat["ready"] is True


def test_c194_kernel_probe_aligned_madvise_write(monkeypatch):
    calls = []

    class FakeLibc:
        class _Fn:
            def __init__(self, fn):
                self.fn = fn
                self.restype = None
                self.argtypes = None

            def __call__(self, *a):
                return self.fn(*a)

        def __init__(self):
            self.mmap = self._Fn(lambda *a: 0x2000)
            self.munmap = self._Fn(lambda *a: 0)
            self.madvise = self._Fn(
                lambda addr, size, advice: (calls.append(
                    (int(getattr(addr, "value", addr)),
                     int(getattr(size, "value", size)),
                     int(getattr(advice, "value", advice)))), 0)[1])

    monkeypatch.setattr(doctor.ctypes, "CDLL", lambda *a, **k: FakeLibc())
    monkeypatch.setattr(doctor, "_read_text", lambda path: (_ for _ in ()).throw(OSError(path)))
    ctx = doctor.RealContext.__new__(doctor.RealContext)
    ctx.args = doctor.build_parser().parse_args(["--creds-file", "/nonexistent"])
    ctx._collect_host(ctx.args)
    assert ctx.madv_populate_write is True
    assert len(calls) == 1
    addr, size, advice = calls[0]
    assert advice == 23 and size == 4096
    assert addr == 0x2000 and addr % 4096 == 0


def test_c195_sysctl_uses_embedded_template_when_file_absent(monkeypatch, tmp_path):
    monkeypatch.setattr(doctor, "ROOT", str(tmp_path))
    ctx = base_ctx()
    ctx.sysctl = {"rmem_max": 1024, "tcp_rmem": [4096, 131072, 1024]}
    assert doctor.check_sysctl(ctx, 1.0).level == "WARN"
    ctx.sysctl = {"rmem_max": 268435456, "tcp_rmem": [4096, 131072, 134217728]}
    assert doctor.check_sysctl(ctx, 1.0).level == "OK"


def test_c197_storage_role_checks_and_collector(monkeypatch, tmp_path):
    ctx = base_ctx()
    ctx.role = "storage"
    ctx.meta_bucket = "kvcat-meta"
    ctx.bucket = "kv-tier1"
    ctx.rustfs_env = {"RUSTFS_LOCKLESS_CACHE_BUCKETS": "kvcat-meta",
                      "RUSTFS_ACCESS_KEY": "plain"}
    ctx.disks = [{"name": "nvme0n1", "healthy": False, "detail": "state=dead"}]
    ctx.storage_l0 = {"bytes_per_s": 1_000_000, "target_bytes_per_s": 10_000_000_000}
    findings = by_id(doctor.run(ctx, budget_s=60))
    assert set(findings) == {"storage_env", "storage_disk", "storage_l0"}
    assert findings["storage_env"].level == "FAIL"
    assert findings["storage_disk"].level == "FAIL"
    assert findings["storage_l0"].level == "WARN"
    ctx.rustfs_env = {"RUSTFS_LOCKLESS_CACHE_BUCKETS": ""}
    ctx.disks = [{"name": "nvme0n1", "healthy": True, "detail": ""}]
    ctx.storage_l0 = {"bytes_per_s": 10_000_000_000,
                      "target_bytes_per_s": 10_000_000_000}
    findings = by_id(doctor.run(ctx, budget_s=60))
    assert all(f.level == "OK" for f in findings.values())

    sample = tmp_path / "shard.bin"
    sample.write_bytes(b"x" * 8192)
    monkeypatch.setenv("RUSTFS_LOCKLESS_CACHE_BUCKETS", "")
    args = doctor.build_parser().parse_args([
        "--creds-file", str(tmp_path / "missing.json"), "--role", "storage",
        "--l0-device", str(sample), "--l0-seconds", "0.05",
        "--l0-target-bytes-per-s", "1",
    ])
    class StorageReal(doctor.RealContext):
        def _http(self, method, url, headers=None, body=None):
            return 404, {}, b""
    sr = StorageReal(args)
    assert sr.rustfs_env is not None
    assert sr.storage_l0 is not None and sr.storage_l0["bytes_per_s"] > 0
    assert "RUSTFS_LOCKLESS_CACHE_BUCKETS" in sr.rustfs_env
