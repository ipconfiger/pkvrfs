"""Example kvs3 gateway (SE-05).

NOT production ready: no rate limiting, billing, high availability or secret
management.  It authenticates clients, sanitizes dangerous fields, injects a
tenant cache_salt and rid-bound signed kvs3 hint, picks an upstream with
highest-random-weight hashing and streams responses.
"""
from __future__ import annotations

import argparse
import hashlib
import hmac
import secrets
import tomllib
from typing import Any, Optional

from kvs3.gateway import plugin
from kvs3.gateway.classify import _session_header

WHITELIST = {
    ("POST", "/v1/chat/completions"),
    ("POST", "/v1/completions"),
    ("POST", "/v1/responses"),
    ("GET", "/v1/models"),
    ("GET", "/health"),
}
DENY_HEADERS = {"x-request-id", "x-data-parallel-rank"}
SKIP_HEADERS = DENY_HEADERS | {
    "host", "content-length", "transfer-encoding", "connection",
    "accept-encoding", "authorization",
}


def _required_secret(item: dict[str, Any], field: str, idx: int) -> str:
    value = item.get(field)
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"tenants[{idx}].{field}: non-empty string required")
    return value


def load_tenants(path: str) -> dict[str, dict[str, Any]]:
    with open(path, "rb") as fh:
        data = tomllib.load(fh)
    items = data.get("tenants")
    if not isinstance(items, list) or not items:
        raise ValueError("tenants: expected a non-empty list")
    out: dict[str, dict[str, Any]] = {}
    names: set[str] = set()
    for idx, item in enumerate(items):
        if not isinstance(item, dict):
            raise ValueError(f"tenants[{idx}]: expected table")
        name = _required_secret(item, "name", idx)
        if name in names:
            raise ValueError(f"tenants[{idx}].name: duplicate tenant name {name!r}")
        names.add(name)
        key = _required_secret(item, "api_key", idx)
        salt = _required_secret(item, "salt_key", idx)
        hmac_key = _required_secret(item, "hmac_key", idx)
        digest = hashlib.sha256(key.encode("utf-8")).hexdigest()
        if digest in out:
            raise ValueError(f"tenants[{idx}].api_key: duplicate API key")
        out[digest] = {
            "name": name,
            "salt_key": salt.encode("utf-8"),
            "hmac_key": hmac_key.encode("utf-8"),
        }
    return out


def authenticate(auth_header: str, tenants: dict[str, dict[str, Any]]) -> Optional[dict[str, Any]]:
    if not isinstance(auth_header, str) or not auth_header.startswith("Bearer "):
        return None
    token = auth_header[7:].strip()
    if not token:
        return None
    digest = hashlib.sha256(token.encode("utf-8")).hexdigest().encode("ascii")
    found: Optional[dict[str, Any]] = None
    for stored, tenant in tenants.items():
        if hmac.compare_digest(stored.encode("ascii"), digest):
            found = tenant
    return found


def sanitize_body(body: dict[str, Any]) -> dict[str, Any]:
    out = dict(body)
    out.pop("cache_salt", None)
    out.pop("kv_transfer_params", None)
    out.pop("request_id", None)
    return out


def sanitize_headers(headers: dict[str, str], upstream_key: str = "") -> dict[str, str]:
    out = {k: v for k, v in headers.items() if k.lower() not in SKIP_HEADERS}
    if upstream_key:
        out["Authorization"] = f"Bearer {upstream_key}"
    return out


def rewrite_request(body: dict[str, Any], tenant: dict[str, Any], path: str,
                    headers: dict[str, str]) -> tuple[dict[str, Any], str]:
    rid = secrets.token_hex(16)
    clean = sanitize_body(body)
    out = plugin.rewrite(
        clean, tenant["name"],
        headers=headers,
        tenant_keys={tenant["name"]: tenant["salt_key"]},
        hmac_key=tenant.get("hmac_key") or None,
        rid=rid,
        trusted_source=False,
    )
    if path == "/v1/responses":
        out["request_id"] = "resp_" + rid
    return out, rid


def pick_upstream(instances: list[str], body: dict[str, Any], headers: dict[str, str],
                  loads: Optional[dict[str, int]] = None) -> str:
    session_id = _session_header(headers)
    text = str(body.get("prompt") or "")
    if not text and isinstance(body.get("messages"), list):
        text = "".join(str(m.get("content", "")) for m in body["messages"]
                       if isinstance(m, dict))
    key = session_id if session_id else hashlib.sha256(text[:1024].encode("utf-8")).hexdigest()
    return plugin.choose_instance(key, instances, loads)


def create_app(tenants_path: str, upstreams: list[str], upstream_key: str = ""):
    """Build the aiohttp application (synchronous constructor)."""
    try:
        from aiohttp import ClientSession, web
    except ImportError as exc:  # pragma: no cover
        raise RuntimeError("aiohttp is required to run the example gateway") from exc
    if not upstreams:
        raise ValueError("at least one upstream is required")
    tenants = load_tenants(tenants_path)
    loads: dict[str, int] = {u: 0 for u in upstreams}
    state: dict[str, Any] = {"session": None}

    async def handle(request):
        if (request.method, request.path) not in WHITELIST:
            return web.json_response({"error": "not found"}, status=404)
        if request.method == "GET" and request.path == "/health":
            return web.json_response({"ok": True})
        tenant = authenticate(request.headers.get("Authorization", ""), tenants)
        if tenant is None:
            return web.json_response({"error": "unauthorized"}, status=401)
        if request.method == "GET":
            target = upstreams[0].rstrip("/") + request.path
            headers = {str(k): str(v) for k, v in request.headers.items()}
            out_headers = sanitize_headers(headers, upstream_key)
            if state["session"] is None:
                state["session"] = ClientSession()
            async with state["session"].get(target, headers=out_headers) as resp:
                return web.Response(body=await resp.read(), status=resp.status,
                                    content_type=resp.headers.get("Content-Type",
                                                                  "application/json"))
        try:
            body = await request.json()
        except Exception:  # noqa: BLE001
            return web.json_response({"error": "bad json"}, status=400)
        headers = {str(k): str(v) for k, v in request.headers.items()}
        new_body, rid = rewrite_request(body, tenant, request.path, headers)
        out_headers = sanitize_headers(headers, upstream_key)
        out_headers["X-Request-Id"] = rid
        target = pick_upstream(upstreams, new_body, headers, loads)
        if state["session"] is None:
            state["session"] = ClientSession()
        loads[target] = loads.get(target, 0) + 1
        url = target.rstrip("/") + request.path
        try:
            async with state["session"].post(url, json=new_body, headers=out_headers) as resp:
                out = web.StreamResponse(
                    status=resp.status,
                    headers={"Content-Type": resp.headers.get(
                        "Content-Type", "application/json")},
                )
                await out.prepare(request)
                async for chunk in resp.content.iter_chunked(65536):
                    await out.write(chunk)
                await out.write_eof()
                return out
        except Exception as exc:  # noqa: BLE001
            return web.json_response({"error": str(exc)}, status=502)
        finally:
            loads[target] = max(0, loads.get(target, 0) - 1)

    async def close_session(_app):
        session = state.get("session")
        if session is not None:
            await session.close()

    app = web.Application()
    app.on_cleanup.append(close_session)
    app.router.add_route("*", "/{tail:.*}", handle)
    return app


def main(argv: Optional[list[str]] = None) -> int:
    from aiohttp import web
    parser = argparse.ArgumentParser(prog="examples.gateway.server")
    parser.add_argument("--tenants", required=True)
    parser.add_argument("--upstream", action="append", required=True)
    parser.add_argument("--upstream-key", default="")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8000)
    args = parser.parse_args(argv)
    app = create_app(args.tenants, args.upstream, args.upstream_key)
    web.run_app(app, host=args.host, port=args.port)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
