"""Lost-field detection for state round-trips (EN-31)."""
from __future__ import annotations

import re
from typing import Any

MISSING = object()
KEY_RE = re.compile(r"^(?:[0-9a-f]{16,64}|kv/.*|seg2?/.*|_.*)$")
SPLIT_RE = re.compile(r"(?<!\\)\.")


def _esc(key: Any) -> str:
    return str(key).replace("\\", "\\\\").replace(".", "\\.")


def _unesc(token: str) -> str:
    return token.replace("\\.", ".").replace("\\\\", "\\")


def generic(path: str) -> str:
    out = []
    for token in SPLIT_RE.split(path):
        token = token.strip()
        if not token:
            continue
        base = _unesc(token)
        if re.fullmatch(r"\[\d+\]", base) or base.isdigit():
            out.append("[]")
        elif KEY_RE.match(base):
            out.append("<key>")
        else:
            out.append(base)
    return ".".join(out)


def flatten(value: Any, prefix: str = "") -> dict[str, Any]:
    out: dict[str, Any] = {}
    if isinstance(value, dict):
        for k in sorted(value, key=str):
            p = f"{prefix}.{_esc(k)}" if prefix else _esc(k)
            out.update(flatten(value[k], p))
    elif isinstance(value, list):
        for i, item in enumerate(value):
            p = f"{prefix}.[{i}]" if prefix else f"[{i}]"
            out.update(flatten(item, p))
    else:
        out[prefix] = value
    return out


def lost_fields(before: dict, after: dict, allowed: dict[str, str] | None = None) -> list[str]:
    allowed = allowed or {}
    b = flatten(before)
    a = flatten(after)
    lost = set()
    for path, value in b.items():
        gen = generic(path)
        if a.get(path, MISSING) != value and gen not in allowed:
            lost.add(gen)
    return sorted(lost)
