from __future__ import annotations

import ctypes
import json
import os
import shutil
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
BIN_DIR = ROOT / "target" / "debug"
MOCKS3 = BIN_DIR / "mocks3"
KVCAT = BIN_DIR / "kvcat"
TEST_AK = "kvs3tier1"
TEST_SK = "kvs3tier1secret"


def free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def http_get_json(url: str, timeout: float = 1.0):
    with urllib.request.urlopen(url, timeout=timeout) as r:
        return json.loads(r.read().decode())


def http_post_json(url: str, body: dict, timeout: float = 2.0):
    data = json.dumps(body).encode()
    req = urllib.request.Request(url, data=data, headers={"Content-Type": "application/json"}, method="POST")
    with urllib.request.urlopen(req, timeout=timeout) as r:
        raw = r.read().decode()
        return r.status, (json.loads(raw) if raw else {})


def wait_http(url: str, timeout: float = 10.0):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            return http_get_json(url, timeout=0.5)
        except Exception as exc:  # noqa: BLE001
            last = exc
            time.sleep(0.05)
    raise RuntimeError(f"service at {url} not ready: {last}")


class MockS3:
    def __init__(self, data_dir: str | None = None, no_sigv4: bool = False,
                 access_key: str = TEST_AK, secret_key: str = TEST_SK):
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.data_dir = data_dir
        cmd = [str(MOCKS3), "--listen", f"127.0.0.1:{self.port}",
               "--access-key", access_key, "--secret-key", secret_key]
        if data_dir:
            cmd += ["--data-dir", data_dir]
        if no_sigv4:
            cmd += ["--no-sigv4"]
        self.proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        wait_http(self.url + "/_mock/healthz")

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
    def __init__(self, mocks3_url: str, bucket: str = "kv-tier1", meta_bucket: str = "kvcat-meta",
                 config_dir: str | None = None, extra_toml: str = ""):
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.dir = config_dir or "/tmp/opencode"
        os.makedirs(self.dir, exist_ok=True)
        self.config_path = os.path.join(self.dir, f"kvcat-{self.port}.toml")
        with open(self.config_path, "w") as fh:
            fh.write(
                f'listen = "127.0.0.1:{self.port}"\n'
                f's3_endpoint = "{mocks3_url}"\n'
                f's3_bucket = "{bucket}"\n'
                f'kvcat_meta_bucket = "{meta_bucket}"\n'
                f'usage_source = "mock"\n'
                f'write_meter_source = "mock"\n'
                f'access_key = "{TEST_AK}"\n'
                f'secret_key = "{TEST_SK}"\n'
                f'total_bytes = 1000000000000\n'
                + ('' if 'insecure' in extra_toml or 'auth_token' in extra_toml else 'insecure = true\n')
                + f'{extra_toml}\n'
            )
        self.proc = subprocess.Popen([str(KVCAT), "--config", self.config_path],
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        wait_http(self.url + "/v1/healthz")

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3)


def write_creds(path: str) -> str:
    with open(path, "w") as fh:
        json.dump({"access_key_id": TEST_AK, "secret_access_key": TEST_SK, "session_token": None}, fh)
    os.chmod(path, 0o600)
    return path


def tier_kwargs(cfg_dict: dict) -> dict:
    return {k: v for k, v in cfg_dict.items()
            if k not in ("type", "module_path", "locality", "access_mode", "enable_kv_events", "backpressure")}


def make_real_tier(creds_path: str, mocks3_url: str, kvcat_url: str, spec,
                   bucket: str = "kv-tier1", view_rows: int = 64, cfg_overrides: dict | None = None,
                   access_mode: str = "readwrite", enable_kv_events: bool = False):
    from conftest import ROW_BYTES, make_spec, tier_cfg_dict
    from kvs3.vllm_tier import RustFSKVTier
    from kvs3.config import TierConfig

    over = {
        "endpoints": [mocks3_url],
        "bucket": bucket,
        "credentials_file": creds_path,
        "catalog_url": kvcat_url,
        "startup_probe": "warn",
        "read_policy": {"min_load_tokens": 4,
                        "prefill_cost": {"a_s_per_tok": 0.02, "b_s_per_tok2": 1e-8}},
        "write_policy": {"min_store_prompt_tokens": 8, "frontier_window_tokens": 64},
    }
    if cfg_overrides:
        for k, v in cfg_overrides.items():
            if isinstance(v, dict) and isinstance(over.get(k), dict):
                over[k] = {**over[k], **v}
            else:
                over[k] = v
    d = tier_cfg_dict(creds_path, **over)
    kw = tier_kwargs(d)
    spec = spec or make_spec(block_size_bytes=ROW_BYTES, tokens_per_chunk=4, instance_id="inst-a")
    view = bytearray(view_rows * spec.block_size_bytes)
    tier = RustFSKVTier(spec, "RustFSKVTier", primary_kv_view=view,
                        backpressure_detector=SimpleNamespace(high_water_s=0.004, low_water_s=0.002, failure_threshold=3),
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

    def new_request(self, req_id: str, keys: list[bytes], kv_transfer_params=None, num_prompt_tokens=None,
                    max_load_tokens=None):
        from vllm.v1.kv_offload.tiering.base import ReqContext
        pos = {k: (i + 1) * 4 for i, k in enumerate(keys)}
        ctx = ReqContext(req_id, positions=pos, kv_transfer_params=kv_transfer_params,
                         num_prompt_tokens=num_prompt_tokens, max_load_tokens=max_load_tokens)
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
