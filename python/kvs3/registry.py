"""In-process registry of the active RustFSKVTier for the optional prefetch connector."""
from __future__ import annotations

from typing import Any, Optional

_tier: Optional[Any] = None


def set_tier(tier: Any) -> None:
    global _tier
    _tier = tier


def get_tier() -> Optional[Any]:
    return _tier


def clear() -> None:
    global _tier
    _tier = None
