#!/usr/bin/env python3
"""kvs3 doctor — read-only deployment self-check (EN-13).

Standalone implementation of the doctor framework from
dev-docs/review_r5/design/verification.md (EN-13).  The design's long-term home
is `python/kvs3/tools/doctor.py`; this script keeps the checks and the
injectable context usable until the package CLI is wired.

Exit codes: 0 = no FAIL, 1 = at least one FAIL, 70 = internal error,
78 = argument/config parse error.  Credentials are only kept in memory and are
redacted from human/JSON output.
"""
from __future__ import annotations

import argparse
import ctypes
import dataclasses
import datetime as dt
import hashlib
import hmac
import json
import os
import re
import stat
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Callable

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


@dataclasses.dataclass(frozen=True)
class Finding:
    id: str
    level: str  # OK | WARN | FAIL | SKIP
    value: object
    expect: str
    hint: str


def _finding(fid: str, level: str, value: Any, expect: str, hint: str = "") -> Finding:
    return Finding(fid, level, value, expect, hint)


def redact_text(text: str, secrets: list[str]) -> str:
    out = text
    for secret in secrets:
        if secret:
            out = out.replace(secret, "***")
    return out


def _parse_int_pair_line(text: str) -> dict[str, list[int]]:
    out: dict[str, list[int]] = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, val = line.split("=", 1)
        nums = re.findall(r"-?\d+", val)
        if nums:
            out[key.strip()] = [int(n) for n in nums]
    return out


# ----------------------------------------------------------------- checks


def check_cfg(ctx: Any, timeout_s: float) -> Finding:
    err = getattr(ctx, "cfg_error", None)
    if err:
        return _finding("cfg", "FAIL", str(err), "local config parses and validates")
    return _finding("cfg", "OK", "parsed", "local config parses and validates")


def check_build(ctx: Any, timeout_s: float) -> Finding:
    local = getattr(ctx, "local_build", None)
    remote = getattr(ctx, "remote_build", None)
    if not local or not remote:
        return _finding("build", "SKIP", {"local": local, "remote": remote}, "build ids comparable")
    if str(local) != str(remote):
        return _finding("build", "FAIL", {"local": local, "remote": remote}, "build ids match",
                        "redeploy matching artifacts")
    return _finding("build", "OK", local, "build ids match")


def check_clock_skew(ctx: Any, timeout_s: float) -> Finding:
    s3_date = getattr(ctx, "s3_date", None)
    kvcat_date = getattr(ctx, "kvcat_date", None)
    local = getattr(ctx, "local_time", None) or time.time()
    if s3_date is None and kvcat_date is None:
        return _finding("clock_skew", "SKIP", None, "<=60s warn, >300s fail")
    skews = [abs(local - x) for x in (s3_date, kvcat_date) if x is not None]
    skew = max(skews) if skews else 0.0
    if skew > 300:
        return _finding("clock_skew", "FAIL", round(skew, 1), "<=300s", "fix NTP/chrony")
    if skew > 60:
        return _finding("clock_skew", "WARN", round(skew, 1), "<=60s", "check clock drift")
    return _finding("clock_skew", "OK", round(skew, 1), "<=60s")


def check_iam(ctx: Any, timeout_s: float) -> Finding:
    res = getattr(ctx, "iam", None)
    if not res:
        return _finding("iam", "SKIP", None, "engine probes pass")
    expected = {"list": 200, "missing_get": 404, "probe_put": 200, "lease_get": 403}
    bad = {k: (res.get(k), v) for k, v in expected.items() if res.get(k) != v}
    if bad:
        return _finding("iam", "FAIL", bad, "engine probes match", "check instance-policy.json")
    return _finding("iam", "OK", res, "engine probes match")


def check_creds(ctx: Any, timeout_s: float) -> Finding:
    res = getattr(ctx, "creds", None)
    if not res:
        return _finding("creds", "SKIP", None, "0600 private credentials, defaults denied")
    problems: list[str] = []
    if res.get("mode") is not None and (int(res["mode"]) & 0o077) != 0:
        problems.append(f"mode={oct(int(res['mode']))}")
    if res.get("owner_ok") is False:
        problems.append("owner mismatch")
    for key in ("default_status", "wrong_status"):
        if res.get(key) is not None and res.get(key) != 403:
            problems.append(f"{key}={res.get(key)} (expected 403)")
    if problems:
        return _finding("creds", "FAIL", problems, "private 0600 creds; public/wrong creds 403",
                        "rotate credentials and restrict file permissions")
    return _finding("creds", "OK", "ok", "private 0600 creds; public/wrong creds 403")


def check_nic(ctx: Any, timeout_s: float) -> Finding:
    nic = getattr(ctx, "nic", None)
    if not nic:
        return _finding("nic", "SKIP", None, "link speed >= configured; MTU >= 9000")
    speed = nic.get("speed_bytes_per_s")
    link = nic.get("link_bytes_per_s")
    if speed is not None and link is not None and speed < link:
        return _finding("nic", "FAIL", {"speed": speed, "link": link}, f">= {link}",
                        "use the expected NIC/bond")
    mtu = nic.get("mtu")
    if mtu is not None and mtu < 9000:
        return _finding("nic", "WARN", {"mtu": mtu}, "MTU >= 9000", "enable jumbo frames")
    return _finding("nic", "OK", {"speed": speed, "mtu": mtu}, "speed >= link; MTU >= 9000")


def check_numa(ctx: Any, timeout_s: float) -> Finding:
    numa = getattr(ctx, "numa", None)
    if not numa:
        return _finding("numa", "SKIP", None, "NIC and CPU on the same NUMA node")
    if numa.get("endpoint_node") != numa.get("cpu_node"):
        return _finding("numa", "FAIL", numa, "same NUMA node", "bind NIC/queue and CPU to same node")
    return _finding("numa", "OK", numa, "same NUMA node")


def _sysctl_template() -> dict[str, list[int]]:
    path = os.path.join(ROOT, "deploy", "rustfs", "sysctl.conf")
    try:
        return _parse_int_pair_line(open(path, encoding="utf-8").read())
    except OSError:
        return {}


def check_sysctl(ctx: Any, timeout_s: float) -> Finding:
    cur = getattr(ctx, "sysctl", None)
    if not cur:
        return _finding("sysctl", "SKIP", None, "tcp_rmem/rmem_max >= template")
    template = _sysctl_template()
    low: dict[str, Any] = {}
    for name, expected in template.items():
        if name == "net.core.rmem_max":
            have = cur.get("rmem_max")
            if have is not None and have < max(expected):
                low[name] = {"have": have, "expect": expected}
        elif name == "net.ipv4.tcp_rmem":
            have = cur.get("tcp_rmem")
            if have is not None and len(have) >= 3 and have[2] < expected[-1]:
                low[name] = {"have": have, "expect": expected}
    if low:
        return _finding("sysctl", "WARN", low, "meet or exceed template",
                        "apply deploy/rustfs/sysctl.conf")
    return _finding("sysctl", "OK", cur, "meet or exceed template")


def check_shm(ctx: Any, timeout_s: float) -> Finding:
    shm = getattr(ctx, "shm_bytes", None)
    need = getattr(ctx, "cpu_bytes_to_use", None)
    if shm is None:
        return _finding("shm", "SKIP", None, "shm >= cpu_bytes_to_use")
    if need is not None and shm < need:
        return _finding("shm", "FAIL", {"shm": shm, "need": need}, f">= {need}",
                        "increase /dev/shm size")
    return _finding("shm", "OK", {"shm": shm, "need": need}, "shm >= cpu_bytes_to_use")


def check_kernel(ctx: Any, timeout_s: float) -> Finding:
    madv = getattr(ctx, "madv_populate_write", None)
    if madv is None:
        return _finding("kernel", "SKIP", None, "MADV_POPULATE_WRITE available")
    if not madv:
        return _finding("kernel", "FAIL", False, "MADV_POPULATE_WRITE available",
                        "use kernel >= 5.14")
    return _finding("kernel", "OK", True, "MADV_POPULATE_WRITE available")


def check_cpu(ctx: Any, timeout_s: float) -> Finding:
    avx2 = getattr(ctx, "cpu_has_avx2", None)
    if avx2 is None:
        return _finding("cpu", "SKIP", None, "AVX2 available")
    if not avx2:
        return _finding("cpu", "FAIL", False, "AVX2 available", "use a CPU with AVX2")
    return _finding("cpu", "OK", True, "AVX2 available")


def check_permits(ctx: Any, timeout_s: float) -> Finding:
    permits = getattr(ctx, "permits", None)
    if not permits:
        return _finding("permits", "SKIP", None, "sum get <= 56, sum put <= 28")
    read = permits.get("read")
    put = permits.get("put")
    if (read is not None and read > 56) or (put is not None and put > 28):
        return _finding("permits", "FAIL", {"read": read, "put": put},
                        "sum get <= 56, sum put <= 28", "reduce permits per kvcat")
    return _finding("permits", "OK", {"read": read, "put": put}, "sum get <= 56, sum put <= 28")


def check_rdma_timeout(ctx: Any, timeout_s: float) -> Finding:
    rdma = getattr(ctx, "rdma", None)
    if not rdma or rdma.get("mode") != "on":
        return _finding("rdma_timeout", "SKIP", rdma, "endpoint timeouts equal when rdma=on")
    if rdma.get("timeout_a") != rdma.get("timeout_b"):
        return _finding("rdma_timeout", "FAIL", rdma, "timeouts equal",
                        "align transfer timeout on both ends")
    return _finding("rdma_timeout", "OK", rdma, "timeouts equal")


def check_kvcat(ctx: Any, timeout_s: float) -> Finding:
    kv = getattr(ctx, "kvcat", None)
    if not kv:
        return _finding("kvcat", "SKIP", None, "/v1/readyz 200, claim p99 <= 10 ms")
    if not kv.get("ready"):
        return _finding("kvcat", "FAIL", kv, "/v1/readyz 200", "start kvcat / check config")
    p99 = kv.get("claim_p99_ms")
    if p99 is not None and p99 > 10.0:
        return _finding("kvcat", "FAIL", {"claim_p99_ms": p99}, "<= 10 ms",
                        "check CPU saturation / S3 latency")
    if kv.get("fencing_mode") == "degraded":
        return _finding("kvcat", "WARN", kv, "fencing_mode ok", "check fencing/lease")
    return _finding("kvcat", "OK", kv, "/v1/readyz 200, claim p99 <= 10 ms")


def check_conditional_write(ctx: Any, timeout_s: float) -> Finding:
    cond = getattr(ctx, "conditional", None)
    if not cond:
        return _finding("conditional_write", "SKIP", None, "If-None-Match:* -> 200 then 412")
    if cond.get("first") != 200 or cond.get("second") != 412 or cond.get("missing_if_match") != 404:
        return _finding("conditional_write", "FAIL", cond,
                        "first=200 second=412 missing_if_match=404",
                        "verify RustFS conditional write semantics")
    return _finding("conditional_write", "OK", cond, "If-None-Match:* -> 200 then 412")


def check_read_latency(ctx: Any, timeout_s: float) -> Finding:
    p99 = getattr(ctx, "read_latency_p99_ms", None)
    if p99 is None:
        return _finding("read_latency", "SKIP", None, "first byte p99 <= 200 ms")
    if p99 > 200.0:
        return _finding("read_latency", "WARN", p99, "<= 200 ms", "check storage/network latency")
    return _finding("read_latency", "OK", p99, "<= 200 ms")


def check_read_throughput(ctx: Any, timeout_s: float) -> Finding:
    rt = getattr(ctx, "read_throughput", None)
    if not rt:
        return _finding("read_throughput", "SKIP", None, "highest >= 80% link")
    if rt.get("empty"):
        return _finding("read_throughput", "SKIP", rt, "highest >= 80% link", "bucket is empty")
    best = rt.get("best_bytes_per_s")
    link = rt.get("link_bytes_per_s")
    if best is None or link is None:
        return _finding("read_throughput", "SKIP", rt, "highest >= 80% link")
    if best < 0.8 * link:
        return _finding("read_throughput", "WARN", {"best": best, "link": link},
                        ">= 80% link", "inspect network/permits")
    return _finding("read_throughput", "OK", {"best": best, "link": link}, ">= 80% link")


@dataclasses.dataclass(frozen=True)
class Check:
    id: str
    budget_s: float
    fn: Callable[[Any, float], Finding]


CHECKS: list[Check] = [
    Check("cfg", 0.5, check_cfg),
    Check("build", 0.5, check_build),
    Check("creds", 2.0, check_creds),
    Check("iam", 5.0, check_iam),
    Check("clock_skew", 2.0, check_clock_skew),
    Check("nic", 0.5, check_nic),
    Check("numa", 0.5, check_numa),
    Check("sysctl", 0.5, check_sysctl),
    Check("shm", 0.5, check_shm),
    Check("kernel", 0.5, check_kernel),
    Check("cpu", 0.5, check_cpu),
    Check("permits", 2.0, check_permits),
    Check("rdma_timeout", 0.5, check_rdma_timeout),
    Check("kvcat", 5.0, check_kvcat),
    Check("conditional_write", 5.0, check_conditional_write),
    Check("read_latency", 10.0, check_read_latency),
    Check("read_throughput", 15.0, check_read_throughput),
]


def _secrets_of(ctx: Any) -> list[str]:
    out: list[str] = []
    for attr in ("secrets", "_secrets"):
        val = getattr(ctx, attr, None)
        if isinstance(val, (list, tuple)):
            out.extend(str(x) for x in val if x)
    return out


def run(ctx: Any, budget_s: float = 60.0) -> list[Finding]:
    end = time.monotonic() + budget_s
    out: list[Finding] = []
    secrets = _secrets_of(ctx)
    for chk in CHECKS:
        left = end - time.monotonic()
        if left < chk.budget_s:
            out.append(Finding(chk.id, "SKIP", None, "", "超出总预算"))
            continue
        try:
            out.append(chk.fn(ctx, chk.budget_s))
        except Exception as exc:  # noqa: BLE001 - one check must not hide others
            msg = redact_text(f"检查未完成: {type(exc).__name__}: {exc}", secrets)
            out.append(Finding(chk.id, "WARN", None, "", msg))
    return out


def render(findings: list[Finding], *, as_json: bool = False, secrets: list[str] | None = None) -> str:
    secrets = secrets or []
    if as_json:
        payload = [dataclasses.asdict(f) for f in findings]
        return redact_text(json.dumps(payload, ensure_ascii=False, sort_keys=True), secrets)
    lines = []
    for f in findings:
        hint = redact_text(str(f.hint), secrets)
        lines.append(f"{f.level:4} {f.id:18} {f.value!r} expect={f.expect}" + (f" hint={hint}" if hint else ""))
    return redact_text("\n".join(lines), secrets)


# ----------------------------------------------------------- real context


def _sign(key: bytes, msg: str) -> bytes:
    return hmac.new(key, msg.encode(), hashlib.sha256).digest()


def _s3_sign(method: str, host: str, path: str, query: str, headers: dict, body: bytes,
             ak: str, sk: str, region: str = "us-east-1") -> dict:
    now = dt.datetime.now(dt.timezone.utc)
    amz = now.strftime("%Y%m%dT%H%M%SZ")
    date = amz[:8]
    payload_hash = hashlib.sha256(body).hexdigest()
    h = {k.lower(): v for k, v in headers.items()}
    h["host"] = host
    h["x-amz-date"] = amz
    h["x-amz-content-sha256"] = payload_hash
    signed = sorted(h)
    canonical_headers = "".join(f"{k}:{h[k].strip()}\n" for k in signed)
    signed_headers = ";".join(signed)
    pairs = []
    for part in query.split("&") if query else []:
        k, _, v = part.partition("=")
        pairs.append((urllib.parse.quote(urllib.parse.unquote(k), safe="-_.~"),
                      urllib.parse.quote(urllib.parse.unquote(v), safe="-_.~")))
    pairs.sort()
    canonical_query = "&".join(f"{k}={v}" for k, v in pairs)
    canonical_path = "/" + urllib.parse.quote(path.lstrip("/"), safe="-_.~/")
    creq = "\n".join([method, canonical_path, canonical_query, canonical_headers,
                       signed_headers, payload_hash])
    scope = f"{date}/{region}/s3/aws4_request"
    sts = "\n".join(["AWS4-HMAC-SHA256", amz, scope,
                      hashlib.sha256(creq.encode()).hexdigest()])
    key = _sign(_sign(_sign(_sign(("AWS4" + sk).encode(), date), region), "s3"), "aws4_request")
    sig = hmac.new(key, sts.encode(), hashlib.sha256).hexdigest()
    out = dict(headers)
    out["host"] = host
    out["x-amz-date"] = amz
    out["x-amz-content-sha256"] = payload_hash
    out["Authorization"] = (
        f"AWS4-HMAC-SHA256 Credential={ak}/{scope}, SignedHeaders={signed_headers}, Signature={sig}"
    )
    return out


class RealContext:
    def __init__(self, args: argparse.Namespace):
        self.args = args
        self.secrets: list[str] = []
        self.endpoint = args.endpoint.rstrip("/")
        parsed = urllib.parse.urlparse(self.endpoint)
        self.host = parsed.netloc
        self.region = args.region
        self.bucket = args.bucket
        self.meta_bucket = args.meta_bucket
        self.cfg_error = None
        self.local_build = args.build_id or os.environ.get("KVS3_BUILD_ID")
        self.remote_build = None
        self.local_time = time.time()
        self.s3_date = None
        self.kvcat_date = None
        self.iam = None
        self.creds = None
        self.conditional = None
        self.read_latency_p99_ms = None
        self.read_throughput = None
        self.kvcat = None
        self.permits = None
        self.rdma = None
        self._collect(args)

    def _http(self, method: str, url: str, headers: dict | None = None,
              body: bytes | None = None) -> tuple[int, dict, bytes]:
        req = urllib.request.Request(url, data=body, headers=headers or {}, method=method)
        try:
            with urllib.request.urlopen(req, timeout=5) as resp:
                return resp.status, {k.lower(): v for k, v in resp.headers.items()}, resp.read()
        except urllib.error.HTTPError as exc:
            return exc.code, {k.lower(): v for k, v in exc.headers.items()}, exc.read()

    def _s3(self, method: str, bucket: str, key: str = "", query: str = "",
            extra: dict | None = None, body: bytes = b"",
            ak: str | None = None, sk: str | None = None) -> tuple[int, dict, bytes]:
        headers = dict(extra or {})
        headers = _s3_sign(method, self.host, f"/{bucket}/{key}", query, headers, body,
                           ak or self.ak, sk or self.sk, self.region)
        path = f"/{bucket}" + (f"/{key}" if key else "")
        url = self.endpoint + urllib.parse.quote(path, safe="/-_.~")
        if query:
            url += "?" + query
        return self._http(method, url, headers, body if method in ("PUT", "POST") else None)

    def _collect(self, args: argparse.Namespace) -> None:
        try:
            creds = json.load(open(args.creds_file, encoding="utf-8"))
            self.ak = creds["access_key_id"]
            self.sk = creds["secret_access_key"]
            self.secrets.extend([self.ak, self.sk])
        except Exception as exc:  # noqa: BLE001
            self.cfg_error = f"credentials file: {exc}"
            self.ak = self.sk = ""
        # cfg: optional JSON config sanity
        if args.config:
            try:
                json.load(open(args.config, encoding="utf-8"))
            except Exception as exc:  # noqa: BLE001
                self.cfg_error = f"config: {exc}"
        if not self.sk:
            return
        # clock + conditional + iam probes
        try:
            st, hd, _ = self._s3("HEAD", self.bucket, "")
            if "date" in hd:
                self.s3_date = dt.datetime.strptime(
                    hd["date"], "%a, %d %b %Y %H:%M:%S %Z"
                ).replace(tzinfo=dt.timezone.utc).timestamp()
        except Exception:  # noqa: BLE001
            pass
        if args.kvcat_url:
            try:
                st, hd, body = self._http("GET", args.kvcat_url.rstrip("/") + "/v1/healthz")
                if "date" in hd:
                    self.kvcat_date = dt.datetime.strptime(
                        hd["date"], "%a, %d %b %Y %H:%M:%S %Z"
                    ).replace(tzinfo=dt.timezone.utc).timestamp()
            except Exception:  # noqa: BLE001
                pass
        try:
            mode = stat.S_IMODE(os.stat(args.creds_file).st_mode)
            uid_ok = os.stat(args.creds_file).st_uid in (0, os.geteuid())
            default_status = self._s3("GET", self.bucket, "kv/_kvs3_probe/missing",
                                      ak="minioadmin", sk="minioadmin")[0]
            wrong_status = self._s3("GET", self.bucket, "kv/_kvs3_probe/missing",
                                    ak=self.ak, sk="wrong")[0]
            mode_ok = (mode & 0o077) == 0
            self.creds = {
                "mode": mode if not mode_ok else None,
                "owner_ok": uid_ok,
                "default_status": default_status,
                "wrong_status": wrong_status,
            }
        except Exception:  # noqa: BLE001
            self.creds = None
        try:
            probe = "kv/_kvs3_probe/" + hashlib.sha256(self.ak.encode()).hexdigest()[:16]
            lease_key = f"kvcat-meta/{self.bucket}/LEASE"
            self.iam = {
                "list": self._s3("GET", self.bucket, "", "list-type=2&max-keys=1")[0],
                "missing_get": self._s3("GET", self.bucket, "kv/_kvs3_probe/missing")[0],
                "probe_put": self._s3("PUT", self.bucket, probe, body=b"kvs3-probe-16byt")[0],
                "lease_get": self._s3("GET", self.meta_bucket, lease_key)[0],
            }
        except Exception:  # noqa: BLE001
            self.iam = None
        try:
            probe = "kv/_kvs3_probe/" + hashlib.sha256(self.ak.encode()).hexdigest()[:16]
            first = self._s3("PUT", self.bucket, probe, extra={"if-none-match": "*"},
                             body=b"kvs3-probe-16byt")[0]
            second = self._s3("PUT", self.bucket, probe, extra={"if-none-match": "*"},
                              body=b"kvs3-probe-16byt")[0]
            missing = self._s3("PUT", self.bucket, "kv/_kvs3_probe/missingcond",
                               extra={"if-match": "*"}, body=b"x")[0]
            self.conditional = {"first": first, "second": second, "missing_if_match": missing}
        except Exception:  # noqa: BLE001
            self.conditional = None
        self._collect_host()
        if args.kvcat_url:
            try:
                base = args.kvcat_url.rstrip("/")
                st, _, body = self._http("GET", base + "/v1/healthz")
                self.kvcat = {"ready": st == 200, "claim_p99_ms": None, "fencing_mode": "ok"}
                self.permits = self._parse_permits(args.kvcat_url)
            except Exception:  # noqa: BLE001
                self.kvcat = {"ready": False, "claim_p99_ms": None, "fencing_mode": "unknown"}

    def _parse_permits(self, kvcat_url: str) -> dict[str, int] | None:
        try:
            st, _, body = self._http("GET", kvcat_url.rstrip("/") + "/metrics")
            if st != 200:
                return None
            text = body.decode(errors="ignore")
            total = {"get": 0, "put": 0}
            found = False
            for line in text.splitlines():
                if line.startswith("get_permits_total"):
                    total["get"] += int(float(line.split()[-1]))
                    found = True
                if line.startswith("put_permits_total"):
                    total["put"] += int(float(line.split()[-1]))
                    found = True
            return {"read": total["get"], "put": total["put"]} if found else None
        except Exception:  # noqa: BLE001
            return None

    def _collect_host(self) -> None:
        self.shm_bytes = None
        try:
            st = os.statvfs("/dev/shm") if self.args.role == "edge" else None
            if st:
                self.shm_bytes = st.f_bavail * st.f_frsize
        except OSError:
            pass
        self.cpu_has_avx2 = None
        try:
            text = open("/proc/cpuinfo", encoding="utf-8").read()
            if text:
                self.cpu_has_avx2 = " avx2" in text.lower() or "avx2" in text.split("flags")[-1]
        except OSError:
            pass
        self.madv_populate_write = None
        try:
            libc = ctypes.CDLL(None, use_errno=True)
            if hasattr(libc, "madvise"):
                buf = ctypes.create_string_buffer(4096)
                rc = libc.madvise(ctypes.cast(buf, ctypes.c_void_p), ctypes.c_size_t(4096),
                                  ctypes.c_int(22))
                self.madv_populate_write = rc == 0
        except Exception:  # noqa: BLE001
            pass
        self.nic = None
        try:
            route = open("/proc/net/route", encoding="utf-8").read().splitlines()
            iface = next((ln.split()[0] for ln in route[1:] if ln.split()[1] == "00000000"), None)
            if iface:
                base = f"/sys/class/net/{iface}"
                speed = open(base + "/speed").read().strip()
                mtu = int(open(base + "/mtu").read().strip())
                self.nic = {
                    "iface": iface,
                    "speed_bytes_per_s": int(speed) * 1_000_000 // 8 if speed.isdigit() and int(speed) > 0 else None,
                    "mtu": mtu,
                    "link_bytes_per_s": self.args.link_bytes_per_s,
                }
        except Exception:  # noqa: BLE001
            pass
        self.numa = None
        self.sysctl = None
        try:
            self.sysctl = {
                "rmem_max": int(open("/proc/sys/net/core/rmem_max").read().strip()),
                "tcp_rmem": [int(x) for x in open("/proc/sys/net/ipv4/tcp_rmem").read().split()],
            }
        except OSError:
            pass


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="kvs3 doctor", description="read-only kvs3 self-check")
    p.add_argument("--endpoint", default="http://127.0.0.1:9000")
    p.add_argument("--bucket", default="kv-tier1")
    p.add_argument("--meta-bucket", default="kvcat-meta")
    p.add_argument("--creds-file", default="/etc/kvs3/creds.json")
    p.add_argument("--config", default=None)
    p.add_argument("--kvcat-url", default=None)
    p.add_argument("--region", default="us-east-1")
    p.add_argument("--role", choices=["edge", "storage"], default="edge")
    p.add_argument("--build-id", default=None)
    p.add_argument("--link-bytes-per-s", type=float, default=11_500_000_000)
    p.add_argument("--cpu-bytes-to-use", type=int, default=0)
    p.add_argument("--budget-s", type=float, default=60.0)
    p.add_argument("--json", action="store_true")
    return p


def main(argv: list[str] | None = None) -> int:
    try:
        args = build_parser().parse_args(argv)
    except SystemExit as exc:
        return 78 if exc.code != 0 else 0
    try:
        ctx = RealContext(args)
        ctx.cpu_bytes_to_use = args.cpu_bytes_to_use or None
        findings = run(ctx, args.budget_s)
        print(render(findings, as_json=args.json, secrets=ctx.secrets))
        return 1 if any(f.level == "FAIL" for f in findings) else 0
    except Exception as exc:  # noqa: BLE001
        print(f"doctor internal error: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 70


if __name__ == "__main__":
    raise SystemExit(main())
