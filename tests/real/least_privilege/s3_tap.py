"""Recording HTTP/1.1 reverse proxy for the EN-09 least-privilege gate.

The proxy sits between kvs3 (kvcat + engine processes) and RustFS.  It is
byte-transparent on the wire (including the client-visible Host header, which
keeps SigV4 valid), records every S3 call with its §3.1 key family, and can
inject deterministic 503 responses to force breaker state changes.

Only test code lives here; no product binary imports this module.
"""
from __future__ import annotations

import asyncio
import dataclasses
import json
import re
import threading
import time
import urllib.parse
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field
from pathlib import Path

from support import keyspace

DENY = {"AccessDenied", "InvalidAccessKeyId", "SignatureDoesNotMatch"}

_MULTIPART_ACTIONS = {"uploads", "uploadId", "partNumber"}


class TapError(RuntimeError):
    pass


@dataclass(slots=True)
class Call:
    t: float
    account: str
    action: str
    bucket: str
    key: str
    family: str
    status: int
    code: str
    request_id: str


@dataclass
class Rule:
    method: str | None = None
    path_prefix: str | None = None
    path_re: str | None = None
    query_has: str | None = None
    status: int = 503
    body: bytes = b"injected 503\n"
    content_type: str = "text/plain"
    hits: int = 0

    def matches(self, head: "RequestHead") -> bool:
        if self.method and head.method != self.method.upper():
            return False
        if self.path_prefix and not head.path.startswith(self.path_prefix):
            return False
        if self.path_re and not re.search(self.path_re, head.path):
            return False
        if self.query_has and self.query_has not in head.query:
            return False
        return True

    def response_bytes(self) -> bytes:
        reason = {503: "Service Unavailable", 500: "Internal Server Error",
                  403: "Forbidden", 400: "Bad Request"}.get(self.status, "Error")
        body = self.body if self.status not in (204, 304) else b""
        hdrs = (
            f"HTTP/1.1 {self.status} {reason}\r\n"
            f"Content-Type: {self.content_type}\r\n"
            f"Content-Length: {len(body)}\r\n"
            "Connection: keep-alive\r\n\r\n"
        ).encode("ascii")
        return hdrs + body


@dataclass
class RequestHead:
    raw: bytes
    method: str
    target: str
    version: str
    headers: dict[str, str]
    path: str
    query: dict[str, list[str]]
    content_length: int
    chunked: bool
    is_multi_delete: bool

    @property
    def bucket(self) -> str:
        p = self.path.lstrip("/")
        if not p:
            return ""
        return urllib.parse.unquote(p.split("/", 1)[0])

    @property
    def key(self) -> str:
        p = self.path.lstrip("/")
        if "/" not in p:
            return ""
        return urllib.parse.unquote(p.split("/", 1)[1])


@dataclass
class ResponseHead:
    raw: bytes
    status: int
    reason: str
    headers: dict[str, str]
    content_length: int
    chunked: bool


async def read_head(reader: asyncio.StreamReader, limit: int = 128 * 1024):
    """Read an HTTP head up to the blank line.  Returns None on clean EOF."""
    buf = bytearray()
    while True:
        line = await reader.readline()
        if line == b"":
            if not buf:
                return None
            raise TapError("connection closed inside HTTP head")
        buf += line
        if len(buf) > limit:
            raise TapError("HTTP head too large")
        if line in (b"\r\n", b"\n"):
            break
    raw = bytes(buf)
    text = raw.decode("latin1")
    lines = text.split("\r\n")
    if len(lines) == 1:
        lines = text.split("\n")
    start = lines[0].strip()
    parts = start.split(" ", 2)
    if len(parts) != 3:
        raise TapError(f"bad request/status line: {start!r}")
    headers: dict[str, str] = {}
    for line in lines[1:]:
        if not line:
            continue
        if ":" not in line:
            continue
        k, v = line.split(":", 1)
        headers[k.strip().lower()] = v.strip()
    return raw, parts[0], parts[1], parts[2], headers


async def parse_request_head(reader: asyncio.StreamReader) -> RequestHead | None:
    got = await read_head(reader)
    if got is None:
        return None
    raw, method, target, version, headers = got
    split = urllib.parse.urlsplit(target)
    path = split.path
    query = urllib.parse.parse_qs(split.query, keep_blank_values=True)
    cl = headers.get("content-length", "")
    content_length = int(cl) if cl.strip().isdigit() else 0
    chunked = "chunked" in headers.get("transfer-encoding", "").lower()
    is_multi_delete = (
        method.upper() == "POST"
        and "delete" in query
        and path.lstrip("/").count("/") == 0
        and bool(path.lstrip("/"))
    )
    return RequestHead(
        raw=raw, method=method.upper(), target=target, version=version,
        headers=headers, path=path, query=query,
        content_length=content_length, chunked=chunked,
        is_multi_delete=is_multi_delete,
    )


async def parse_response_head(reader: asyncio.StreamReader) -> ResponseHead:
    got = await read_head(reader)
    if got is None:
        raise TapError("upstream closed before response head")
    raw, version, status_s, reason, headers = got
    try:
        status = int(status_s)
    except ValueError as exc:
        raise TapError(f"bad response status: {status_s!r}") from exc
    cl = headers.get("content-length", "")
    content_length = int(cl) if cl.strip().isdigit() else 0
    chunked = "chunked" in headers.get("transfer-encoding", "").lower()
    return ResponseHead(
        raw=raw, status=status, reason=reason, headers=headers,
        content_length=content_length, chunked=chunked,
    )


async def _discard(reader: asyncio.StreamReader, n: int) -> None:
    remaining = n
    while remaining > 0:
        chunk = await reader.read(min(65536, remaining))
        if not chunk:
            raise TapError("client closed while discarding body")
        remaining -= len(chunk)


async def _read_chunked_raw(reader: asyncio.StreamReader,
                            capture: bool = False) -> bytes:
    """Read a chunked request body and return its raw wire bytes."""
    raw = bytearray()
    while True:
        line = await reader.readline()
        if not line:
            raise TapError("client closed inside chunked body")
        raw += line
        size_text = line.strip().split(b";", 1)[0]
        try:
            size = int(size_text, 16)
        except ValueError as exc:
            raise TapError(f"bad chunk size {size_text!r}") from exc
        if size == 0:
            while True:
                trailer = await reader.readline()
                if not trailer:
                    raise TapError("client closed inside chunked trailers")
                raw += trailer
                if trailer in (b"\r\n", b"\n"):
                    break
            break
        data = await reader.readexactly(size)
        crlf = await reader.readexactly(2)
        raw += data + crlf
    if not capture:
        return bytes(raw)
    return bytes(raw)


async def _pipe(reader: asyncio.StreamReader, writer: asyncio.StreamWriter,
                n: int, keep: bool = False) -> bytes:
    captured = bytearray()
    remaining = n
    while remaining > 0:
        chunk = await reader.read(min(262144, remaining))
        if not chunk:
            raise TapError("connection closed during body")
        remaining -= len(chunk)
        if keep:
            captured += chunk
        writer.write(chunk)
        await writer.drain()
    return bytes(captured)


def parse_auth_account(headers: dict[str, str],
                       account_by_ak: dict[str, str]) -> str:
    auth = headers.get("authorization", "")
    m = re.search(r"Credential=([^/,\s]+)/", auth)
    if not m:
        m = re.search(r"AWS4-HMAC-SHA256\s+Credential=([^/,\s]+)/", auth)
    if m:
        return account_by_ak.get(m.group(1), "unknown")
    return "anonymous"


def infer_action(method: str, bucket: str, key: str,
                 query: dict[str, list[str]]) -> str:
    m = method.upper()
    qkeys = set(query)
    if not bucket:
        return "UNKNOWN"
    if m == "POST" and "delete" in qkeys and not key:
        return "DeleteObjects"
    if m in ("GET", "HEAD"):
        if not key:
            if m == "GET" and query.get("list-type") == ["2"]:
                return "ListBucket"
            return "UNKNOWN"
        return "GetObject"
    if m == "PUT":
        if not key:
            return "UNKNOWN"
        return "PutObject"
    if m == "POST":
        if key and (qkeys & _MULTIPART_ACTIONS):
            return "PutObject"
        return "UNKNOWN"
    if m == "DELETE":
        if key and "uploadId" in qkeys:
            return "AbortMultipartUpload"
        if key:
            return "DeleteObject"
        return "UNKNOWN"
    return "UNKNOWN"


def parse_code(body: bytes) -> str:
    if not body:
        return ""
    try:
        root = ET.fromstring(body)
    except Exception:  # noqa: BLE001
        return ""
    for elem in root.iter():
        if elem.tag.split("}")[-1] == "Code" and elem.text:
            return elem.text.strip()
    return ""


def parse_delete_objects(body: bytes) -> list[tuple[str, str]]:
    """Return [(key, code)] for a DeleteObjects request body."""
    if not body:
        return []
    try:
        root = ET.fromstring(body)
    except Exception:  # noqa: BLE001
        return []
    out = []
    for elem in root.iter():
        if elem.tag.split("}")[-1] == "Key" and elem.text:
            out.append((elem.text, ""))
    return out


def parse_delete_objects_response(body: bytes) -> dict[str, tuple[str, str]]:
    """Return {key: (code, deleted_flag)} from a DeleteObjects response."""
    if not body:
        return {}
    try:
        root = ET.fromstring(body)
    except Exception:  # noqa: BLE001
        return {}
    out: dict[str, tuple[str, str]] = {}
    for child in root:
        tag = child.tag.split("}")[-1]
        key = None
        code = ""
        for e in child.iter():
            et = e.tag.split("}")[-1]
            if et == "Key" and e.text:
                key = e.text
            elif et == "Code" and e.text:
                code = e.text.strip()
        if key is not None:
            if tag == "Error":
                out[key] = (code or "Error", "error")
            elif tag == "Deleted":
                out[key] = (code, "deleted")
    return out


def request_id_from(headers: dict[str, str]) -> str:
    return (headers.get("x-amz-request-id")
            or headers.get("x-amz-id-2")
            or headers.get("x-rustfs-request-id")
            or "")


class S3Tap:
    """HTTP/1.1 pass-through recording proxy."""

    def __init__(self, upstream_host: str, upstream_port: int,
                 account_by_ak: dict[str, str] | None = None,
                 listen_host: str = "127.0.0.1", listen_port: int = 0,
                 meta_bucket: str = keyspace.META_BUCKET_DEFAULT,
                 exists_probe=None):
        self.upstream = (upstream_host, int(upstream_port))
        self.account_by_ak = dict(account_by_ak or {})
        self.listen_host = listen_host
        self.listen_port = int(listen_port)
        self.meta_bucket = meta_bucket
        self.exists_probe = exists_probe
        self.port: int | None = None
        self.url: str | None = None
        self.calls: list[Call] = []
        self.allowed_403: list[Call] = []
        self.errors: list[str] = []
        self._allowed_ids: set[int] = set()
        self._call_phases: list[str] = []
        self._phase = "default"
        self._rules: list[Rule] = []
        self._lock = threading.RLock()
        self._exists: dict[tuple[str, str], bool] = {}
        self._loop: asyncio.AbstractEventLoop | None = None
        self._thread: threading.Thread | None = None
        self._server: asyncio.AbstractServer | None = None
        self._started = threading.Event()

    # -- lifecycle ---------------------------------------------------------
    def start(self) -> "S3Tap":
        if self._thread is not None:
            return self
        def runner():
            loop = asyncio.new_event_loop()
            self._loop = loop
            asyncio.set_event_loop(loop)
            try:
                loop.run_until_complete(self._main())
            except (asyncio.CancelledError, RuntimeError):
                pass
            finally:
                pending = [t for t in asyncio.all_tasks(loop) if not t.done()]
                for t in pending:
                    t.cancel()
                if pending:
                    try:
                        loop.run_until_complete(
                            asyncio.gather(*pending, return_exceptions=True))
                    except Exception:  # noqa: BLE001
                        pass
                loop.close()
        self._thread = threading.Thread(target=runner, name="s3-tap", daemon=True)
        self._thread.start()
        if not self._started.wait(10):
            raise TapError("s3_tap failed to start")
        return self

    async def _main(self):
        self._server = await asyncio.start_server(
            self._serve, self.listen_host, self.listen_port, limit=1024 * 1024)
        sock = self._server.sockets[0]
        self.port = sock.getsockname()[1]
        self.url = f"http://{self.listen_host}:{self.port}"
        self._started.set()
        async with self._server:
            await self._server.serve_forever()

    def stop(self):
        loop = self._loop
        if loop is None:
            return
        def close():
            if self._server is not None:
                self._server.close()
            loop.stop()
        try:
            if not loop.is_closed():
                loop.call_soon_threadsafe(close)
        except RuntimeError:
            pass
        if self._thread is not None:
            self._thread.join(timeout=5)
        self._thread = None
        self._loop = None
        self._server = None

    # -- control API -------------------------------------------------------
    def set_phase(self, name: str):
        with self._lock:
            self._phase = str(name)

    def reset(self, clear_rules: bool = True, clear_exists: bool = False):
        with self._lock:
            self.calls.clear()
            self.allowed_403.clear()
            self._allowed_ids.clear()
            self._call_phases.clear()
            self.errors.clear()
            if clear_rules:
                self._rules.clear()
            if clear_exists:
                self._exists.clear()

    def add_rule(self, rule: Rule) -> Rule:
        with self._lock:
            self._rules.append(rule)
            return rule

    def remove_rule(self, rule: Rule):
        with self._lock:
            if rule in self._rules:
                self._rules.remove(rule)

    def clear_rules(self):
        with self._lock:
            self._rules.clear()

    def _match_rule(self, head: RequestHead) -> Rule | None:
        with self._lock:
            for rule in list(self._rules):
                if rule.matches(head):
                    rule.hits += 1
                    return rule
        return None

    def mark_exists(self, bucket: str, key: str, exists: bool):
        with self._lock:
            self._exists[(bucket, key)] = bool(exists)

    def _known_exists(self, bucket: str, key: str) -> bool:
        with self._lock:
            return self._exists.get((bucket, key), False)

    def _append_call(self, call: Call):
        with self._lock:
            self.calls.append(call)
            self._call_phases.append(self._phase)

    def _mark_allowed(self, call: Call):
        with self._lock:
            self._allowed_ids.add(id(call))
            self.allowed_403.append(call)

    def snapshot_calls(self) -> list[Call]:
        with self._lock:
            return list(self.calls)

    def calls_for_phases(self, phases: set[str] | list[str]) -> list[Call]:
        wanted = set(phases)
        with self._lock:
            return [c for c, p in zip(self.calls, self._call_phases) if p in wanted]

    def phase_of(self, call: Call) -> str:
        with self._lock:
            for c, p in zip(self.calls, self._call_phases):
                if c is call:
                    return p
        return ""

    def denied(self, calls: list[Call] | None = None) -> list[Call]:
        with self._lock:
            src = list(self.calls if calls is None else calls)
            return [
                c for c in src
                if (c.status == 403 or c.code in DENY)
                and id(c) not in self._allowed_ids
            ]

    def unknown(self, calls: list[Call] | None = None) -> list[Call]:
        src = self.calls if calls is None else calls
        return [c for c in src if c.family == "UNKNOWN"]

    def write_calls_jsonl(self, path: str | Path,
                          calls: list[Call] | None = None) -> int:
        path = Path(path)
        path.parent.mkdir(parents=True, exist_ok=True)
        with self._lock:
            src = list(self.calls if calls is None else calls)
            phases = list(self._call_phases) if calls is None else None
        rows = []
        for i, c in enumerate(src):
            d = dataclasses.asdict(c)
            if phases is not None and i < len(phases):
                d["phase"] = phases[i]
            rows.append(json.dumps(d, sort_keys=True))
        path.write_text("\n".join(rows) + ("\n" if rows else ""), encoding="utf-8")
        return len(rows)

    # -- forwarding --------------------------------------------------------
    async def _object_missing(self, bucket: str, key: str) -> bool:
        """True when the key is absent; exists_probe(bucket, key) returns missing."""
        known = self._known_exists(bucket, key)
        if known:
            return False
        probe = self.exists_probe
        if probe is not None:
            try:
                res = await asyncio.to_thread(probe, bucket, key)
                if res is not None:
                    self.mark_exists(bucket, key, not res)
                    return bool(res)
            except Exception:  # noqa: BLE001
                pass
        return True

    async def _serve(self, cr: asyncio.StreamReader,
                     cw: asyncio.StreamWriter):
        try:
            ur, uw = await asyncio.open_connection(*self.upstream)
        except Exception as exc:  # noqa: BLE001
            with self._lock:
                self.errors.append(f"upstream connect: {exc}")
            cw.close()
            return
        try:
            while True:
                try:
                    head = await parse_request_head(cr)
                except Exception as exc:  # noqa: BLE001
                    with self._lock:
                        self.errors.append(f"request head: {exc}")
                    break
                if head is None:
                    break
                rule = self._match_rule(head)
                if rule is not None:
                    try:
                        if head.chunked:
                            await _read_chunked_raw(cr)
                        elif head.content_length:
                            await _discard(cr, head.content_length)
                    except Exception:  # noqa: BLE001
                        break
                    cw.write(rule.response_bytes())
                    await cw.drain()
                    continue

                body_capture = b""
                upload_id = None
                try:
                    uw.write(head.raw)
                    await uw.drain()
                    if head.chunked:
                        raw_body = await _read_chunked_raw(
                            cr, capture=head.is_multi_delete)
                        uw.write(raw_body)
                        await uw.drain()
                        if head.is_multi_delete:
                            body_capture = raw_body
                    elif head.content_length:
                        keep_body = head.is_multi_delete
                        body_capture = await _pipe(
                            cr, uw, head.content_length, keep=keep_body)
                    resp = await parse_response_head(ur)
                    if resp.chunked:
                        raise TapError("引擎客户端不接受分块响应")
                    if head.method == "HEAD" or resp.status in (204, 304):
                        n = 0
                    else:
                        n = resp.content_length
                    keep_resp = (resp.status != 200 or head.is_multi_delete)
                    cw.write(resp.raw)
                    await cw.drain()
                    resp_body = await _pipe(ur, cw, n, keep=keep_resp) if n else b""
                except Exception as exc:  # noqa: BLE001
                    with self._lock:
                        self.errors.append(f"forward: {exc}")
                    break

                await self._record(head, resp, body_capture, resp_body)
                if resp.headers.get("connection", "").lower() == "close":
                    break
        finally:
            try:
                uw.close()
            except Exception:  # noqa: BLE001
                pass
            try:
                cw.close()
            except Exception:  # noqa: BLE001
                pass

    async def _record(self, head: RequestHead, resp: ResponseHead,
                      req_body: bytes, resp_body: bytes):
        account = parse_auth_account(head.headers, self.account_by_ak)
        bucket, key = head.bucket, head.key
        rid = request_id_from(resp.headers)
        now = time.time()

        if head.is_multi_delete:
            req_keys = parse_delete_objects(req_body)
            per_key = parse_delete_objects_response(resp_body)
            if not req_keys:
                return
            for dkey, _ in req_keys:
                code, state = per_key.get(dkey, ("", "deleted"))
                call = Call(
                    t=now, account=account, action="DeleteObject",
                    bucket=bucket, key=dkey,
                    family=keyspace.classify_key(
                        dkey, bucket, "DeleteObject",
                        meta_bucket=self.meta_bucket),
                    status=resp.status, code=code, request_id=rid,
                )
                if state == "deleted":
                    self.mark_exists(bucket, dkey, False)
                if call.status == 403 or call.code in DENY:
                    await self._check_allowed_403(call)
                self._append_call(call)
            return

        action = infer_action(head.method, bucket, key, head.query)
        if action == "DeleteObjects":
            return
        family = keyspace.classify_key(
            key, bucket, action, meta_bucket=self.meta_bucket)
        code = parse_code(resp_body) if resp.status >= 400 else ""
        if action == "ListBucket":
            bucket_kind = "meta" if bucket == self.meta_bucket else "data"
            family = (keyspace.BUCKET_LIST_META if bucket_kind == "meta"
                      else keyspace.BUCKET_LIST_DATA)
        call = Call(
            t=now, account=account, action=action, bucket=bucket, key=key,
            family=family, status=resp.status, code=code, request_id=rid,
        )
        if resp.status == 200 and action == "PutObject" and key:
            self.mark_exists(bucket, key, True)
        elif action == "DeleteObject" and resp.status in (200, 204) and key:
            self.mark_exists(bucket, key, False)
        elif resp.status == 404 and key:
            self.mark_exists(bucket, key, False)
        elif resp.status == 200 and action == "GetObject" and key:
            self.mark_exists(bucket, key, True)

        if call.status == 403 or call.code in DENY:
            await self._check_allowed_403(call)
        self._append_call(call)

    async def _check_allowed_403(self, call: Call) -> bool:
        # The single allowed 403: instance account GET snap-latest with the
        # object absent (no ListBucket on the metadata bucket).  Both v1
        # snapshot keys classify as meta-snap-v1.
        if (call.account == "engine" and call.action == "GetObject"
                and call.family == "meta-snap-v1"):
            if await self._object_missing(call.bucket, call.key):
                self._mark_allowed(call)
                return True
        return False
