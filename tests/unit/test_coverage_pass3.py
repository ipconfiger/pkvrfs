"""Focused unit coverage for Pass 3 Python tools modules (no network/privileged ops)."""
from __future__ import annotations

import io
import json
import os
import time
import urllib.error
from pathlib import Path
from types import SimpleNamespace

import pytest

from kvs3.tools import (
    cli,
    describe,
    doctor,
    issue_token,
    logs,
    probe,
    serve,
    weights_version,
)

ROOT = Path(__file__).resolve().parents[2]


# ---------------------------------------------------------------------------
# doctor: checks, helpers, render/run
# ---------------------------------------------------------------------------
def _ctx(**kw):
    defaults = dict(
        role="edge", cfg_error=None, cfg_present=True, local_build="a",
        remote_build="a", local_time=1000.0, s3_date=1000.0, kvcat_date=1000.0,
        iam=None, creds=None, nic=None, numa=None, sysctl=None, shm_bytes=None,
        cpu_bytes_to_use=None, madv_populate_write=None, cpu_has_avx2=None,
        permits=None, rdma=None, kvcat=None, conditional=None,
        read_latency_p99_ms=None, read_throughput=None, rustfs_env=None,
        disks=None, storage_l0=None, meta_bucket="kvcat-meta", bucket="kv-tier1",
        secrets=[],
    )
    defaults.update(kw)
    return SimpleNamespace(**defaults)


def test_doctor_check_functions_branches():
    assert doctor.check_cfg(_ctx(cfg_error="bad"), 1).level == "FAIL"
    assert doctor.check_cfg(_ctx(cfg_present=False), 1).level == "SKIP"
    assert doctor.check_cfg(_ctx(), 1).level == "OK"

    assert doctor.check_build(_ctx(remote_build=None), 1).level == "SKIP"
    assert doctor.check_build(_ctx(remote_build="b"), 1).level == "FAIL"

    assert doctor.check_clock_skew(_ctx(s3_date=None, kvcat_date=None), 1).level == "SKIP"
    assert doctor.check_clock_skew(_ctx(s3_date=None, kvcat_date=1000.0), 1).level == "OK"
    assert doctor.check_clock_skew(_ctx(s3_date=1100.0), 1).level == "WARN"
    assert doctor.check_clock_skew(_ctx(kvcat_date=1400.0), 1).level == "FAIL"

    assert doctor.check_iam(_ctx(iam=None), 1).level == "SKIP"
    assert doctor.check_iam(_ctx(iam={"list": 403}), 1).level == "FAIL"
    assert doctor.check_iam(_ctx(iam={"list": 200, "missing_get": 404,
                                      "probe_put": 200, "lease_get": 403}), 1).level == "OK"

    assert doctor.check_creds(_ctx(creds=None), 1).level == "SKIP"
    assert doctor.check_creds(_ctx(creds={"mode": 0o644, "owner_ok": False,
                                          "default_status": 200, "wrong_status": 403}), 1).level == "FAIL"
    assert doctor.check_creds(_ctx(creds={"mode": None, "owner_ok": True,
                                          "default_status": 403, "wrong_status": 403}), 1).level == "OK"

    assert doctor.check_nic(_ctx(nic=None), 1).level == "SKIP"
    assert doctor.check_nic(_ctx(nic={"speed_bytes_per_s": 1,
                                      "link_bytes_per_s": 10, "mtu": 9000}), 1).level == "FAIL"
    assert doctor.check_nic(_ctx(nic={"speed_bytes_per_s": 10,
                                      "link_bytes_per_s": 10, "mtu": 1500}), 1).level == "WARN"
    assert doctor.check_nic(_ctx(nic={"speed_bytes_per_s": 10,
                                      "link_bytes_per_s": 10, "mtu": 9000}), 1).level == "OK"

    assert doctor.check_numa(_ctx(numa=None), 1).level == "SKIP"
    assert doctor.check_numa(_ctx(numa={"endpoint_node": 0, "cpu_node": 1}), 1).level == "FAIL"
    assert doctor.check_numa(_ctx(numa={"endpoint_node": 0, "cpu_node": 0}), 1).level == "OK"

    assert doctor.check_sysctl(_ctx(sysctl=None), 1).level == "SKIP"
    assert doctor.check_sysctl(_ctx(sysctl={"rmem_max": 1, "tcp_rmem": [1, 2, 3]}), 1).level == "WARN"
    assert doctor.check_sysctl(_ctx(sysctl={"rmem_max": 1 << 30,
                                            "tcp_rmem": [1, 2, 1 << 30]}), 1).level == "OK"

    assert doctor.check_shm(_ctx(shm_bytes=None), 1).level == "SKIP"
    assert doctor.check_shm(_ctx(shm_bytes=10, cpu_bytes_to_use=None), 1).level == "SKIP"
    assert doctor.check_shm(_ctx(shm_bytes=10, cpu_bytes_to_use=20), 1).level == "FAIL"
    assert doctor.check_shm(_ctx(shm_bytes=20, cpu_bytes_to_use=10), 1).level == "OK"

    assert doctor.check_kernel(_ctx(madv_populate_write=None), 1).level == "SKIP"
    assert doctor.check_kernel(_ctx(madv_populate_write=False), 1).level == "FAIL"
    assert doctor.check_kernel(_ctx(madv_populate_write=True), 1).level == "OK"
    assert doctor.check_cpu(_ctx(cpu_has_avx2=None), 1).level == "SKIP"
    assert doctor.check_cpu(_ctx(cpu_has_avx2=False), 1).level == "FAIL"
    assert doctor.check_cpu(_ctx(cpu_has_avx2=True), 1).level == "OK"

    assert doctor.check_permits(_ctx(permits=None), 1).level == "SKIP"
    assert doctor.check_permits(_ctx(permits={"read": 57, "put": 1}), 1).level == "FAIL"
    assert doctor.check_permits(_ctx(permits={"read": 56, "put": 28}), 1).level == "OK"

    assert doctor.check_rdma_timeout(_ctx(rdma={"mode": "off"}), 1).level == "SKIP"
    assert doctor.check_rdma_timeout(_ctx(rdma={"mode": "on", "timeout_a": 1,
                                                "timeout_b": None}), 1).level == "SKIP"
    assert doctor.check_rdma_timeout(_ctx(rdma={"mode": "on", "timeout_a": 1,
                                                "timeout_b": 2}), 1).level == "FAIL"
    assert doctor.check_rdma_timeout(_ctx(rdma={"mode": "on", "timeout_a": 1,
                                                "timeout_b": 1}), 1).level == "OK"

    assert doctor.check_kvcat(_ctx(kvcat=None), 1).level == "SKIP"
    assert doctor.check_kvcat(_ctx(kvcat={"ready": None}), 1).level == "SKIP"
    assert doctor.check_kvcat(_ctx(kvcat={"ready": False}), 1).level == "FAIL"
    assert doctor.check_kvcat(_ctx(kvcat={"ready": True, "claim_p99_ms": 20.0,
                                          "fencing_mode": "ok"}), 1).level == "FAIL"
    assert doctor.check_kvcat(_ctx(kvcat={"ready": True, "claim_p99_ms": 1.0,
                                          "fencing_mode": "degraded"}), 1).level == "WARN"
    assert doctor.check_kvcat(_ctx(kvcat={"ready": True, "claim_p99_ms": None,
                                          "fencing_mode": "unknown"}), 1).level == "SKIP"
    assert doctor.check_kvcat(_ctx(kvcat={"ready": True, "claim_p99_ms": 1.0,
                                          "fencing_mode": "ok"}), 1).level == "OK"

    assert doctor.check_conditional_write(_ctx(conditional=None), 1).level == "SKIP"
    assert doctor.check_conditional_write(_ctx(conditional={"first": 1}), 1).level == "FAIL"
    assert doctor.check_conditional_write(_ctx(conditional={"first": 200, "second": 412,
                                                            "missing_if_match": 404}), 1).level == "OK"

    assert doctor.check_read_latency(_ctx(read_latency_p99_ms=None), 1).level == "SKIP"
    assert doctor.check_read_latency(_ctx(read_latency_p99_ms=250.0), 1).level == "WARN"
    assert doctor.check_read_latency(_ctx(read_latency_p99_ms=10.0), 1).level == "OK"

    assert doctor.check_read_throughput(_ctx(read_throughput=None), 1).level == "SKIP"
    assert doctor.check_read_throughput(_ctx(read_throughput={"empty": True}), 1).level == "SKIP"
    assert doctor.check_read_throughput(_ctx(read_throughput={"best_bytes_per_s": None,
                                                              "link_bytes_per_s": 1}), 1).level == "SKIP"
    assert doctor.check_read_throughput(_ctx(read_throughput={"best_bytes_per_s": 1,
                                                              "link_bytes_per_s": 10}), 1).level == "WARN"
    assert doctor.check_read_throughput(_ctx(read_throughput={"best_bytes_per_s": 10,
                                                              "link_bytes_per_s": 10}), 1).level == "OK"

    assert doctor.check_storage_env(_ctx(rustfs_env=None), 1).level == "SKIP"
    assert doctor.check_storage_env(_ctx(rustfs_env={
        "RUSTFS_LOCKLESS_CACHE_BUCKETS": "kvcat-meta,kv-tier1",
        "RUSTFS_ACCESS_KEY": "plain", "RUSTFS_SECRET_KEY": "s"}), 1).level == "FAIL"
    assert doctor.check_storage_env(_ctx(rustfs_env={"A": "1"}), 1).level == "OK"
    assert doctor.check_storage_disk(_ctx(disks=None), 1).level == "SKIP"
    assert doctor.check_storage_disk(_ctx(disks=[{"healthy": False}]), 1).level == "FAIL"
    assert doctor.check_storage_disk(_ctx(disks=[{"healthy": True}]), 1).level == "OK"
    assert doctor.check_storage_l0(_ctx(storage_l0=None), 1).level == "SKIP"
    assert doctor.check_storage_l0(_ctx(storage_l0={"bytes_per_s": None,
                                                    "target_bytes_per_s": 1}), 1).level == "SKIP"
    assert doctor.check_storage_l0(_ctx(storage_l0={"bytes_per_s": 1,
                                                    "target_bytes_per_s": 10}), 1).level == "WARN"
    assert doctor.check_storage_l0(_ctx(storage_l0={"bytes_per_s": 10,
                                                    "target_bytes_per_s": 10}), 1).level == "OK"


def test_doctor_helpers_run_render_and_main(monkeypatch, tmp_path, capsys):
    assert doctor.redact_text("a SECRET b", ["SECRET"]) == "a *** b"
    assert doctor._parse_int_pair_line("# c\nx=1 2\nbad\n") == {"x": [1, 2]}
    assert doctor._parse_cpu_list("0-2,4,bad,,7-5") == [0, 1, 2, 4]
    assert doctor._parse_cpu_list(None) == []

    monkeypatch.setattr(doctor, "_read_text", lambda p: "1")
    assert doctor._nic_numa_node("eth0") == 1
    monkeypatch.setattr(doctor, "_read_text", lambda p: "-1")
    assert doctor._nic_numa_node("eth0") is None
    monkeypatch.setattr(doctor, "_read_text", lambda p: (_ for _ in ()).throw(OSError(p)))
    assert doctor._nic_numa_node("eth0") is None
    monkeypatch.setattr(doctor.os, "listdir",
                        lambda p: (_ for _ in ()).throw(OSError()))
    monkeypatch.setattr(doctor, "_read_text",
                        lambda p: (_ for _ in ()).throw(OSError()))
    assert doctor._cpu_numa_node(0) is None
    monkeypatch.setattr(doctor.os, "listdir", lambda p: ["node0"])
    monkeypatch.setattr(doctor, "_read_text", lambda p: "0-1" if p.endswith("cpulist") else "")
    assert doctor._cpu_numa_node(1) == 0
    monkeypatch.setattr(doctor, "_read_text", lambda p: (
        "Iface\tDestination\n" if "route" in p else
        "eth0\t00000000\t0\n" if p.endswith("/proc/net/route") else ""))
    # _default_route_iface reads /proc/net/route; cover both parsing paths.
    monkeypatch.setattr(doctor, "_read_text", lambda p: "Iface\tDestination\neth0\t00000000\t0\n")
    assert doctor._default_route_iface() == "eth0"
    monkeypatch.setattr(doctor, "_read_text", lambda p: (_ for _ in ()).throw(OSError(p)))
    assert doctor._default_route_iface() is None

    monkeypatch.setattr(doctor, "ROOT", str(tmp_path))
    assert doctor._sysctl_template()["net.core.rmem_max"] == [268435456]
    cfg_dir = tmp_path / "deploy" / "rustfs"
    cfg_dir.mkdir(parents=True)
    (cfg_dir / "sysctl.conf").write_text("net.core.rmem_max = 123\n", encoding="utf-8")
    assert doctor._sysctl_template() == {"net.core.rmem_max": [123]}

    monkeypatch.setattr(doctor, "_validate_local_config", lambda raw: "bad config")
    assert doctor._validate_local_config({"x": 1}) == "bad config"

    class BoomCheck:
        id = "boom"
        budget_s = 0.1
        fn = staticmethod(lambda ctx, timeout: (_ for _ in ()).throw(RuntimeError("SECRET boom")))

    monkeypatch.setattr(doctor, "STORAGE_CHECKS", [BoomCheck()])
    bad = _ctx(role="storage", secrets=["SECRET"])
    findings = doctor.run(bad, budget_s=1.0)
    assert findings[0].level == "WARN" and "SECRET" not in findings[0].hint
    assert "***" in findings[0].hint
    f = doctor.Finding("id", "FAIL", 1, "expect", "hint SECRET")
    human = doctor.render([f], as_json=False, secrets=["SECRET"])
    assert "FAIL id" in human and "SECRET" not in human
    js = doctor.render([f], as_json=True, secrets=["SECRET"])
    assert "SECRET" not in js

    # _http success, HTTPError and budget exhaustion.
    ctx = doctor.RealContext.__new__(doctor.RealContext)
    ctx._deadline = time.monotonic() + 5.0

    class Resp:
        status = 200
        headers = {"X-Test": "1"}
        def __enter__(self): return self
        def __exit__(self, *a): return False
        def read(self): return b"ok"

    monkeypatch.setattr(doctor.urllib.request, "urlopen", lambda req, timeout=None: Resp())
    assert ctx._http("GET", "http://x/y") == (200, {"x-test": "1"}, b"ok")
    hdrs = {"Date": "today"}
    def raise_http(req, timeout=None):
        raise urllib.error.HTTPError(req.full_url, 404, "nf", hdrs, io.BytesIO(b"missing"))
    monkeypatch.setattr(doctor.urllib.request, "urlopen", raise_http)
    st, _hd, body = ctx._http("GET", "http://x/missing")
    assert st == 404 and body == b"missing"
    ctx._deadline = time.monotonic() - 1.0
    with pytest.raises(TimeoutError):
        ctx._http("GET", "http://x/timeout")

    # main: ok, argparse error (78), and internal error (70).
    class StubCtx:
        def __init__(self, args):
            self._started = time.monotonic()
            self.secrets = []
            self.role = getattr(args, "role", "edge")
    monkeypatch.setattr(doctor, "RealContext", StubCtx)
    assert doctor.main(["--json"]) == 0
    assert doctor.main(["--no-such-flag"]) == 78
    class BadCtx:
        def __init__(self, args):
            raise RuntimeError("boom")
    monkeypatch.setattr(doctor, "RealContext", BadCtx)
    assert doctor.main([]) == 70


def test_doctor_real_context_collect_prefixed_metrics(monkeypatch, tmp_path):
    import datetime as dt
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
        "kv_connector": "OffloadingConnector", "kv_role": "kv_both",
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {
            "spec_name": "TieringOffloadingSpec", "cpu_bytes_to_use": 4096,
            "secondary_tiers": [tier],
        },
    }), encoding="utf-8")
    date_hdr = dt.datetime.now(dt.timezone.utc).strftime("%a, %d %b %Y %H:%M:%S GMT")

    monkeypatch.setattr(doctor, "READ_LATENCY_BUDGET_S", 0.05)
    monkeypatch.setattr(doctor, "READ_THROUGHPUT_BUDGET_S", 0.05)
    monkeypatch.setattr(doctor, "READ_THROUGHPUT_PHASES", ((1, 0.01),))
    monkeypatch.setattr(doctor, "READ_LATENCY_GETS", 2)
    monkeypatch.setattr(doctor, "_default_route_iface", lambda: "eth0")
    monkeypatch.setattr(doctor, "_nic_numa_node", lambda iface: 0)
    monkeypatch.setattr(doctor, "_cpu_numa_node", lambda cpu: 0)

    def fake_read(path):
        if path == "/proc/cpuinfo":
            return "flags : fpu avx2\n"
        if path.endswith("/speed"):
            return "100000\n"
        if path.endswith("/mtu"):
            return "9000\n"
        if path == "/proc/sys/net/core/rmem_max":
            return "268435456\n"
        if path == "/proc/sys/net/ipv4/tcp_rmem":
            return "4096 131072 134217728\n"
        raise OSError(path)

    monkeypatch.setattr(doctor, "_read_text", fake_read)
    monkeypatch.setattr(doctor.os, "statvfs",
                        lambda p: SimpleNamespace(f_bavail=10, f_frsize=100))
    monkeypatch.delenv("RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS", raising=False)

    class FakeLibc:
        class _Fn:
            def __init__(self, fn):
                self.fn = fn
                self.restype = None
                self.argtypes = None
            def __call__(self, *a): return self.fn(*a)
        def __init__(self):
            self.mmap = self._Fn(lambda *a: 0x2000)
            self.munmap = self._Fn(lambda *a: 0)
            self.madvise = self._Fn(lambda *a: 0)
    monkeypatch.setattr(doctor.ctypes, "CDLL", lambda *a, **k: FakeLibc())

    class FakeReal(doctor.RealContext):
        def __init__(self, args):
            self._cond_calls = 0
            super().__init__(args)

        def _http(self, method, url, headers=None, body=None):
            if url.endswith("/v1/readyz"):
                return 200, {"date": date_hdr}, json.dumps(
                    {"ready": True, "degraded": ["fencing_degraded"]}).encode()
            if url.endswith("/metrics"):
                return 200, {}, (
                    b'kvs3_kvcat_build_info{build_id="abc"} 1\n'
                    b"get_permits_total 10\nput_permits_total 5\n"
                    b"kvs3_kvcat_fencing_mode 2\n"
                    b'kvs3_kvcat_http_request_seconds_bucket{route="/v1/ns/{ns}/claim",le="500"} 100\n'
                    b'kvs3_kvcat_http_request_seconds_bucket{route="/v1/ns/{ns}/claim",le="+Inf"} 100\n')
            return 404, {}, b""

        def _s3(self, method, bucket, key="", query="", extra=None, body=b"",
                ak=None, sk=None):
            hdr = {k.lower(): v for k, v in (extra or {}).items()}
            if method == "HEAD":
                return 200, {"date": date_hdr}, b""
            if ak == "minioadmin" or sk == "wrong":
                return 403, {}, b""
            if method == "GET" and key == "kv/_kvs3_probe/missing":
                return 404, {}, b""
            if method == "GET" and key == "" and "max-keys=64" in query:
                return 200, {}, (
                    b'<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">'
                    b"<Contents><Key>kv/a.kv</Key></Contents></ListBucketResult>")
            if method == "GET" and key == "":
                return 200, {}, b"<ListBucketResult/>"
            if method == "GET" and key.startswith("kvcat-meta/"):
                return 403, {}, b""
            if method == "PUT":
                if "if-none-match" in hdr:
                    self._cond_calls += 1
                    return (200 if self._cond_calls == 1 else 412), {}, b""
                if "if-match" in hdr:
                    return 404, {}, b""
                return 200, {}, b""
            return 200, {}, b"x" * 256

    args = doctor.build_parser().parse_args([
        "--endpoint", "http://s3:9000", "--bucket", "kv-tier1",
        "--meta-bucket", "kvcat-meta", "--creds-file", str(credsf),
        "--config", str(cfgp), "--kvcat-url", "http://kvcat:7070",
        "--region", "us-east-1", "--role", "edge", "--build-id", "abc",
        "--link-bytes-per-s", "1", "--budget-s", "5",
    ])
    ctx = FakeReal(args)
    assert ctx.cfg_error is None and ctx.cpu_bytes_to_use == 4096
    assert ctx.cpu_has_avx2 is True and ctx.nic["mtu"] == 9000
    assert ctx.numa["endpoint_node"] == 0 and ctx.sysctl["rmem_max"] == 268435456
    assert ctx.kvcat["ready"] is True and ctx.kvcat["fencing_mode"] == "degraded"
    assert ctx.permits == {"read": 10, "put": 5}
    assert ctx.iam["list"] == 200 and ctx.conditional == {
        "first": 200, "second": 412, "missing_if_match": 404}
    assert ctx.read_latency_p99_ms is not None
    assert ctx.read_throughput and not ctx.read_throughput["empty"]

    # _list_probe_keys JSON/empty/error branches and _collect_read_probes empty.
    ctx2 = doctor.RealContext.__new__(doctor.RealContext)
    ctx2.bucket = "b"
    ctx2.args = args
    monkeypatch.setattr(ctx2, "_s3", lambda *a, **k: (
        200, {}, b'{"Contents":[{"Key":"kv/a"},{"Nope":1}]}'))
    assert ctx2._list_probe_keys() == ["kv/a"]
    monkeypatch.setattr(ctx2, "_s3", lambda *a, **k: (200, {}, b'{"Contents":"bad"}'))
    assert ctx2._list_probe_keys() == []
    monkeypatch.setattr(ctx2, "_s3", lambda *a, **k: (500, {}, b""))
    assert ctx2._list_probe_keys() is None
    monkeypatch.setattr(ctx2, "_s3", lambda *a, **k: (200, {}, b"<bad"))
    assert ctx2._list_probe_keys() is None
    ctx2.read_throughput = None
    monkeypatch.setattr(ctx2, "_list_probe_keys", lambda: [])
    ctx2._collect_read_probes()
    assert ctx2.read_throughput["empty"] is True
    ctx2.read_throughput = None
    monkeypatch.setattr(ctx2, "_list_probe_keys", lambda: None)
    ctx2._collect_read_probes()
    assert ctx2.read_throughput is None

    # Parser helper branches.
    assert doctor.RealContext._metric_number("onlyone") is None
    assert doctor.RealContext._metric_number("x notnum") is None
    assert doctor.RealContext._parse_fencing_mode(
        "# c\nkvs3_kvcat_fencing_mode 1\n") == "ok"
    assert doctor.RealContext._parse_fencing_mode("kvs3_kvcat_fencing_mode 9\n") == "unknown"
    assert doctor.RealContext._parse_fencing_mode("kvs3_kvcat_fencing_mode\n") is None
    assert doctor.RealContext._parse_claim_p99_ms("") is None
    assert doctor.RealContext._parse_claim_p99_ms(
        'kvs3_kvcat_http_request_seconds_bucket{route="/claim/release",le="1",'
        '} 1\nkvs3_kvcat_http_request_seconds_bucket{route="/claim",le="+Inf"} 0\n') is None
    assert doctor.RealContext._parse_permits_text("") is None
    ctx3 = doctor.RealContext.__new__(doctor.RealContext)
    monkeypatch.setattr(ctx3, "_http", lambda *a, **k: (500, {}, b""))
    assert ctx3._parse_permits("http://k") is None
    monkeypatch.setattr(ctx3, "_http", lambda *a, **k: (200, {}, b"get_permits_total 1\n"))
    assert ctx3._parse_permits("http://k") == {"read": 1, "put": 0}
    monkeypatch.setattr(ctx3, "_http", lambda *a, **k: (_ for _ in ()).throw(OSError("x")))
    assert ctx3._parse_permits("http://k") is None


def test_doctor_storage_l0_and_main_sample(monkeypatch, tmp_path):
    sample = tmp_path / "sample.bin"
    sample.write_bytes(b"x" * 8192)
    empty = tmp_path / "empty.bin"
    empty.write_bytes(b"")
    assert doctor.RealContext._sample_l0_read(str(sample), 0.001) > 0
    assert doctor.RealContext._sample_l0_read(str(empty), 0.001) is None
    assert doctor.RealContext._sample_l0_read(str(tmp_path / "missing"), 0.001) is None

    args = doctor.build_parser().parse_args([
        "--role", "storage", "--l0-device", str(sample), "--l0-seconds", "0.001",
        "--l0-target-bytes-per-s", "1",
    ])
    ctx = doctor.RealContext.__new__(doctor.RealContext)
    ctx.args = args

    def fake_read(path):
        if path == "/etc/default/rustfs":
            return "# c\nRUSTFS_LOCKLESS_CACHE_BUCKETS=\"\"\nBAD\nRUSTFS_X='y'\n"
        if path.endswith("/device/state"):
            return "dead\n"
        if path.endswith("/ro"):
            return "1\n"
        return ""

    monkeypatch.setattr(doctor, "_read_text", fake_read)
    monkeypatch.setattr(doctor.os, "listdir", lambda p: ["loop0", "sda"])
    monkeypatch.setenv("RUSTFS_ACCESS_KEY", "x")
    ctx._collect_storage(args)
    assert ctx.rustfs_env["RUSTFS_X"] == "y"
    assert ctx.disks == [{"name": "sda", "healthy": False, "detail": "state=dead; read-only"}]
    assert ctx.storage_l0 and ctx.storage_l0["bytes_per_s"] > 0


# ---------------------------------------------------------------------------
# probe.py branches
# ---------------------------------------------------------------------------
def test_probe_default_helpers_and_state_errors(monkeypatch, tmp_path):
    class Resp:
        status = 200
        def __enter__(self): return self
        def __exit__(self, *a): return False
        def read(self): return b'{"ok":true}'
    monkeypatch.setattr(probe.urllib.request, "urlopen", lambda req, timeout=0: Resp())
    assert probe.default_http_get("http://x/health") == (200, '{"ok":true}')

    def raise_http(req, timeout=0):
        raise urllib.error.HTTPError(req.full_url, 503, "busy", {}, io.BytesIO(b"slow"))
    monkeypatch.setattr(probe.urllib.request, "urlopen", raise_http)
    assert probe.default_http_get("http://x/health") == (503, "slow")

    monkeypatch.setattr(probe.socket, "create_connection",
                        lambda *a, **k: (_ for _ in ()).throw(OSError("refused")))
    assert probe.default_listening(8000) is False
    assert probe.default_listening(0) is False

    monkeypatch.setattr(probe.os, "kill", lambda pid, sig: None)
    assert probe.default_pid_alive(123) is True
    monkeypatch.setattr(probe.os, "kill",
                        lambda pid, sig: (_ for _ in ()).throw(ProcessLookupError()))
    assert probe.default_pid_alive(123) is False
    monkeypatch.setattr(probe.os, "kill",
                        lambda pid, sig: (_ for _ in ()).throw(PermissionError()))
    assert probe.default_pid_alive(123) is True

    bad = tmp_path / "bad-state"
    bad.mkdir()
    (bad / "state.json").write_text("[1,2]\n", encoding="utf-8")
    assert probe.read_state(str(bad)) is None
    assert probe.update_state(str(bad), lambda s: None) is None  # read_state is not a dict
    (bad / "state.json").write_text("{not-json", encoding="utf-8")
    assert probe.read_state(str(bad)) is None
    monkeypatch.setattr(probe.os, "open",
                        lambda *a, **k: (_ for _ in ()).throw(OSError("ro")))
    assert probe.update_state(str(bad), lambda s: None) is None


def test_probe_deep_probe_and_live_branches(tmp_path, monkeypatch):
    def http_timeout(url, timeout):
        raise TimeoutError()

    assert probe._deep_probe("http://x", http_timeout, 1.0) == "timeout"
    assert probe._deep_probe("http://x", lambda u, t: (_ for _ in ()).throw(RuntimeError()), 1.0) == "error"
    assert probe._deep_probe("http://x", lambda u, t: (200, ""), 1.0) == "ok"
    assert probe._deep_probe("http://x", lambda u, t: (503, ""), 1.0) == "timeout"
    assert probe._deep_probe("http://x", lambda u, t: (500, ""), 1.0) == "timeout"
    assert probe._deep_probe("http://x", lambda u, t: (404, ""), 1.0) == "error"
    assert probe._deep_probe("http://x", lambda u, t: (400, "probe_timeout"), 1.0) == "timeout"

    state_dir = str(tmp_path / "state")
    assert probe.probe_live(state_dir, http_get=lambda u, t: (200, "")) == probe.UNKNOWN

    serve.write_serve_state(state_dir, pid=123, port=8000, engine_id="e", freed=0, now=0.0)
    assert probe.probe_live(state_dir, now_fn=lambda: 1.0,
                            pid_alive=lambda p: False,
                            is_listening=lambda p: False,
                            http_get=lambda u, t: (200, "")) == 10

    serve.write_serve_state(state_dir, pid=os.getpid(), port=8000, engine_id="e", freed=0, now=0.0)
    assert probe.probe_live(state_dir, now_fn=lambda: 1.0,
                            pid_alive=lambda p: True,
                            is_listening=lambda p: False,
                            http_get=lambda u, t: (200, "")) == 0

    # Health TimeoutError is recorded/cached and still has 180 s grace.
    def http_health_timeout(url, timeout):
        if url.endswith("/health"):
            raise TimeoutError()
        return 200, "ok"
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8000, engine_id="e", freed=0, now=0.0)
    assert probe.probe_live(state_dir, now_fn=lambda: 0.0, pid_alive=lambda p: True,
                            is_listening=lambda p: True,
                            http_get=http_health_timeout) == 0
    st = probe.read_state(state_dir)
    assert st["last_probe_result"] == "timeout" and st["deep_first_timeout_at"] == 0.0

    # Health status/exception branches.
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8000, engine_id="e", freed=0, now=0.0)
    assert probe.probe_live(state_dir, now_fn=lambda: 1.0, pid_alive=lambda p: True,
                            is_listening=lambda p: True,
                            http_get=lambda u, t: (503, "")) == 10
    assert probe.probe_live(state_dir, now_fn=lambda: 1.0, pid_alive=lambda p: True,
                            is_listening=lambda p: True,
                            http_get=lambda u, t: (_ for _ in ()).throw(RuntimeError())) == 3

    # Deep error releases the in-flight reservation.
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8000, engine_id="e", freed=0, now=0.0)
    def http_deep_error(url, timeout):
        if "/health_generate" in url:
            raise RuntimeError("bug")
        return 200, "ok"
    assert probe.probe_live(state_dir, now_fn=lambda: 1.0, pid_alive=lambda p: True,
                            is_listening=lambda p: True,
                            http_get=http_deep_error) == 3
    st = probe.read_state(state_dir)
    assert st["probe_in_flight"] is False and st["last_probe_result"] == ""

    # Busy (another owner in flight) returns unknown without launching deep.
    st["probe_in_flight"] = True
    probe.write_state(state_dir, st)
    assert probe.probe_live(state_dir, now_fn=lambda: 1.0, pid_alive=lambda p: True,
                            is_listening=lambda p: True,
                            http_get=lambda u, t: (200, "ok")) == 3


def test_probe_ready_tier_and_main_branches(tmp_path):
    state_dir = str(tmp_path / "state")
    assert probe.probe_ready(state_dir) == 3
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8123, engine_id="e", freed=0, now=0.0)

    def health_ok(url, timeout=2.0):
        if url.endswith("/health"):
            return 200, "ok"
        if "/health_generate" in url:
            return 200, "ok"
        if url.endswith("/metrics"):
            return 200, "vllm:kv_offload_rustfs_ready 1\nvllm:kv_offload_rustfs_miss_only 0\n"
        return 404, ""

    st = probe.read_state(state_dir)
    st["draining"] = True
    probe.write_state(state_dir, st)
    assert probe.probe_ready(state_dir, http_get=health_ok) == 10
    st["draining"] = False
    probe.write_state(state_dir, st)
    assert probe.probe_ready(state_dir, http_get=lambda u, t=2.0: (503, "")) == 10
    assert probe.probe_ready(state_dir, http_get=lambda u, t=2.0: (_ for _ in ()).throw(RuntimeError())) == 10
    assert probe.probe_ready(state_dir, http_get=health_ok) == 0
    st = probe.read_state(state_dir)
    assert st["deep_ok"] is True

    # Deep error/timeout outcomes in ready.
    st["deep_ok"] = False
    probe.write_state(state_dir, st)
    def deep_error(u, t=2.0):
        if "/health_generate" in u:
            raise RuntimeError("x")
        return 200, "ok"
    assert probe.probe_ready(state_dir, http_get=deep_error) == 3
    def deep_timeout(u, t=2.0):
        if "/health_generate" in u:
            return 503, "probe_timeout"
        return 200, "ok"
    assert probe.probe_ready(state_dir, http_get=deep_timeout) == 10

    # probe_tier branches.
    assert probe.probe_tier(str(tmp_path / "missing"), http_get=health_ok) == 3
    serve.write_serve_state(str(tmp_path / "missing"), pid=os.getpid(), port=8130,
                            engine_id="e", freed=0, now=0.0)
    assert probe.probe_tier(str(tmp_path / "missing"), http_get=health_ok) == 0
    st2 = probe.read_state(str(tmp_path / "missing"))
    st2["tier_ready"] = True
    probe.write_state(str(tmp_path / "missing"), st2)
    assert probe.probe_tier(str(tmp_path / "missing"),
                            http_get=lambda u, t=2.0: (500, "")) == 0
    assert probe.probe_tier(str(tmp_path / "missing"),
                            http_get=lambda u, t=2.0: (200, "no metrics")) == 0
    assert probe.probe_tier(str(tmp_path / "missing2"), port=9130,
                            http_get=lambda u, t=2.0: (500, "")) == 3
    assert probe.main(["tier", "--state-dir", str(tmp_path / "missing")]) == 0


# ---------------------------------------------------------------------------
# serve.py branches
# ---------------------------------------------------------------------------
def test_serve_helpers_and_branches(tmp_path, monkeypatch):
    assert serve.pids_mapping("/x", str(tmp_path / "missing")) == []
    proc = tmp_path / "proc"
    (proc / "12").mkdir(parents=True)
    (proc / "12" / "maps").write_text("/dev/shm/target\n", encoding="utf-8")
    (proc / "notpid").mkdir()
    assert serve.pids_mapping(tmp_path / "target", str(proc)) == []  # path differs
    target = tmp_path / "shm" / "vllm_offload_e.mmap"
    target.parent.mkdir()
    target.write_bytes(b"x" * 4096)
    (proc / "12" / "maps").write_text(str(target) + "\n", encoding="utf-8")
    assert serve.pids_mapping(str(target), str(proc)) == [12]
    assert serve.sweep_stale_shm("e", str(tmp_path / "missing-s")) == 0

    # Lock contention on an existing lock.
    shm = tmp_path / "shm"
    shm.mkdir(exist_ok=True)
    fd = serve.acquire_engine_lock("e", str(shm))
    try:
        with pytest.raises(BlockingIOError):
            serve.acquire_engine_lock("e", str(shm))
    finally:
        os.close(fd)

    monkeypatch.setenv("VLLM_PORT", "not-int")
    assert serve.parse_port([], default=None) == 8000
    assert serve.parse_port(["--port", "bad"]) == 8000
    assert serve.parse_port(["--port=8123"]) == 8123
    assert serve.parse_port(["--port=bad"], default=9000) == 9000
    assert serve.parse_port(["--port"], default=9000) == 9000

    monkeypatch.delenv("KVS3_ENGINE_ID", raising=False)
    args = serve.with_defaults([], {"raw": {"engine_id": "e",
                                           "kv_connector_extra_config": {},
                                           "port": 9000}})
    assert os.environ["KVS3_ENGINE_ID"] == "e"
    assert "--enable-prefix-caching" in args and args[-2:] == ["--port", "9000"]
    args2 = serve.with_defaults(["--port=7777"], {"raw": {"kv_connector_extra_config": {}}})
    assert args2.count("--port=7777") == 1
    assert serve.set_default_instance_id({"instance_id": "keep"}, "e")["instance_id"] == "keep"
    assert serve.set_default_instance_id({}, "e")["instance_id"] == "e"
    raw = {"kv_connector_extra_config": {"secondary_tiers": [
        "bad", {"type": "Other"}, {"type": "RustFSKVTier", "instance_id": "keep"}]}}
    out = serve.inject_engine_identity(raw, "eng")
    assert out["engine_id"] == "eng"
    assert out["kv_connector_extra_config"]["secondary_tiers"][2]["instance_id"] == "keep"
    assert serve.inject_engine_identity({"bucket": "b"}, "eng")["instance_id"] == "eng"

    assert serve.load_and_lint(None) is None
    bad = tmp_path / "bad.json"
    bad.write_text("{", encoding="utf-8")
    with pytest.raises(ValueError):
        serve.load_and_lint(str(bad))
    bad.write_text("[1]", encoding="utf-8")
    with pytest.raises(ValueError):
        serve.load_and_lint(str(bad))
    bad.write_text(json.dumps({"kv_connector_extra_config": {"secondary_tiers": []}}),
                   encoding="utf-8")
    with pytest.raises(ValueError):
        serve.load_and_lint(str(bad))

    monkeypatch.setattr(serve.os.path, "isfile", lambda p: p == "/etc/kvs3/vllm-config.json")
    assert serve._config_path_from_env({"KVS3_AUTO_KV_CONFIG": "1"}) == "/etc/kvs3/vllm-config.json"
    assert serve._config_path_from_env({"KVS3_AUTO_KV_CONFIG": "0"}) is None
    assert serve._config_path_from_env({"KVS3_CONFIG_FILE": "/x.json"}) == "/x.json"

    assert serve.parse_requests_metrics("") is None
    run, wait = serve.parse_requests_metrics(
        "vllm:num_requests_running 2\nvllm:num_requests_waiting 3\n")
    assert (run, wait) == (2.0, 3.0)

    state_dir = tmp_path / "st"
    serve.write_serve_state(str(state_dir), pid=os.getpid(), port=8111,
                            engine_id="e", freed=0, now=0.0)
    st = probe.read_state(str(state_dir))
    st["port"] = "bad"
    probe.write_state(str(state_dir), st)
    assert serve.resolve_port(None, state_dir=str(state_dir), env={}) == 8000
    assert serve.resolve_port(None, state_dir=str(tmp_path / "none"),
                              env={"VLLM_PORT": "bad", "KVS3_VLLM_PORT": "9123"}) == 9123

    calls = []
    def bad_http(url, timeout=2.0):
        calls.append(1)
        raise RuntimeError("down")
    assert serve.drain(timeout=0.01, state_dir=str(state_dir), http_get=bad_http,
                       sleep_fn=lambda s: None, now_fn=iter([0.0, 1.0]).__next__) == 10
    assert calls

    # main probe dispatch and exec-success path (exec mocked).
    assert serve.main(["probe", "live", "--state-dir", str(state_dir)]) == 3
    shm2 = tmp_path / "shm2"
    shm2.mkdir()
    monkeypatch.setattr(serve.os, "execvpe", lambda prog, argv, env: calls.append(argv))
    rc = serve.main(["serve"], env={"KVS3_ENGINE_ID": "e", "KVS3_AUTO_KV_CONFIG": "0"},
                    shm=str(shm2), state_dir=str(tmp_path / "st2"),
                    hold_marker=str(tmp_path / "nohold"))
    assert rc == 0 and calls and calls[-1][0] == "vllm"


# ---------------------------------------------------------------------------
# weights_version.py
# ---------------------------------------------------------------------------
def test_weights_version_parse_acks_and_reset(monkeypatch, tmp_path):
    assert weights_version.parse_version_file(str(tmp_path / "missing"))["state"] == "missing"
    empty = tmp_path / "empty"
    empty.write_text("  ", encoding="utf-8")
    assert weights_version.parse_version_file(str(empty))["state"] == "missing"
    plain = tmp_path / "plain"
    plain.write_text("v1\n", encoding="utf-8")
    assert weights_version.parse_version_file(str(plain)) == {"state": "ready", "version": "v1"}
    js = tmp_path / "ver.json"
    js.write_text('{"state":"ready","version":"v2"}', encoding="utf-8")
    assert weights_version.parse_version_file(str(js))["version"] == "v2"
    js.write_text("{bad", encoding="utf-8")
    assert weights_version.parse_version_file(str(js))["state"] == "ready"
    js.write_text("[1,2]", encoding="utf-8")
    assert weights_version.parse_version_file(str(js))["version"] == "[1,2]"

    adir = tmp_path / "f.ack"
    adir.mkdir()
    (adir / ".hidden").write_text("{}", encoding="utf-8")
    (adir / "_begin.json").write_text("{}", encoding="utf-8")
    (adir / "bad").write_text("bad", encoding="utf-8")
    (adir / "inst").write_text('{"boot":"b"}', encoding="utf-8")
    (adir / "list").write_text("[]", encoding="utf-8")
    acks = weights_version._read_acks(str(tmp_path / "f"))
    assert acks == [{"boot": "b", "inst16": "inst"}]

    class Resp:
        status = 200
        def __init__(self, body=b'{"success": true}', status=200):
            self._body = body
            self.status = status
        def __enter__(self): return self
        def __exit__(self, *a): return False
        def read(self): return self._body
    seen = []
    def fake_open(req, timeout=0):
        seen.append(req.full_url)
        return Resp()
    monkeypatch.setattr(weights_version.urllib.request, "urlopen", fake_open)
    assert weights_version._post_reset("http://x/reset_prefix_cache") is True
    assert "?" not in seen[-1]
    assert weights_version._post_reset("http://x/reset_prefix_cache?x=1") is True
    assert weights_version._post_reset("http://x/reset") is True
    assert "?reset_running_requests=true&reset_external=true" in seen[-1]
    monkeypatch.setattr(weights_version.urllib.request, "urlopen",
                        lambda req, timeout=0: Resp(b"", 500))
    assert weights_version._post_reset("http://x/reset_prefix_cache") is False
    monkeypatch.setattr(weights_version.urllib.request, "urlopen",
                        lambda req, timeout=0: Resp(b"not-json"))
    assert weights_version._post_reset("http://x/reset_prefix_cache") is True
    monkeypatch.setattr(weights_version.urllib.request, "urlopen",
                        lambda req, timeout=0: (_ for _ in ()).throw(OSError()))
    assert weights_version._post_reset("http://x/reset_prefix_cache") is False


def test_weights_version_begin_commit_show_main(monkeypatch, tmp_path):
    vf = tmp_path / "version.json"
    monkeypatch.setattr(weights_version.secrets, "token_hex", lambda n: "aa" * n)
    (tmp_path / "version.json.ack").mkdir()
    (tmp_path / "version.json.ack" / "i1").write_text(
        json.dumps({"nonce": "aa" * 8, "boot": "b1"}), encoding="utf-8")
    assert weights_version.main(["begin", "--file", str(vf), "--version", "v1",
                                 "--expect", "1", "--timeout", "1", "--in-memory"]) == 0
    assert json.loads(vf.read_text())["state"] == "loading"
    assert (tmp_path / "version.json.ack" / "_begin.json").is_file()

    monkeypatch.setattr(weights_version.time, "sleep", lambda s: None)
    vf2 = tmp_path / "v2.json"
    assert weights_version.main(["begin", "--file", str(vf2), "--version", "v2",
                                 "--expect", "2", "--timeout", "0"]) == 1

    # commit argument validation, model fingerprint error, boot change, reset fail.
    assert weights_version.main(["commit", "--file", str(vf), "--version", "v2"]) == 2
    assert weights_version.main(["commit", "--file", str(vf), "--version", "v2",
                                 "--in-memory", "--model", "/m"]) == 2
    import kvs3.tools.fingerprint as fp
    monkeypatch.setattr(fp, "compute_fingerprint",
                        lambda *a, **k: (_ for _ in ()).throw(RuntimeError("bad model")))
    assert weights_version.main(["commit", "--file", str(vf), "--version", "v2",
                                 "--model", "/m"]) == 2

    # Boot changed between begin and commit returns 1.
    (tmp_path / "version.json.ack" / "i1").write_text(
        json.dumps({"nonce": "aa" * 8, "boot": "b2"}), encoding="utf-8")
    assert weights_version.main(["commit", "--file", str(vf), "--version", "v2",
                                 "--in-memory"]) == 1

    # Reset URL failure path returns 1.
    monkeypatch.setattr(weights_version, "_post_reset", lambda url: False)
    assert weights_version.main(["commit", "--file", str(vf), "--version", "v2",
                                 "--in-memory", "--reset-url", "http://x"]) == 1

    # Successful commit (model fingerprint mocked) and show/main.
    monkeypatch.setattr(fp, "compute_fingerprint", lambda *a, **k: "fp123")
    (tmp_path / "version.json.ack" / "i1").write_text(
        json.dumps({"nonce": "aa" * 8, "boot": "b1"}), encoding="utf-8")
    monkeypatch.setattr(weights_version, "_post_reset", lambda url: True)
    assert weights_version.main(["commit", "--file", str(vf), "--version", "v2",
                                 "--model", "/m", "--reset-url", "http://x"]) == 0
    payload = json.loads(vf.read_text())
    assert payload == {"state": "ready", "version": "v2", "model_fp": "fp123"}
    assert weights_version.main(["show", "--file", str(vf)]) == 0
    assert weights_version.main(["commit", "--file", str(vf), "--version", "v3",
                                 "--in-memory"]) == 0
    assert json.loads(vf.read_text())["in_memory"] is True


# ---------------------------------------------------------------------------
# issue_token / cli / logs / describe small gaps
# ---------------------------------------------------------------------------
def test_issue_token_cli_logs_describe_remaining(tmp_path, monkeypatch, capsys):
    with pytest.raises(SystemExit):
        issue_token.main(["--key-file", "/x"])
    class Fleet:
        def __init__(self, path): self.path = path
        def current_keys(self): return []
    monkeypatch.setattr(issue_token.identity, "FleetKeyFile", Fleet)
    assert issue_token.main(["--key-file", "/x", "--instance", "a"]) == 1
    class FleetOk(Fleet):
        def current_keys(self): return [b"key1"]
    monkeypatch.setattr(issue_token.identity, "FleetKeyFile", FleetOk)
    monkeypatch.setattr(issue_token.identity, "derive_instance_token",
                        lambda key, inst: f"tok-{inst}")
    assert issue_token.main(["--key-file", "/x", "--instance", "a",
                             "--instance", "b"]) == 0
    out = capsys.readouterr().out
    assert "a tok-a" in out and "b tok-b" in out

    # cli dispatch SystemExit/import error/usage paths.
    assert cli.main([]) == 0
    assert "usage: kvs3" in capsys.readouterr().out
    class ModNone:
        main = staticmethod(lambda args: (_ for _ in ()).throw(SystemExit(None)))
    monkeypatch.setattr(cli.importlib, "import_module", lambda name: ModNone())
    assert cli.main(["logs"]) == 0
    class ModStr:
        main = staticmethod(lambda args: (_ for _ in ()).throw(SystemExit("bad")))
    monkeypatch.setattr(cli.importlib, "import_module", lambda name: ModStr())
    assert cli.main(["logs"]) == 1
    monkeypatch.setattr(cli.importlib, "import_module",
                        lambda name: (_ for _ in ()).throw(ImportError("missing")))
    assert cli.main(["logs"]) == 70
    capsys.readouterr()

    # logs filter branches and file error/success.
    lines = ["\n", "not-json\n", json.dumps(["list"]) + "\n",
             json.dumps({"event": "e", "msg": "1"}) + "\n"]
    assert list(logs.filter_lines(lines, event="e")) == [lines[3].rstrip("\n")]
    assert logs.main(["--file", str(tmp_path / "missing")], stdout=io.StringIO()) == 2
    f = tmp_path / "in.log"
    f.write_text(lines[3], encoding="utf-8")
    out = io.StringIO()
    assert logs.main(["--file", str(f)], stdout=out) == 0
    assert "msg" in out.getvalue()
    capsys.readouterr()

    # describe env override and missing-family validation.
    ks = tmp_path / "ks.toml"
    ks.write_text("schema = 1\n", encoding="utf-8")
    monkeypatch.setenv("KVS3_KEYSPACE_TOML", str(ks))
    assert describe._resolve_default_keyspace() == ks
    with pytest.raises(ValueError):
        describe.load_keyspace(ks)
    monkeypatch.delenv("KVS3_KEYSPACE_TOML", raising=False)
    monkeypatch.setattr(describe, "ROOT", tmp_path)
    monkeypatch.setattr(describe, "PACKAGE_KEYSPACE", tmp_path / "missing.toml")
    assert describe._resolve_default_keyspace() == tmp_path / "ci" / "keyspace.toml"
