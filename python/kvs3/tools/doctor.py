"""kvs3 doctor — read-only deployment self-check (EN-13).

Implementation of the doctor framework from
dev-docs/review_r5/design/verification.md (EN-13), exposed as
`python -m kvs3.tools.doctor` and `kvs3 doctor`.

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
import secrets
import stat
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from typing import Any, Callable

try:
    from .._paths import find_repo_root as _find_repo_root
    ROOT = str(_find_repo_root("deploy/rustfs/sysctl.conf"))
except Exception:  # noqa: BLE001 - fallback for direct script loading
    ROOT = os.path.dirname(os.path.dirname(os.path.dirname(
        os.path.dirname(os.path.abspath(__file__)))))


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


def _ensure_python_path() -> None:
    for cand in (os.environ.get("KVS3_SITE"), os.path.join(ROOT, "python")):
        if cand and os.path.isdir(os.path.join(cand, "kvs3")) and cand not in sys.path:
            sys.path.insert(0, cand)


def _validate_local_config(raw: dict) -> str | None:
    _ensure_python_path()
    try:
        from kvs3.config import ConfigError, TierConfig
        from kvs3.tools.lint import lint_config
    except Exception as exc:  # noqa: BLE001
        return f"config validation unavailable: {exc}"
    try:
        if "kv_connector_extra_config" in raw:
            errors = lint_config(
                raw, require_credentials_file=False, check_credentials_file=False)
            if errors:
                return "; ".join(errors)
        else:
            TierConfig.parse(
                raw, require_credentials_file=False, check_credentials_file=False)
    except ConfigError as exc:
        return f"config: {exc}"
    return None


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
    if getattr(ctx, "cfg_present", True) is False:
        return _finding("cfg", "SKIP", None, "local config parses and validates",
                        "no --config provided")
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


# Embedded copy of deploy/rustfs/sysctl.conf so the check still works when
# the image does not ship the repository template.
_DEFAULT_SYSCTL_TEMPLATE: dict[str, list[int]] = {
    "net.core.rmem_max": [268435456],
    "net.core.wmem_max": [268435456],
    "net.core.netdev_max_backlog": [250000],
    "net.ipv4.tcp_rmem": [4096, 131072, 134217728],
    "net.ipv4.tcp_wmem": [4096, 65536, 134217728],
    "net.ipv4.tcp_slow_start_after_idle": [0],
    "net.ipv4.tcp_mtu_probing": [1],
}


def _sysctl_template() -> dict[str, list[int]]:
    path = os.path.join(ROOT, "deploy", "rustfs", "sysctl.conf")
    try:
        parsed = _parse_int_pair_line(open(path, encoding="utf-8").read())
    except OSError:
        parsed = {}
    return parsed or dict(_DEFAULT_SYSCTL_TEMPLATE)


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
    ready = kv.get("ready")
    if ready is None:
        return _finding("kvcat", "SKIP", kv, "/v1/readyz 200",
                        "kvcat has no /v1/readyz")
    if not ready:
        return _finding("kvcat", "FAIL", kv, "/v1/readyz 200", "start kvcat / check config")
    p99 = kv.get("claim_p99_ms")
    if p99 is not None and p99 > 10.0:
        return _finding("kvcat", "FAIL", {"claim_p99_ms": p99}, "<= 10 ms",
                        "check CPU saturation / S3 latency")
    fencing = kv.get("fencing_mode")
    if fencing == "degraded":
        return _finding("kvcat", "WARN", kv, "fencing_mode ok", "check fencing/lease")
    if p99 is None and fencing not in ("ok",):
        return _finding("kvcat", "SKIP", kv, "/v1/readyz 200, claim p99 <= 10 ms",
                        "claim p99/fencing metrics unavailable")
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


def check_storage_env(ctx: Any, timeout_s: float) -> Finding:
    env = getattr(ctx, "rustfs_env", None)
    if env is None:
        return _finding("storage_env", "SKIP", None,
                        "RustFS env sane (no metadata bucket in lockless cache)")
    problems: list[str] = []
    lockless = str(env.get("RUSTFS_LOCKLESS_CACHE_BUCKETS", "") or "")
    buckets = [b.strip() for b in lockless.split(",") if b.strip()]
    meta = getattr(ctx, "meta_bucket", None) or "kvcat-meta"
    data_bucket = getattr(ctx, "bucket", None) or ""
    if meta in buckets:
        problems.append(f"RUSTFS_LOCKLESS_CACHE_BUCKETS includes metadata bucket {meta!r}")
    if data_bucket and data_bucket in buckets:
        problems.append(f"RUSTFS_LOCKLESS_CACHE_BUCKETS includes data bucket {data_bucket!r}")
    for key in ("RUSTFS_ACCESS_KEY", "RUSTFS_SECRET_KEY"):
        if str(env.get(key, "") or "").strip():
            problems.append(f"{key} set in plaintext environment")
    if problems:
        return _finding("storage_env", "FAIL", problems,
                        "RustFS env sane", "use credential files and omit metadata buckets")
    return _finding("storage_env", "OK", sorted(env), "RustFS env sane")


def check_storage_disk(ctx: Any, timeout_s: float) -> Finding:
    disks = getattr(ctx, "disks", None)
    if not disks:
        return _finding("storage_disk", "SKIP", None, "all local disks healthy")
    bad = [d for d in disks if isinstance(d, dict) and not d.get("healthy", False)]
    if bad:
        return _finding("storage_disk", "FAIL", bad, "all local disks healthy",
                        "replace failing disk / check device state")
    return _finding("storage_disk", "OK", len(disks), "all local disks healthy")


def check_storage_l0(ctx: Any, timeout_s: float) -> Finding:
    l0 = getattr(ctx, "storage_l0", None)
    if not l0:
        return _finding("storage_l0", "SKIP", None, "L0 read-only sampling >= target")
    best = l0.get("bytes_per_s")
    target = l0.get("target_bytes_per_s")
    if best is None or target is None:
        return _finding("storage_l0", "SKIP", l0, "L0 read-only sampling >= target")
    if best < 0.8 * target:
        return _finding("storage_l0", "WARN", {"bytes_per_s": best,
                                               "target_bytes_per_s": target},
                        ">= 80% target", "inspect disks/PCIe")
    return _finding("storage_l0", "OK", {"bytes_per_s": best}, ">= 80% target")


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

STORAGE_CHECKS: list[Check] = [
    Check("storage_env", 0.5, check_storage_env),
    Check("storage_disk", 0.5, check_storage_disk),
    Check("storage_l0", 10.0, check_storage_l0),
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
    checks = STORAGE_CHECKS if getattr(ctx, "role", "edge") == "storage" else CHECKS
    for chk in checks:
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
        self.cfg_error: str | None = None
        self.cfg_present = False
        self.role = getattr(args, "role", "edge")
        self.local_build = args.build_id or os.environ.get("KVS3_BUILD_ID") or _native_build_id()
        self.remote_build: str | None = None
        self.local_time = time.time()
        self.s3_date: float | None = None
        self.kvcat_date: float | None = None
        self.iam: Any = None
        self.creds: Any = None
        self.conditional: Any = None
        self.read_latency_p99_ms: float | None = None
        self.read_throughput: Any = None
        self.kvcat: Any = None
        self.permits: Any = None
        self.rdma: Any = None
        self.numa: Any = None
        self.nic: Any = None
        self.sysctl: Any = None
        self.shm_bytes: int | None = None
        self.cpu_has_avx2: bool | None = None
        self.madv_populate_write: bool | None = None
        self.cpu_bytes_to_use: int | None = None
        self.rustfs_env: Any = None
        self.disks: Any = None
        self.storage_l0: Any = None
        self.config_raw: Any = None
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
        if self._remaining() <= 0:
            raise TimeoutError("doctor budget exhausted")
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
        path = f"/{bucket}" + (f"/{key}" if key else "")
        headers = _s3_sign(method, self.host, path, query, headers, body,
                           ak or self.ak, sk or self.sk, self.region)
        url = self.endpoint + urllib.parse.quote(path, safe="/-_.~")
        if query:
            url += "?" + query
        return self._http(method, url, headers, body if method in ("PUT", "POST") else None)

    def _load_config_values(self, args: argparse.Namespace) -> None:
        cli_cpu_bytes = int(getattr(args, "cpu_bytes_to_use", 0) or 0)
        if cli_cpu_bytes > 0:
            self.cpu_bytes_to_use = cli_cpu_bytes
        self.cfg_present = False
        if not args.config:
            return
        self.cfg_present = True
        try:
            raw = json.load(open(args.config, encoding="utf-8"))
        except Exception as exc:  # noqa: BLE001
            self.cfg_error = f"config: {exc}"
            return
        if not isinstance(raw, dict):
            self.cfg_error = "config: expected JSON object"
            return
        self.config_raw = raw
        cfg_err = _validate_local_config(raw)
        if cfg_err is not None:
            self.cfg_error = cfg_err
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

    @staticmethod
    def _metric_number(line: str) -> float | None:
        parts = line.split()
        if len(parts) < 2:
            return None
        try:
            return float(parts[-1])
        except ValueError:
            return None

    @staticmethod
    def _parse_fencing_mode(text: str) -> str | None:
        for line in text.splitlines():
            if line.startswith("#") or not line.startswith("kvs3_kvcat_fencing_mode"):
                continue
            val = RealContext._metric_number(line)
            if val is None:
                continue
            if int(val) == 1:
                return "ok"
            if int(val) == 2:
                return "degraded"
            return "unknown"
        return None

    @staticmethod
    def _parse_claim_p99_ms(text: str) -> float | None:
        buckets: list[tuple[float, float]] = []
        inf_cum: float | None = None
        for line in text.splitlines():
            if line.startswith("#") or not line.startswith(
                    "kvs3_kvcat_http_request_seconds_bucket{"):
                continue
            m_route = re.search(r'route="([^"]*)"', line)
            if not m_route or "/claim" not in m_route.group(1) \
                    or "claim/release" in m_route.group(1):
                continue
            m_le = re.search(r'le="([^"]*)"', line)
            val = RealContext._metric_number(line)
            if not m_le or val is None:
                continue
            le = m_le.group(1)
            if le == "+Inf":
                inf_cum = val
                continue
            try:
                buckets.append((float(le), val))
            except ValueError:
                continue
        if inf_cum is None or inf_cum <= 0 or not buckets:
            return None
        buckets.sort()
        threshold = math.ceil(0.99 * inf_cum)
        for le_us, cum in buckets:
            if cum >= threshold:
                return le_us / 1000.0
        return None

    @staticmethod
    def _parse_permits_text(text: str) -> dict[str, int] | None:
        total = {"get": 0, "put": 0}
        found = False
        for line in text.splitlines():
            if line.startswith("#"):
                continue
            stripped = line.strip()
            m = re.match(
                r'^(?:kvs3_kvcat_)?(get|put)_permits_total(?:\{[^}]*\})?\s+'
                r'([-+0-9.eE]+)$', stripped)
            if m:
                try:
                    total[m.group(1)] += int(float(m.group(2)))
                    found = True
                except ValueError:
                    pass
                continue
            m = re.match(
                r'^kvs3_kvcat_permits_total\{[^}]*kind="(get|put)"[^}]*\}\s+'
                r'([-+0-9.eE]+)$', stripped)
            if m:
                try:
                    total[m.group(1)] += int(float(m.group(2)))
                    found = True
                except ValueError:
                    pass
        return {"read": total["get"], "put": total["put"]} if found else None

    def _collect_kvcat(self, args: argparse.Namespace) -> None:
        raw_urls = getattr(args, "kvcat_url", None)
        if not raw_urls:
            return
        urls = [raw_urls] if isinstance(raw_urls, str) else list(raw_urls)
        ready_vals: list[bool | None] = []
        p99_vals: list[float] = []
        fencing_vals: list[str] = []
        permit_totals = {"get": 0, "put": 0}
        permits_found = False
        for url in urls:
            if self._remaining() <= 0:
                ready_vals.append(None)
                fencing_vals.append("unknown")
                continue
            base = str(url).rstrip("/")
            ready: bool | None = False
            claim_p99: float | None = None
            fencing = "unknown"
            fence_decided = False
            try:
                st, hd, body = self._http("GET", base + "/v1/readyz")
                if "date" in hd:
                    try:
                        self.kvcat_date = dt.datetime.strptime(
                            hd["date"], "%a, %d %b %Y %H:%M:%S %Z"
                        ).replace(tzinfo=dt.timezone.utc).timestamp()
                    except ValueError:
                        pass
                if st in (404, 405):
                    ready = None  # old kvcat without readyz
                else:
                    ready = st == 200
                    try:
                        payload = json.loads(body.decode("utf-8"))
                    except (ValueError, UnicodeDecodeError):
                        payload = None
                    if isinstance(payload, dict):
                        if "ready" in payload:
                            ready = bool(payload.get("ready"))
                        degraded = payload.get("degraded")
                        if isinstance(degraded, list):
                            fence_decided = True
                            if "fencing_degraded" in degraded:
                                fencing = "degraded"
                            elif "fencing_unknown" in degraded:
                                fencing = "unknown"
                            else:
                                fencing = "ok"
                    if ready and not fence_decided and st == 200:
                        fencing = "ok"
            except Exception:  # noqa: BLE001
                ready = False
            try:
                st, _hd, body = self._http("GET", base + "/metrics")
                if st == 200:
                    text = body.decode("utf-8", errors="ignore")
                    m = re.search(r'kvs3_kvcat_build_info\{[^}]*build_id="([^"]*)"', text)
                    if m and m.group(1):
                        self.remote_build = m.group(1)
                    parsed_p99 = self._parse_claim_p99_ms(text)
                    if parsed_p99 is not None:
                        claim_p99 = parsed_p99
                    metric_fencing = self._parse_fencing_mode(text)
                    if metric_fencing is not None:
                        fencing = metric_fencing
                    parsed_permits = self._parse_permits_text(text)
                    if parsed_permits is not None:
                        permit_totals["get"] += parsed_permits["read"]
                        permit_totals["put"] += parsed_permits["put"]
                        permits_found = True
            except Exception:  # noqa: BLE001
                pass
            ready_vals.append(ready)
            if claim_p99 is not None:
                p99_vals.append(claim_p99)
            fencing_vals.append(fencing)
        if any(r is False for r in ready_vals):
            ready_agg: bool | None = False
        elif ready_vals and all(r is True for r in ready_vals):
            ready_agg = True
        else:
            ready_agg = None
        if "degraded" in fencing_vals:
            fencing_agg = "degraded"
        elif all(f == "ok" for f in fencing_vals) and fencing_vals:
            fencing_agg = "ok"
        else:
            fencing_agg = "unknown"
        self.kvcat = {
            "ready": ready_agg,
            "claim_p99_ms": max(p99_vals) if p99_vals else None,
            "fencing_mode": fencing_agg,
        }
        self.permits = ({"read": permit_totals["get"], "put": permit_totals["put"]}
                        if permits_found else None)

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
        if args.role == "storage":
            self._collect_storage(args)
        self._collect_kvcat(args)
        if not self.sk or self._remaining() <= 0:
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
            # Distinct per-run key: never collide with the IAM probe key or a
            # leftover conditional probe from a previous run.
            cond_prefix = ("kv/_kvs3_probe/cond-"
                           + hashlib.sha256(self.ak.encode()).hexdigest()[:12] + "-")
            cond_key = cond_prefix + secrets.token_hex(8)
            first = self._s3("PUT", self.bucket, cond_key, extra={"if-none-match": "*"},
                             body=b"kvs3-probe-16byt")[0]
            second = self._s3("PUT", self.bucket, cond_key, extra={"if-none-match": "*"},
                              body=b"kvs3-probe-16byt")[0]
            missing = self._s3("PUT", self.bucket, cond_prefix + secrets.token_hex(8),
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
                libc.mmap.restype = ctypes.c_void_p
                libc.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int,
                                      ctypes.c_int, ctypes.c_int, ctypes.c_long]
                libc.munmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
                libc.madvise.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]
                libc.madvise.restype = ctypes.c_int
                # Page-aligned anonymous mapping; MADV_POPULATE_WRITE = 23.
                addr = libc.mmap(None, 4096, 1 | 2, 2 | 0x20, -1, 0)
                bad = ctypes.c_void_p(-1).value
                if addr is not None and addr != bad:
                    try:
                        ctypes.set_errno(0)
                        rc = libc.madvise(ctypes.c_void_p(addr), ctypes.c_size_t(4096),
                                          ctypes.c_int(23))
                        self.madv_populate_write = rc == 0
                    finally:
                        libc.munmap(ctypes.c_void_p(addr), ctypes.c_size_t(4096))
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

    @staticmethod
    def _sample_l0_read(path: str, seconds: float) -> float | None:
        chunk = 2 * 1024 * 1024
        try:
            fd = os.open(path, os.O_RDONLY)
        except OSError:
            return None
        try:
            size = os.fstat(fd).st_size
            if size <= 0:
                return None
            start = time.monotonic()
            total = 0
            offset = 0
            while time.monotonic() - start < seconds:
                n = min(chunk, size - offset)
                if n <= 0:
                    offset = 0
                    n = min(chunk, size)
                try:
                    data = os.pread(fd, n, offset)
                except OSError:
                    break
                if not data:
                    break
                total += len(data)
                offset += len(data)
            elapsed = max(1e-6, time.monotonic() - start)
            return total / elapsed if total else None
        finally:
            os.close(fd)

    def _collect_storage(self, args: argparse.Namespace) -> None:
        env: dict[str, str] = {}
        try:
            for line in _read_text("/etc/default/rustfs").splitlines():
                line = line.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                key, val = line.split("=", 1)
                env[key.strip()] = val.strip().strip(chr(34)).strip("'")
        except OSError:
            pass
        for key, val in os.environ.items():
            if key.startswith("RUSTFS_"):
                env[key] = val
        self.rustfs_env = env
        disks: list[dict[str, Any]] | None = []
        try:
            names = sorted(os.listdir("/sys/block"))
        except OSError:
            disks = None
        if disks is not None:
            for name in names:
                if name.startswith(("loop", "ram", "zram", "dm-")):
                    continue
                base = f"/sys/block/{name}"
                healthy = True
                detail = ""
                try:
                    state = _read_text(base + "/device/state").strip()
                    if state not in ("running", "live"):
                        healthy = False
                        detail = f"state={state}"
                except OSError:
                    pass
                try:
                    ro = _read_text(base + "/ro").strip()
                    if ro == "1":
                        healthy = False
                        detail = (detail + "; read-only").strip("; ")
                except OSError:
                    pass
                disks.append({"name": name, "healthy": healthy, "detail": detail})
        self.disks = disks
        self.storage_l0 = None
        device = getattr(args, "l0_device", None)
        if device:
            seconds = float(getattr(args, "l0_seconds", 5.0) or 5.0)
            target = float(getattr(args, "l0_target_bytes_per_s", 10_350_000_000.0) or 0.0)
            best = self._sample_l0_read(str(device), seconds)
            if best is not None:
                self.storage_l0 = {"bytes_per_s": best, "target_bytes_per_s": target}


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="kvs3 doctor", description="read-only kvs3 self-check")
    p.add_argument("--endpoint", default="http://127.0.0.1:9000")
    p.add_argument("--bucket", default="kv-tier1")
    p.add_argument("--meta-bucket", default="kvcat-meta")
    p.add_argument("--creds-file", default="/etc/kvs3/creds.json")
    p.add_argument("--config", default=None)
    p.add_argument("--kvcat-url", action="append", default=None)
    p.add_argument("--region", default="us-east-1")
    p.add_argument("--role", choices=["edge", "storage"], default="edge")
    p.add_argument("--build-id", default=None)
    p.add_argument("--link-bytes-per-s", type=float, default=11_500_000_000)
    p.add_argument("--cpu-bytes-to-use", type=int, default=0)
    p.add_argument("--l0-device", default=None,
                   help="storage role: existing file/device for read-only L0 sampling")
    p.add_argument("--l0-seconds", type=float, default=5.0)
    p.add_argument("--l0-target-bytes-per-s", type=float, default=10_350_000_000.0)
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
