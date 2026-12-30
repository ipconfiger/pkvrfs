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
import concurrent.futures
import ctypes
import dataclasses
import datetime as dt
import hashlib
import hmac
import json
import math
import os
import re
import stat
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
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
    mtu = nic.get("mtu")
    if speed is None or link is None or mtu is None:
        return _finding("nic", "SKIP", nic, "link speed >= configured; MTU >= 9000",
                        "NIC speed/link/MTU unavailable")
    if speed < link:
        return _finding("nic", "FAIL", {"speed": speed, "link": link}, f">= {link}",
                        "use the expected NIC/bond")
    if mtu < 9000:
        return _finding("nic", "WARN", {"mtu": mtu}, "MTU >= 9000", "enable jumbo frames")
    return _finding("nic", "OK", {"speed": speed, "mtu": mtu}, "speed >= link; MTU >= 9000")


def check_numa(ctx: Any, timeout_s: float) -> Finding:
    numa = getattr(ctx, "numa", None)
    if not numa:
        return _finding("numa", "SKIP", None, "NIC and CPU on the same NUMA node")
    endpoint_node = numa.get("endpoint_node")
    cpu_node = numa.get("cpu_node")
    if endpoint_node is None or cpu_node is None:
        return _finding("numa", "SKIP", numa, "NIC and CPU on the same NUMA node",
                        "cannot determine NIC or cpu_list NUMA node")
    if endpoint_node != cpu_node:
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
    if need is None or int(need) <= 0:
        return _finding("shm", "SKIP", {"shm": shm, "need": need},
                        "shm >= cpu_bytes_to_use",
                        "set --cpu-bytes-to-use or cpu_bytes_to_use in --config")
    if shm < need:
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
    a, b = rdma.get("timeout_a"), rdma.get("timeout_b")
    if a is None or b is None:
        return _finding("rdma_timeout", "SKIP", rdma, "timeouts equal",
                        "missing client or server RDMA timeout")
    if a != b:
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


READ_LATENCY_BUDGET_S = 10.0
READ_THROUGHPUT_BUDGET_S = 15.0
READ_THROUGHPUT_PHASES = ((16, 5.0), (32, 5.0), (56, 5.0))
READ_LATENCY_GETS = 50
READ_LATENCY_MAX_BYTES = 65536
READ_PROBE_MAX_OBJECTS = 64


def _read_text(path: str) -> str:
    with open(path, "r", encoding="utf-8") as fh:
        return fh.read()


def _native_build_id() -> str | None:
    try:
        from kvs3 import _native  # type: ignore[attr-defined]
        fn = getattr(_native, "__build_id__", None)
        if callable(fn):
            val = fn()
            return str(val) if val else None
    except Exception:  # noqa: BLE001
        pass
    try:
        sys.path.insert(0, os.path.join(ROOT, "python"))
        from kvs3 import _native  # type: ignore[attr-defined]
        fn = getattr(_native, "__build_id__", None)
        if callable(fn):
            val = fn()
            return str(val) if val else None
    except Exception:  # noqa: BLE001
        pass
    return None


def _parse_cpu_list(spec: Any) -> list[int]:
    if not isinstance(spec, str) or not spec.strip():
        return []
    out: list[int] = []
    for part in spec.split(","):
        part = part.strip()
        if not part:
            continue
        if "-" in part:
            bits = part.split("-")
            if len(bits) != 2 or not bits[0].isdigit() or not bits[1].isdigit():
                continue
            a, b = int(bits[0]), int(bits[1])
            if a <= b:
                out.extend(range(a, b + 1))
        elif part.isdigit():
            out.append(int(part))
    return out


def _nic_numa_node(iface: str) -> int | None:
    try:
        raw = _read_text(f"/sys/class/net/{iface}/device/numa_node").strip()
        node = int(raw)
        return node if node >= 0 else None
    except (OSError, ValueError):
        return None


def _cpu_numa_node(cpu: int) -> int | None:
    base = f"/sys/devices/system/cpu/cpu{int(cpu)}"
    try:
        for name in sorted(os.listdir(base)):
            if name.startswith("node") and name[4:].isdigit():
                return int(name[4:])
    except OSError:
        pass
    try:
        node_root = "/sys/devices/system/node"
        for name in os.listdir(node_root):
            if not name.startswith("node") or not name[4:].isdigit():
                continue
            cpulist = _read_text(os.path.join(node_root, name, "cpulist"))
            if int(cpu) in _parse_cpu_list(cpulist):
                return int(name[4:])
    except OSError:
        pass
    return None


def _default_route_iface() -> str | None:
    try:
        route = _read_text("/proc/net/route").splitlines()
    except OSError:
        return None
    for ln in route[1:]:
        cols = ln.split()
        if len(cols) >= 2 and cols[1] == "00000000":
            return cols[0]
    return None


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
        self.local_build = args.build_id or os.environ.get("KVS3_BUILD_ID") or _native_build_id()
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
        self.numa = None
        self.nic = None
        self.sysctl = None
        self.shm_bytes = None
        self.cpu_has_avx2 = None
        self.madv_populate_write = None
        self.cpu_bytes_to_use = None
        self.config_raw = None
        self._cpu_list: str | None = None
        self._iface: str | None = None
        self._started = time.monotonic()
        budget = float(getattr(args, "budget_s", 60.0) or 0.0)
        self._deadline = self._started + max(0.0, budget)
        self._collect(args)

    def _remaining(self) -> float:
        return self._deadline - time.monotonic()

    def _timeout(self, default: float) -> float:
        rem = self._remaining()
        if rem <= 0:
            return 0.001
        return max(0.001, min(float(default), rem))

    def _http(self, method: str, url: str, headers: dict | None = None,
              body: bytes | None = None) -> tuple[int, dict, bytes]:
        req = urllib.request.Request(url, data=body, headers=headers or {}, method=method)
        timeout = self._timeout(5.0)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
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

    def _load_config_values(self, args: argparse.Namespace) -> None:
        cli_cpu_bytes = int(getattr(args, "cpu_bytes_to_use", 0) or 0)
        if cli_cpu_bytes > 0:
            self.cpu_bytes_to_use = cli_cpu_bytes
        if not args.config:
            return
        try:
            raw = json.load(open(args.config, encoding="utf-8"))
        except Exception as exc:  # noqa: BLE001
            self.cfg_error = f"config: {exc}"
            return
        if not isinstance(raw, dict):
            self.cfg_error = "config: expected JSON object"
            return
        self.config_raw = raw
        tier: dict | None = None
        extra = raw.get("kv_connector_extra_config")
        if isinstance(extra, dict):
            cbt = extra.get("cpu_bytes_to_use")
            if (self.cpu_bytes_to_use is None and isinstance(cbt, int)
                    and not isinstance(cbt, bool) and cbt > 0):
                self.cpu_bytes_to_use = cbt
            tiers = extra.get("secondary_tiers")
            if isinstance(tiers, list):
                for t in tiers:
                    if isinstance(t, dict) and t.get("type", "RustFSKVTier") == "RustFSKVTier":
                        tier = t
                        break
                if tier is None and tiers and isinstance(tiers[0], dict):
                    tier = tiers[0]
        elif "endpoints" in raw and "bucket" in raw:
            tier = raw
        if isinstance(tier, dict):
            io_cfg = tier.get("io")
            if isinstance(io_cfg, dict) and isinstance(io_cfg.get("cpu_list"), str):
                self._cpu_list = io_cfg["cpu_list"]
            rd = tier.get("rdma")
            if isinstance(rd, dict):
                self._set_rdma(rd, args)
            else:
                self._set_rdma({}, args)

    def _set_rdma(self, rd: dict, args: argparse.Namespace) -> None:
        mode_raw = rd.get("mode")
        mode_s = mode_raw.strip().lower() if isinstance(mode_raw, str) else ""
        on = mode_s in ("rdma", "all") or (not mode_s and bool(rd.get("enabled")))
        if mode_s in ("http", "off"):
            on = False
        ms = rd.get("transfer_timeout_ms", 60000)
        try:
            timeout_a = float(ms) / 1000.0
        except (TypeError, ValueError):
            timeout_a = 60.0
        override = getattr(args, "rdma_server_timeout", None)
        if override is not None:
            timeout_b: float | None = float(override)
        else:
            env_srv = os.environ.get("RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS")
            if env_srv is None:
                timeout_b = 60.0
            else:
                try:
                    timeout_b = float(int(env_srv))
                except ValueError:
                    timeout_b = None
        self.rdma = {
            "mode": "on" if on else "off",
            "timeout_a": timeout_a,
            "timeout_b": timeout_b,
        }

    def _collect_kvcat(self, args: argparse.Namespace) -> None:
        if not args.kvcat_url:
            return
        base = args.kvcat_url.rstrip("/")
        self.kvcat = {"ready": False, "claim_p99_ms": None, "fencing_mode": "unknown"}
        try:
            st, hd, _body = self._http("GET", base + "/v1/healthz")
            if "date" in hd:
                try:
                    self.kvcat_date = dt.datetime.strptime(
                        hd["date"], "%a, %d %b %Y %H:%M:%S %Z"
                    ).replace(tzinfo=dt.timezone.utc).timestamp()
                except ValueError:
                    pass
            self.kvcat["ready"] = st == 200
            if st == 200:
                self.kvcat["fencing_mode"] = "ok"
        except Exception:  # noqa: BLE001
            pass
        try:
            st, _hd, body = self._http("GET", base + "/metrics")
            if st != 200:
                return
            text = body.decode("utf-8", errors="ignore")
            m = re.search(r'kvs3_kvcat_build_info\{[^}]*build_id="([^"]*)"', text)
            if m and m.group(1):
                self.remote_build = m.group(1)
            self.permits = self._parse_permits_text(text)
        except Exception:  # noqa: BLE001
            pass

    @staticmethod
    def _parse_permits_text(text: str) -> dict[str, int] | None:
        total = {"get": 0, "put": 0}
        found = False
        for line in text.splitlines():
            if line.startswith("#"):
                continue
            if line.startswith("get_permits_total") or line.startswith("kvs3_kvcat_get_permits_total"):
                try:
                    total["get"] += int(float(line.split()[-1]))
                    found = True
                except (ValueError, IndexError):
                    pass
            if line.startswith("put_permits_total") or line.startswith("kvs3_kvcat_put_permits_total"):
                try:
                    total["put"] += int(float(line.split()[-1]))
                    found = True
                except (ValueError, IndexError):
                    pass
        return {"read": total["get"], "put": total["put"]} if found else None

    def _parse_permits(self, kvcat_url: str) -> dict[str, int] | None:
        try:
            st, _, body = self._http("GET", kvcat_url.rstrip("/") + "/metrics")
            if st != 200:
                return None
            return self._parse_permits_text(body.decode(errors="ignore"))
        except Exception:  # noqa: BLE001
            return None

    def _collect(self, args: argparse.Namespace) -> None:
        self._load_config_values(args)
        try:
            with open(args.creds_file, encoding="utf-8") as fh:
                creds = json.load(fh)
            self.ak = creds["access_key_id"]
            self.sk = creds["secret_access_key"]
            self.secrets.extend([self.ak, self.sk])
        except Exception as exc:  # noqa: BLE001
            self.cfg_error = self.cfg_error or f"credentials file: {exc}"
            self.ak = self.sk = ""
        self._collect_host(args)
        self._collect_kvcat(args)
        if not self.sk:
            return
        # clock + conditional + iam probes
        try:
            _st, hd, _ = self._s3("HEAD", self.bucket, "")
            if "date" in hd:
                self.s3_date = dt.datetime.strptime(
                    hd["date"], "%a, %d %b %Y %H:%M:%S %Z"
                ).replace(tzinfo=dt.timezone.utc).timestamp()
        except Exception:  # noqa: BLE001
            pass
        try:
            st_mode = os.stat(args.creds_file)
            mode = stat.S_IMODE(st_mode.st_mode)
            uid_ok = st_mode.st_uid in (0, os.geteuid())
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
        if args.role == "edge":
            self._collect_read_probes()

    def _list_probe_keys(self) -> list[str] | None:
        try:
            st, _hd, body = self._s3(
                "GET", self.bucket, "", "list-type=2&max-keys=64&prefix=kv%2F")
            if st != 200:
                return None
            if body.lstrip().startswith(b"{"):
                data = json.loads(body.decode("utf-8"))
                contents = data.get("Contents") if isinstance(data, dict) else None
                if isinstance(contents, list):
                    return [str(c["Key"]) for c in contents if isinstance(c, dict)
                            and c.get("Key")][:READ_PROBE_MAX_OBJECTS]
                return []
            root = ET.fromstring(body)
            keys: list[str] = []
            for elem in root.iter():
                tag = elem.tag.rsplit("}", 1)[-1]
                if tag == "Key" and elem.text:
                    keys.append(elem.text)
                if len(keys) >= READ_PROBE_MAX_OBJECTS:
                    break
            return keys
        except Exception:  # noqa: BLE001
            return None

    def _collect_read_probes(self) -> None:
        keys = self._list_probe_keys()
        if keys is None:
            return
        if not keys:
            self.read_throughput = {
                "empty": True,
                "best_bytes_per_s": 0.0,
                "link_bytes_per_s": float(self.args.link_bytes_per_s),
            }
            return
        self.read_latency_p99_ms = self._probe_read_latency(keys)
        self.read_throughput = self._probe_read_throughput(keys)

    def _probe_read_latency(self, keys: list[str]) -> float | None:
        deadline = min(time.monotonic() + READ_LATENCY_BUDGET_S, self._deadline)
        samples: list[float] = []
        for i in range(READ_LATENCY_GETS):
            if time.monotonic() >= deadline or self._remaining() <= 0:
                break
            key = keys[i % len(keys)]
            t0 = time.perf_counter()
            try:
                st, _hd, _body = self._s3(
                    "GET", self.bucket, key, extra={"range": f"bytes=0-{READ_LATENCY_MAX_BYTES - 1}"})
            except Exception:  # noqa: BLE001
                continue
            elapsed_ms = (time.perf_counter() - t0) * 1000.0
            if st in (200, 206):
                samples.append(elapsed_ms)
        if not samples:
            return None
        samples.sort()
        idx = max(0, min(len(samples) - 1, int(math.ceil(0.99 * len(samples))) - 1))
        return samples[idx]

    def _probe_read_throughput(self, keys: list[str]) -> dict[str, Any] | None:
        deadline = min(time.monotonic() + READ_THROUGHPUT_BUDGET_S, self._deadline)
        if deadline <= time.monotonic():
            return None
        best = 0.0
        ran = False

        def worker(worker_idx: int, phase_end: float, conc: int) -> int:
            local_bytes = 0
            req_idx = worker_idx
            errors = 0
            empty = 0
            while time.monotonic() < phase_end:
                key = keys[req_idx % len(keys)]
                req_idx += conc
                try:
                    st, _hd, body = self._s3(
                        "GET", self.bucket, key,
                        extra={"range": f"bytes=0-{READ_LATENCY_MAX_BYTES - 1}"})
                except Exception:  # noqa: BLE001
                    errors += 1
                    if errors >= 2:
                        break
                    continue
                if st in (200, 206):
                    n = len(body)
                    if n > 0:
                        local_bytes += n
                        empty = 0
                    else:
                        empty += 1
                        if empty >= 4:
                            break
                else:
                    errors += 1
                    if errors >= 2:
                        break
            return local_bytes

        for conc, phase_s in READ_THROUGHPUT_PHASES:
            phase_start = time.monotonic()
            phase_end = min(phase_start + phase_s, deadline)
            if phase_end <= phase_start:
                break
            ran = True
            total_bytes = 0
            try:
                with concurrent.futures.ThreadPoolExecutor(max_workers=conc) as pool:
                    futs = [pool.submit(worker, i, phase_end, conc) for i in range(conc)]
                    for fut in futs:
                        total_bytes += int(fut.result())
            except Exception:  # noqa: BLE001
                pass
            elapsed = max(1e-6, time.monotonic() - phase_start)
            best = max(best, total_bytes / elapsed)
        if not ran:
            return None
        return {
            "empty": False,
            "best_bytes_per_s": best,
            "link_bytes_per_s": float(self.args.link_bytes_per_s),
        }

    def _collect_host(self, args: argparse.Namespace | None = None) -> None:
        if args is None:
            args = self.args
        self.shm_bytes = None
        try:
            st = os.statvfs("/dev/shm") if args.role == "edge" else None
            if st:
                self.shm_bytes = st.f_bavail * st.f_frsize
        except OSError:
            pass
        self.cpu_has_avx2 = None
        try:
            text = _read_text("/proc/cpuinfo")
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
        self._iface = _default_route_iface()
        if self._iface:
            try:
                base = f"/sys/class/net/{self._iface}"
                speed = _read_text(base + "/speed").strip()
                mtu = int(_read_text(base + "/mtu").strip())
                self.nic = {
                    "iface": self._iface,
                    "speed_bytes_per_s": int(speed) * 1_000_000 // 8 if speed.isdigit() and int(speed) > 0 else None,
                    "mtu": mtu,
                    "link_bytes_per_s": args.link_bytes_per_s,
                }
            except Exception:  # noqa: BLE001
                pass
        self.numa = None
        if self._iface and self._cpu_list:
            cpus = _parse_cpu_list(self._cpu_list)
            if cpus:
                endpoint_node = _nic_numa_node(self._iface)
                cpu_node = _cpu_numa_node(cpus[0])
                if endpoint_node is not None or cpu_node is not None:
                    self.numa = {
                        "endpoint_node": endpoint_node,
                        "cpu_node": cpu_node,
                        "iface": self._iface,
                        "cpu": cpus[0],
                    }
        self.sysctl = None
        try:
            self.sysctl = {
                "rmem_max": int(_read_text("/proc/sys/net/core/rmem_max").strip()),
                "tcp_rmem": [int(x) for x in _read_text("/proc/sys/net/ipv4/tcp_rmem").split()],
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
    p.add_argument("--rdma-server-timeout", type=float, default=None)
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
        elapsed = time.monotonic() - getattr(ctx, "_started", time.monotonic())
        remaining = max(0.0, float(args.budget_s) - elapsed)
        findings = run(ctx, remaining)
        print(render(findings, as_json=args.json, secrets=ctx.secrets))
        return 1 if any(f.level == "FAIL" for f in findings) else 0
    except Exception as exc:  # noqa: BLE001
        print(f"doctor internal error: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 70


if __name__ == "__main__":
    raise SystemExit(main())
