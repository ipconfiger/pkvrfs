"""Pass 2 doctor/supervision regression tests (C188-C197, C206)."""
from __future__ import annotations

import datetime as dt
import importlib.util
import json
import os
import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace


def _load_doctor():
    root = Path(__file__).resolve().parents[2]
    spec = importlib.util.spec_from_file_location(
        "kvs3_doctor_pass2_unit", root / "scripts" / "kvs3_doctor.py")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


doctor = _load_doctor()


def _by_id(findings):
    return {f.id: f for f in findings}


def _base_ctx(**kw):
    defaults = dict(
        role="edge",
        cfg_error=None,
        cfg_present=True,
        build={},
        local_build="abc",
        remote_build="abc",
        s3_date=None,
        kvcat_date=None,
        local_time=time.time(),
        iam=None,
        creds=None,
        nic=None,
        numa=None,
        sysctl=None,
        shm_bytes=None,
        cpu_bytes_to_use=None,
        madv_populate_write=None,
        cpu_has_avx2=None,
        permits=None,
        rdma=None,
        kvcat=None,
        conditional=None,
        read_latency_p99_ms=None,
        read_throughput=None,
        rustfs_env=None,
        disks=None,
        storage_l0=None,
        meta_bucket="kvcat-meta",
        bucket="kv-tier1",
    )
    defaults.update(kw)
    return SimpleNamespace(**defaults)


def _recording_real(tmp_path, *, kvcat_urls=None, extra_args=None):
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
            if method == "GET" and key == "":
                return 200, {}, b"<ListBucketResult/>"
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


def test_c188_conditional_probe_key_distinct_from_iam_probe(tmp_path):
    ctx = _recording_real(tmp_path)
    iam_puts = [c for c in ctx.s3_calls
                if c[0] == "PUT" and c[3].get("if-none-match") is None
                and c[3].get("if-match") is None
                and c[2].startswith("kv/_kvs3_probe/")]
    cond_puts = [c for c in ctx.s3_calls if c[0] == "PUT" and "if-none-match" in c[3]]
    assert iam_puts and cond_puts
    assert cond_puts[0][2] != iam_puts[0][2]
    assert cond_puts[0][2] == cond_puts[1][2]
    assert ctx.conditional == {"first": 200, "second": 412, "missing_if_match": 404}
    assert _by_id(doctor.run(ctx, budget_s=60))["conditional_write"].level == "OK"


def test_c189_sigv4_canonical_path_matches_request_url(monkeypatch, tmp_path):
    ctx = doctor.RealContext.__new__(doctor.RealContext)
    ctx.endpoint = "http://s3:9000"
    ctx.host = "s3:9000"
    ctx.ak = "ak"
    ctx.sk = "sk"
    ctx.region = "us-east-1"
    ctx._deadline = time.monotonic() + 5.0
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
    ctx = _base_ctx()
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


def test_c190_collect_kvcat_uses_readyz(tmp_path):
    ctx = _recording_real(tmp_path, kvcat_urls=["http://k1:7070"])
    assert ctx.kvcat["ready"] is True
    assert ctx.kvcat["claim_p99_ms"] == 0.5
    assert ctx.kvcat["fencing_mode"] == "ok"

    class FailReady(type(ctx)):
        def _http(self, method, url, headers=None, body=None):
            if url.endswith("/v1/readyz"):
                return 503, {}, json.dumps(
                    {"ready": False, "degraded": ["fencing_degraded"]}).encode()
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


def test_c191_multiple_kvcat_urls_sum_permits(tmp_path):
    ctx = _recording_real(tmp_path, kvcat_urls=["http://k1:7070", "http://k2:7070"])
    assert ctx.permits == {"read": 60, "put": 30}
    assert doctor.check_permits(ctx, 1.0).level == "FAIL"
    assert doctor.RealContext._parse_permits_text(
        "kvs3_kvcat_get_permits_total 56\nkvs3_kvcat_put_permits_total 28\n"
    ) == {"read": 56, "put": 28}


def test_c193_cfg_absent_skip_invalid_fail_and_host_before_creds(
        monkeypatch, tmp_path):
    ctx = _recording_real(tmp_path)
    assert _by_id(doctor.run(ctx, budget_s=60))["cfg"].level == "SKIP"
    bad = tmp_path / "bad.json"
    bad.write_text(json.dumps({"kv_connector": "OffloadingConnector"}),
                   encoding="utf-8")
    ctx_bad = _recording_real(tmp_path, extra_args=["--config", str(bad)])
    assert ctx_bad.cfg_error
    assert _by_id(doctor.run(ctx_bad, budget_s=60))["cfg"].level == "FAIL"

    class HostReal(doctor.RealContext):
        def _http(self, method, url, headers=None, body=None):
            if url.endswith("/v1/readyz"):
                return 200, {}, b'{"ready":true,"degraded":[]}'
            if url.endswith("/metrics"):
                return 200, {}, b""
            return 404, {}, b""

    monkeypatch.setattr(doctor, "_default_route_iface", lambda: "eth0")
    monkeypatch.setattr(doctor, "_nic_numa_node", lambda iface: 0)
    monkeypatch.setattr(doctor, "_cpu_numa_node", lambda cpu: 0)
    monkeypatch.setattr(doctor, "_read_text", lambda p: (
        "avx2" if p == "/proc/cpuinfo"
        else ("268435456" if p.endswith("rmem_max") else "4096 131072 134217728")))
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
    monkeypatch.setattr(doctor, "_read_text", lambda path: (_ for _ in ()).throw(
        OSError(path)))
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
    ctx = _base_ctx()
    ctx.sysctl = {"rmem_max": 1024, "tcp_rmem": [4096, 131072, 1024]}
    assert doctor.check_sysctl(ctx, 1.0).level == "WARN"
    ctx.sysctl = {"rmem_max": 268435456, "tcp_rmem": [4096, 131072, 134217728]}
    assert doctor.check_sysctl(ctx, 1.0).level == "OK"


def test_c197_storage_role_checks():
    ctx = _base_ctx(role="storage", meta_bucket="kvcat-meta", bucket="kv-tier1")
    ctx.rustfs_env = {"RUSTFS_LOCKLESS_CACHE_BUCKETS": "kvcat-meta",
                      "RUSTFS_ACCESS_KEY": "plain"}
    ctx.disks = [{"name": "nvme0n1", "healthy": False, "detail": "state=dead"}]
    ctx.storage_l0 = {"bytes_per_s": 1_000_000, "target_bytes_per_s": 10_000_000_000}
    findings = _by_id(doctor.run(ctx, budget_s=60))
    assert set(findings) == {"storage_env", "storage_disk", "storage_l0"}
    assert findings["storage_env"].level == "FAIL"
    assert findings["storage_disk"].level == "FAIL"
    assert findings["storage_l0"].level == "WARN"
    ctx.rustfs_env = {"RUSTFS_LOCKLESS_CACHE_BUCKETS": ""}
    ctx.disks = [{"name": "nvme0n1", "healthy": True, "detail": ""}]
    ctx.storage_l0 = {"bytes_per_s": 10_000_000_000,
                      "target_bytes_per_s": 10_000_000_000}
    findings = _by_id(doctor.run(ctx, budget_s=60))
    assert all(f.level == "OK" for f in findings.values())


def test_c206_real_context_and_concurrent_probe_drain(tmp_path):
    from kvs3.tools import probe, serve
    ctx = _recording_real(tmp_path, kvcat_urls=["http://k1:7070"])
    findings = _by_id(doctor.run(ctx, budget_s=60))
    assert findings["iam"].level == "OK"
    assert findings["creds"].level == "OK"
    assert findings["conditional_write"].level == "OK"
    assert findings["kvcat"].level == "OK"

    state_dir = str(tmp_path / "serve-state")
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8123,
                            engine_id="eng-c206", freed=0, now=0.0)

    def http_get(url, timeout=2.0):
        return 200, ("vllm:num_requests_running 0\n"
                     "vllm:num_requests_waiting 0\n"
                     "vllm:kv_offload_rustfs_ready 1\n"
                     "vllm:kv_offload_rustfs_miss_only 0\n")

    results = []

    def run_probe():
        results.append(probe.probe_tier(state_dir, http_get=http_get))

    def run_drain():
        results.append(serve.drain(timeout=0.5, state_dir=state_dir,
                                   http_get=http_get))

    threads = [threading.Thread(target=run_probe) for _ in range(4)]
    threads.append(threading.Thread(target=run_drain))
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=5.0)
    assert results and all(rc == 0 for rc in results)
    st = probe.read_state(state_dir)
    assert st is not None
    assert st["engine_id"] == "eng-c206" and st["port"] == 8123
    assert st["pid"] == os.getpid() and st["draining"] is True



def test_c191_permits_parser_supports_kind_labeled_and_prefixed_names():
    parse = doctor.RealContext._parse_permits_text
    assert parse(
        'kvs3_kvcat_permits_total{kind="get"} 56\n'
        'kvs3_kvcat_permits_total{kind="put"} 28\n'
    ) == {"read": 56, "put": 28}
    assert parse(
        "kvs3_kvcat_get_permits_total 30\n"
        'kvs3_kvcat_put_permits_total{bucket="kv"} 15\n'
        "get_permits_total 26\n"
    ) == {"read": 56, "put": 15}
    assert parse("no permit metrics\n") is None
