"""Request classification against registered shared prefixes and sessions."""
from __future__ import annotations

import hashlib
from typing import Any, Callable, Optional


class PrefixRegistry:
    def __init__(self):
        self._prefixes: list[tuple[str, tuple[int, ...]]] = []
        self._seen: set[str] = set()

    def register(self, prefix_tokens: list[int], doc_id: Optional[str] = None) -> str:
        toks = tuple(int(t) for t in prefix_tokens)
        if doc_id is None:
            doc_id = hashlib.sha256(",".join(str(t) for t in toks).encode()).hexdigest()[:16]
        self._prefixes.append((doc_id, toks))
        return doc_id

    def match(self, tokens: list[int]) -> Optional[tuple[str, int]]:
        t = tuple(tokens)
        best: Optional[tuple[str, int]] = None
        for doc_id, prefix in self._prefixes:
            if len(prefix) <= len(t) and t[:len(prefix)] == prefix:
                if best is None or len(prefix) > best[1]:
                    best = (doc_id, len(prefix))
        return best

    def first_seen(self, doc_id: str) -> bool:
        if doc_id in self._seen:
            return False
        self._seen.add(doc_id)
        return True


def _body_text(body: Any) -> str:
    if not isinstance(body, dict):
        return ""
    if isinstance(body.get("prompt"), str):
        return body["prompt"]
    msgs = body.get("messages")
    if isinstance(msgs, list):
        parts = []
        for m in msgs:
            if isinstance(m, dict) and isinstance(m.get("content"), str):
                parts.append(m["content"])
        return "".join(parts)
    return ""


def _session_header(headers: Optional[dict]) -> Optional[str]:
    if not headers:
        return None
    for k, v in headers.items():
        if str(k).lower() == "x-session-id":
            return str(v)
    return None


def _classify_full(body: Any, registry: Optional[PrefixRegistry],
                   tokenizer: Optional[Callable[[str], list[int]]],
                   min_load_tokens: int, session_id: Optional[str]) -> tuple[str, int, bool]:
    if registry is not None:
        if tokenizer is None:
            raise ValueError("tokenizer is required when classifying against shared prefixes")
        tokens = tokenizer(_body_text(body))
        m = registry.match(tokens)
        if m is not None and m[1] >= min_load_tokens:
            return "shared", m[1], registry.first_seen(m[0])
    if session_id:
        return "session", 0, False
    return "auto", 0, False


def classify(body: Any, registry: Optional[PrefixRegistry] = None,
             tokenizer: Optional[Callable[[str], list[int]]] = None,
             min_load_tokens: int = 2048, headers: Optional[dict] = None) -> tuple[str, int]:
    cls, shared_len, _ = _classify_full(body, registry, tokenizer, min_load_tokens, _session_header(headers))
    return cls, shared_len
