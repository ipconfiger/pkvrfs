from __future__ import annotations

import ctypes
import importlib
import importlib.util
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
import warnings
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
BIN_DIR = Path(os.environ.get("KVS3_BIN_DIR") or (ROOT / "target" / "debug"))
MOCKS3 = Path(os.environ.get("KVS3_MOCKS3") or (BIN_DIR / "mocks3"))
KVCAT = Path(os.environ.get("KVS3_KVCAT") or (BIN_DIR / "kvcat"))
NATIVE_SO = ROOT / "python" / "kvs3" / "_native.abi3.so"
TEST_AK = "kvs3tier1"
TEST_SK = "kvs3tier1secret"


def _newest_rust_source_mtime() -> float:
    newest = 0.0
    for p in (ROOT / "crates").rglob("*.rs"):
        try:
            newest = max(newest, p.stat().st_mtime)
        except OSError:
            pass
    return newest


def native_build_status() -> dict:
    """Check that the native extension actually imported exists and matches.

    In CI the wheel is built in the artifacts job and installed into another
    job, so source mtimes are meaningless.  When KVS3_BUILD_ID is set we only
    compare the read-back build id (strict); when KVS3_BIN_DIR/KVS3_ARTIFACTS_DIR
    marks an artifact install we never compare mtimes; local development still
    warns if Rust sources are newer than the extension.
    """
    status = {
        "exists": False, "path": str(NATIVE_SO), "build_id": None,
        "expected": None, "stale": False, "strict": False, "reason": "",
    }
    try:
        spec = importlib.util.find_spec("kvs3._native")
    except ModuleNotFoundError:
        spec = None
    if spec is None:
        path = str(NATIVE_SO) if NATIVE_SO.exists() else "kvs3._native"
        exists = NATIVE_SO.exists()
    else:
        path = str(spec.origin) if spec.origin else "kvs3._native"
        exists = bool(spec.origin) and Path(spec.origin).is_file()
    status["path"] = path
    status["exists"] = exists
    if not exists:
        status["stale"] = True
        status["reason"] = f"missing {path}"
        return status
    try:
        native_mod = importlib.import_module("kvs3._native")
        bid = getattr(native_mod, "__build_id__", None)
        if callable(bid):
            bid = bid()
        status["build_id"] = str(bid) if bid is not None else None
    except Exception as exc:  # noqa: BLE001
        status["stale"] = True
        status["reason"] = f"cannot import kvs3._native: {exc}"
        return status

    want = (os.environ.get("KVS3_BUILD_ID") or "").strip()
    artifact_install = bool(
        os.environ.get("KVS3_BIN_DIR")
        or os.environ.get("KVS3_ARTIFACTS_DIR")
        or os.environ.get("KVS3_USE_INSTALLED")
    )
    expected = want
    if not expected:
        try:
            out = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"],
                                          stderr=subprocess.DEVNULL)
            expected = out.decode().strip()
        except Exception:  # noqa: BLE001
            expected = None
    status["expected"] = expected or None
    bid = status["build_id"]
    if want:
        status["strict"] = True
        ok = bool(bid) and "-dirty" not in bid and (
            bid == want or (7 <= len(bid) < 40 and want.startswith(bid))
        )
        status["stale"] = not ok
        status["reason"] = f"build id {bid} does not match expected {want}"
        return status
    if artifact_install:
        # CI artifact install: the wheel was built in another job, so source
        # mtimes cannot be compared.  Build-id parity is enforced via
        # KVS3_BUILD_ID above; without it there is nothing reliable to compare.
        return status
    source_newer = _newest_rust_source_mtime() > Path(path).stat().st_mtime
    if source_newer:
        status["stale"] = True
        if bid:
            status["reason"] = (
                "Rust sources are newer than the extension; rebuild with maturin develop/build"
            )
        else:
            status["reason"] = (
                "native extension has no __build_id__ and is older than Rust sources; "
                "rebuild with maturin develop/build"
            )
    return status


def assert_native_build(strict: bool = True) -> dict:
    status = native_build_status()
    if not status["exists"]:
        msg = f"kvs3 native extension missing at {NATIVE_SO}; build it with maturin develop --release"
        if strict:
            raise RuntimeError(msg)
        warnings.warn(msg)
        return status
    if status["stale"]:
        msg = f"kvs3 native extension is stale: {status['reason']} (path={status['path']})"
        if strict:
            raise RuntimeError(msg)
        warnings.warn(msg)
    return status


def free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def http_get_json(url: str, timeout: float = 1.0, headers: dict | None = None):
    req = urllib.request.Request(url, headers=dict(headers or {}))
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode())


def http_post_json(url: str, body: dict, timeout: float = 2.0, headers: dict | None = None):
    data = json.dumps(body).encode()
    h = {"Content-Type": "application/json"}
    if headers:
        h.update(headers)
    req = urllib.request.Request(url, data=data, headers=h, method="POST")
    with urllib.request.urlopen(req, timeout=timeout) as r:
        raw = r.read().decode()
        return r.status, (json.loads(raw) if raw else {})


def wait_http(url: str, timeout: float = 10.0, headers: dict | None = None):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            return http_get_json(url, timeout=0.5, headers=headers)
        except Exception as exc:  # noqa: BLE001
            last = exc
            time.sleep(0.05)
    raise RuntimeError(f"service at {url} not ready: {last}")


class MockS3:
    def __init__(self, data_dir: str | None = None, no_sigv4: bool = False,
                 access_key: str = TEST_AK, secret_key: str = TEST_SK,
                 accounts: str | None = None, strict_buckets: bool = False,
                 read_permits: int = 0, buckets: list[str] | None = None):
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.data_dir = data_dir
        if accounts:
            cmd = [str(MOCKS3), "--listen", f"127.0.0.1:{self.port}",
                   "--accounts", str(accounts)]
        else:
            cmd = [str(MOCKS3), "--listen", f"127.0.0.1:{self.port}",
                   "--access-key", access_key, "--secret-key", secret_key]
        if data_dir:
            cmd += ["--data-dir", data_dir]
        if no_sigv4:
            cmd += ["--no-sigv4"]
        if strict_buckets:
            cmd += ["--strict-buckets"]
        if read_permits:
            cmd += ["--read-permits", str(read_permits)]
        self.cmd = cmd
        self.proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        wait_http(self.url + "/_mock/healthz")
        for b in buckets or []:
            self.create_bucket(b)

    def create_bucket(self, bucket: str):
        return http_post_json(self.url + "/_mock/buckets", {"bucket": bucket})

    def buckets(self):
        return http_get_json(self.url + "/_mock/buckets")["buckets"]

    def reset(self):
        http_post_json(self.url + "/_mock/reset", {})

    def set_faults(self, rules):
        http_post_json(self.url + "/_mock/faults", {"rules": rules})

    def clear_faults(self):
        req = urllib.request.Request(self.url + "/_mock/faults", method="DELETE")
        with urllib.request.urlopen(req, timeout=2) as r:
            r.read()

    def admin_get(self, path):
        return http_get_json(self.url + path)

    def crash(self, lose_last: int):
        return http_post_json(self.url + "/_mock/crash", {"lose_last": lose_last})

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3)


class KVCat:
    """kvcat process fixture.

    Backwards compatible with the original single-credential MockS3 form.
    Pass `s3_url` (or `mocks3_url`) plus per-account `access_key` /
    `secret_key` for the real RustFS least-privilege gate.  `start()`,
    `kill()` and `restart()` support the kill -9 / cold-start cases.
    """

    def __init__(self, mocks3_url: str | None = None, bucket: str = "kv-tier1",
                 meta_bucket: str = "kvcat-meta", config_dir: str | None = None,
                 extra_toml: str = "", *, s3_url: str | None = None,
                 access_key: str | None = None, secret_key: str | None = None,
                 usage_source: str = "mock", write_meter_source: str = "mock",
                 total_bytes: int = 1000000000000, env: dict | None = None,
                 log_path: str | None = None, start: bool = True,
                 ready_timeout: float = 10.0):
        endpoint = s3_url or mocks3_url
        if not endpoint:
            raise ValueError("KVCat requires mocks3_url or s3_url")
        self.endpoint = endpoint
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.dir = config_dir or "/tmp/opencode"
        os.makedirs(self.dir, exist_ok=True)
        self.config_path = os.path.join(self.dir, f"kvcat-{self.port}.toml")
        self.log_path = log_path or os.path.join(self.dir, f"kvcat-{self.port}.log")
        self.token_file = os.path.join(self.dir, f"kvcat-{self.port}.token")
        self.admin_token_file = os.path.join(self.dir, f"kvcat-{self.port}-admin.token")
        self.token = secrets.token_hex(16)
        self.admin_token = secrets.token_hex(16)
        for path, tok in ((self.token_file, self.token), (self.admin_token_file, self.admin_token)):
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(tok + "\n")
            os.chmod(path, 0o600)
        self.data_headers = {"Authorization": f"Bearer {self.token}"}
        self.admin_headers = {"Authorization": f"Bearer {self.admin_token}"}
        self.access_key = access_key or TEST_AK
        self.secret_key = secret_key or TEST_SK
        self.bucket = bucket
        self.meta_bucket = meta_bucket
        self.env = dict(env or {})
        self.ready_timeout = ready_timeout
        # Never leak a parent test's S3 credentials into a deliberately
        # per-account kvcat process.
        for k in ("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN"):
            self.env.pop(k, None)
        config = (
            f'listen = "127.0.0.1:{self.port}"\n'
            f's3_endpoint = "{endpoint}"\n'
            f's3_bucket = "{bucket}"\n'
            f'kvcat_meta_bucket = "{meta_bucket}"\n'
            f'usage_source = "{usage_source}"\n'
            f'write_meter_source = "{write_meter_source}"\n'
            f'auth_token_file = "{self.token_file}"\n'
            f'admin_token_file = "{self.admin_token_file}"\n'
            f'access_key = "{self.access_key}"\n'
            f'secret_key = "{self.secret_key}"\n'
            f'total_bytes = {int(total_bytes)}\n'
            + (extra_toml + "\n" if extra_toml else "")
        )
        with open(self.config_path, "w", encoding="utf-8") as fh:
            fh.write(config)
        os.chmod(self.config_path, 0o600)
        self._log_fh = None
        self.proc = None
        if start:
            self.start()

    def start(self, timeout: float | None = None):
        if self.proc and self.proc.poll() is None:
            return
        os.makedirs(os.path.dirname(self.log_path), exist_ok=True)
        if self._log_fh is not None:
            try:
                self._log_fh.close()
            except Exception:  # noqa: BLE001
                pass
        self._log_fh = open(self.log_path, "ab")
        proc_env = os.environ.copy()
        proc_env.update(self.env)
        self.proc = subprocess.Popen(
            [str(KVCAT), "--config", self.config_path],
            stdout=self._log_fh, stderr=subprocess.STDOUT, env=proc_env)
        try:
            # /v1/healthz is unconditional; /v1/readyz stays 503 while kvcat
            # is loading, so data/admin requests cannot race the boot.
            wait_http(self.url + "/v1/readyz",
                      timeout=self.ready_timeout if timeout is None else timeout)
        except Exception:
            self.stop()
            raise

    def get_json(self, path: str):
        return http_get_json(self.url + path, headers=self.data_headers)

    def get_text(self, path: str, timeout: float = 2.0):
        req = urllib.request.Request(self.url + path)
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, r.read().decode()

    def kill(self):
        """SIGKILL, simulating an ungraceful crash (LP-07)."""
        if self.proc and self.proc.poll() is None:
            self.proc.kill()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass

    def restart(self, timeout: float | None = None):
        self.stop()
        self.start(timeout=timeout)

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3)
        if self._log_fh is not None:
            try:
                self._log_fh.close()
            except Exception:  # noqa: BLE001
                pass
            self._log_fh = None


def write_creds(path: str) -> str:
    with open(path, "w") as fh:
        json.dump({"access_key_id": TEST_AK, "secret_access_key": TEST_SK, "session_token": None}, fh)
    os.chmod(path, 0o600)
    return path


def tier_kwargs(cfg_dict: dict) -> dict:
    return {k: v for k, v in cfg_dict.items()
            if k not in ("type", "module_path", "locality", "access_mode", "enable_kv_events", "backpressure")}


def make_view(rows: int, row_bytes: int):
    return memoryview(bytearray(rows * row_bytes)).cast("B", shape=(rows, row_bytes))


def make_real_tier(creds_path: str, mocks3_url: str, kvcat_url: str, spec,
                   bucket: str = "kv-tier1", view_rows: int = 64, cfg_overrides: dict | None = None,
                   access_mode: str = "readwrite", enable_kv_events: bool = False,
                   catalog_token_file: str | None = None):
    from conftest import ROW_BYTES, make_spec, tier_cfg_dict
    from kvs3.vllm_tier import RustFSKVTier

    over = {
        "endpoints": [mocks3_url],
        "bucket": bucket,
        "credentials_file": creds_path,
        "catalog_url": kvcat_url,
        "startup_probe": "warn",
        "instance_id": getattr(getattr(spec, "config", None), "engine_id", "") or "",
        "read_policy": {"min_load_tokens": 4,
                        "prefill_cost": {"a_s_per_tok": 0.02, "b_s_per_tok2": 1e-8}},
        "write_policy": {"min_store_prompt_tokens": 8, "frontier_window_tokens": 64},
        "trust_client_hints": "all",
    }
    if catalog_token_file is not None:
        over["catalog_token_file"] = catalog_token_file
    if cfg_overrides:
        for k, v in cfg_overrides.items():
            if isinstance(v, dict) and isinstance(over.get(k), dict):
                over[k] = {**over[k], **v}
            else:
                over[k] = v
    d = tier_cfg_dict(creds_path, **over)
    kw = tier_kwargs(d)
    spec = spec or make_spec(block_size_bytes=ROW_BYTES, tokens_per_chunk=4, instance_id="inst-a")
    row_bytes = spec.config.worker_kv_bytes_per_block
    view = make_view(view_rows, row_bytes)
    bp = SimpleNamespace(high_water_s=0.05, low_water_s=0.025, failure_threshold=3)
    tier = RustFSKVTier(spec, "RustFSKVTier", primary_kv_view=view,
                        backpressure_detector=bp,
                        access_mode=access_mode, locality="REMOTE", enable_kv_events=enable_kv_events, **kw)
    return tier, view, spec


def wait_ready(tier, timeout: float = 10.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if tier.is_ready():
            return True
        time.sleep(0.05)
    return False


class MockManager:
    """Small mock of the vLLM TieringOffloadingManager flow used by e2e tests."""

    def __init__(self, tier):
        self.tier = tier
        self.results = []
        self._next_job = 1
        self.failed_requests = 0

    def new_request(self, req_id: str, keys: list[bytes], kv_transfer_params=None, num_prompt_tokens=None):
        from vllm.v1.kv_offload.tiering.base import ReqContext
        pos = {k: (i + 1) * 4 for i, k in enumerate(keys)}
        ctx = ReqContext(req_id, positions=pos, kv_transfer_params=kv_transfer_params,
                         num_prompt_tokens=num_prompt_tokens)
        rc = self.tier.on_new_request(ctx)
        return SimpleNamespace(ctx=ctx, rc=rc)

    def lookup_prefix(self, ctx, keys):
        out = []
        for k in keys:
            r = self.tier.lookup(k, ctx)
            out.append(str(r).endswith("HIT"))
            if not out[-1]:
                break
        return out

    def _next_id(self):
        j = self._next_job
        self._next_job += 1
        return j

    def _wait_job(self, job_id, timeout=10.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            got = self.tier.get_finished_jobs()
            if got:
                self.results.extend(got)
                for r in got:
                    if r.job_id == job_id:
                        return r
            time.sleep(0.02)
        raise TimeoutError(f"job {job_id} did not finish; results={self.results}")

    def store(self, ctx, keys, slots, chunk_ids=None, timeout=10.0):
        from vllm.v1.kv_offload.tiering.base import TransferJob
        jid = self._next_id()
        job = TransferJob(jid, list(keys), list(chunk_ids if chunk_ids is not None else slots), ctx)
        self.tier.submit_store(job)
        return self._wait_job(jid, timeout)

    def load(self, ctx, keys, slots, chunk_ids=None, timeout=10.0):
        from vllm.v1.kv_offload.tiering.base import TransferJob
        jid = self._next_id()
        job = TransferJob(jid, list(keys), list(chunk_ids if chunk_ids is not None else slots), ctx)
        self.tier.submit_load(job)
        return self._wait_job(jid, timeout)
