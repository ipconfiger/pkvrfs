"""Minimal vLLM HTTP client for EN-11 real TTFT/consistency gates.

Uses the OpenAI-compatible endpoints plus the dev-mode reset endpoint.  No
vLLM import is required; intended to run from the GPU host or a jump host.
"""
from __future__ import annotations

import json
import time
import urllib.error
import urllib.request


class VllmClient:
    def __init__(self, base_url: str, timeout: float = 300.0, api_key: str = ""):
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self.headers = {"Content-Type": "application/json"}
        if api_key:
            self.headers["Authorization"] = f"Bearer {api_key}"

    def _request(self, method: str, path: str, body: dict | None = None,
                 timeout: float | None = None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(
            self.base_url + path, data=data, headers=self.headers, method=method)
        with urllib.request.urlopen(req, timeout=timeout or self.timeout) as resp:
            raw = resp.read()
            return resp.status, raw

    def reset_prefix_cache(self, external: bool = True, retries: int = 30) -> dict:
        q = "?reset_external=true" if external else ""
        last = None
        for _ in range(retries):
            try:
                status, raw = self._request("POST", f"/reset_prefix_cache{q}", {}, timeout=30)
                doc = json.loads(raw or b"{}")
                if doc.get("success", True):
                    return doc
                last = doc
            except Exception as exc:  # noqa: BLE001
                last = {"error": str(exc)}
            time.sleep(0.5)
        raise RuntimeError(f"reset_prefix_cache failed repeatedly: {last}")

    def completions(self, prompt_tokens: list[int], *, max_tokens: int = 1,
                    temperature: float = 0.0, stream: bool = False,
                    kv_transfer_params: dict | None = None,
                    logprobs: int | None = None,
                    ignore_eos: bool = True, model: str = "kvs3") -> tuple[float, dict]:
        body: dict = {
            "model": model,
            "prompt": prompt_tokens,
            "max_tokens": max_tokens,
            "temperature": temperature,
            "stream": stream,
            "ignore_eos": ignore_eos,
        }
        if kv_transfer_params is not None:
            body["kv_transfer_params"] = kv_transfer_params
        if logprobs is not None:
            body["logprobs"] = logprobs
        t0 = time.monotonic()
        if not stream:
            _, raw = self._request("POST", "/v1/completions", body)
            return time.monotonic() - t0, json.loads(raw)
        req = urllib.request.Request(
            self.base_url + "/v1/completions",
            data=json.dumps(body).encode(),
            headers=self.headers,
            method="POST",
        )
        ttft = None
        chunks: list[dict] = []
        with urllib.request.urlopen(req, timeout=self.timeout) as resp:
            for raw_line in resp:
                line = raw_line.decode("utf-8", errors="replace").strip()
                if not line.startswith("data:"):
                    continue
                payload = line[5:].strip()
                if payload == "[DONE]":
                    break
                if ttft is None:
                    ttft = time.monotonic() - t0
                try:
                    chunks.append(json.loads(payload))
                except json.JSONDecodeError:
                    continue
        if ttft is None:
            ttft = time.monotonic() - t0
        return ttft, {"chunks": chunks}

    def probe(self, timeout: float = 30.0) -> None:
        """Tiny unrelated request used to leave the post-reset pause window."""
        body = {
            "model": "kvs3",
            "prompt": [1, 2, 3],
            "max_tokens": 1,
            "temperature": 0.0,
        }
        try:
            self._request("POST", "/v1/completions", body, timeout=timeout)
        except Exception:  # noqa: BLE001
            pass

    def metrics_text(self, timeout: float = 10.0) -> str:
        try:
            _, raw = self._request("GET", "/metrics", timeout=timeout)
            return raw.decode("utf-8", errors="ignore")
        except Exception:  # noqa: BLE001
            return ""


def reset_and_probe(client: VllmClient, external: bool = True,
                    unrelated: list[int] | None = None) -> None:
    client.reset_prefix_cache(external=external)
    body = {
        "model": "kvs3",
        "prompt": unrelated or [1, 2, 3],
        "max_tokens": 1,
        "temperature": 0.0,
    }
    try:
        client._request("POST", "/v1/completions", body, timeout=60)
    except Exception:  # noqa: BLE001
        pass
