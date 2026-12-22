from __future__ import annotations

import dataclasses
from enum import Enum
from typing import Any, Optional


class Medium(str, Enum):
    CPU = "CPU"
    STORAGE = "STORAGE"


class Locality(str, Enum):
    LOCAL = "LOCAL"
    REMOTE = "REMOTE"


class LookupResult(Enum):
    HIT = "HIT"
    MISS = "MISS"


class OffloadPolicy(Enum):
    REQUEST_LEVEL = "REQUEST_LEVEL"
    CHUNK_LEVEL = "CHUNK_LEVEL"


@dataclasses.dataclass
class OffloadingEvent:
    keys: tuple
    medium: Any
    removed: bool
    locality: Any
    req_context: Any = None


class OffloadingConnectorStats:
    def __init__(self, metrics: Optional[dict] = None, **kwargs: Any):
        self.metrics = dict(metrics or {})
        for k, v in kwargs.items():
            setattr(self, k, v)

    def __repr__(self) -> str:
        return f"OffloadingConnectorStats(metrics={self.metrics!r})"
