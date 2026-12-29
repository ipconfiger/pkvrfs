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
    MISS = "MISS"
    HIT = "HIT"
    HIT_PENDING = "HIT_PENDING"
    RETRY = "RETRY"


class OffloadPolicy(Enum):
    CHUNK_LEVEL = "CHUNK_LEVEL"
    REQUEST_LEVEL = "REQUEST_LEVEL"


@dataclasses.dataclass(slots=True)
class OffloadingEvent:
    keys: list
    medium: Medium
    removed: bool
    locality: vllm.v1.kv_offload.base.Locality | None = None
    ownership: str | None = None
    removal_expected: bool = False
    metadata_only: bool = False
    req_context: vllm.v1.kv_offload.base.ReqContext | None = None


@dataclasses.dataclass(frozen=True)
class OffloadingMetricMetadata:
    documentation: str = ""
    labelnames: tuple = ()

    @property
    def labels(self) -> tuple:
        return self.labelnames


class OffloadingCounterMetadata(OffloadingMetricMetadata):
    pass


class OffloadingGaugeMetadata(OffloadingMetricMetadata):
    pass


class OffloadingHistogramMetadata(OffloadingMetricMetadata):
    pass


@dataclasses.dataclass
class OffloadingConnectorStats:
    """Real-shaped stats collector (vLLM 0.35 OffloadingConnectorStats)."""

    PREFIX = "vllm:kv_offload_rustfs_"
    data: dict = dataclasses.field(init=False)

    def __init__(self, metrics: Optional[dict] = None):
        self.data = {}
        self.metrics: dict[str, float] = dict(metrics or {})
        self.counters: dict[tuple, float] = {}
        self.gauges: dict[tuple, float] = {}
        self.histograms: list[tuple] = []

    def increase_counter(self, name: str, value: float, labelvalues: tuple = ()):
        key = (name, tuple(labelvalues))
        self.counters[key] = self.counters.get(key, 0.0) + float(value)
        base = name[len(self.PREFIX):] if name.startswith(self.PREFIX) else name
        self.metrics[base] = self.counters[key]

    def set_gauge(self, name: str, value: float, labelvalues: tuple = ()):
        key = (name, tuple(labelvalues))
        self.gauges[key] = float(value)
        base = name[len(self.PREFIX):] if name.startswith(self.PREFIX) else name
        if labelvalues:
            self.metrics[base + "{" + ",".join(str(x) for x in labelvalues) + "}"] = float(value)
        else:
            self.metrics[base] = float(value)

    def observe_histogram(self, name: str, value: float, labelvalues: tuple = ()):
        self.histograms.append((name, float(value), tuple(labelvalues)))
