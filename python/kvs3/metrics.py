"""Metric definitions and in-process counters for the kvs3 cold tier."""
from __future__ import annotations

import functools
import importlib
from dataclasses import dataclass, field
from typing import Any, Optional

PREFIX = "vllm:kv_offload_rustfs_"


@dataclass(frozen=True)
class MetricDef:
    name: str
    type: str
    labels: tuple[str, ...] = ()
    help: str = ""

    @property
    def full_name(self) -> str:
        return PREFIX + self.name


_METRIC_DEFS: tuple[MetricDef, ...] = (
    MetricDef("requests_total", "counter", ("op", "result"), "Tier requests by operation and result"),
    MetricDef("request_seconds", "histogram", ("op",), "Tier request latency"),
    MetricDef("bytes_total", "counter", ("op",), "Bytes transferred by operation"),
    MetricDef("inflight", "gauge", ("op",), "In-flight operations"),
    MetricDef("lookup_decisions_total", "counter", ("decision",), "Lookup decisions"),
    MetricDef("store_admission_total", "counter", ("level", "decision"), "Store admission decisions"),
    MetricDef("load_deadline_total", "counter", (), "Load jobs hitting their deadline"),
    MetricDef("load_outcome_total", "counter", ("outcome",), "Load job outcomes"),
    MetricDef("config_unknown_total", "counter", (), "Unknown config keys ignored"),
    MetricDef("config_clamped_total", "counter", (), "Config values clamped or downgraded"),
    MetricDef("weights_state", "gauge", (), "Weights verification state 0 ok 1 verifying 2 mismatch 3 unverifiable-allowed 4 disabled"),
    MetricDef("partial_keys_total", "counter", (), "Load jobs returning partial keys"),
    MetricDef("verify_fail_total", "counter", ("reason",), "Read verification failures"),
    MetricDef("filter_keys", "gauge", (), "Keys in local presence filter"),
    MetricDef("catalog_lag_seconds", "gauge", (), "Catalog lag in seconds"),
    MetricDef("breaker_state", "gauge", (), "Breaker state 0 closed 1 open 2 half-open"),
    MetricDef("load_pred_over_actual", "histogram", (), "Predicted over actual load time"),
    MetricDef("method_seconds", "histogram", ("method",), "Tier method latency"),
    MetricDef("read_share_bytes_per_s", "gauge", (), "kvcat read share"),
    MetricDef("write_share_bytes_per_s", "gauge", (), "kvcat write share"),
    MetricDef("absent_keys", "gauge", (), "Absent keys in local set"),
    MetricDef("gamma", "gauge", (), "Read admission gamma"),
    MetricDef("queue_seconds", "histogram", ("op",), "Tier request queue latency"),
    MetricDef("service_seconds", "histogram", ("op",), "Tier request service latency"),
    MetricDef("breaker_write_state", "gauge", (), "Write breaker state 0 closed 1 open 2 half-open"),
    MetricDef("fenced", "gauge", (), "Instance is fenced / miss-only"),
    MetricDef("miss_only", "gauge", (), "Instance is miss-only"),
    MetricDef("ready", "gauge", (), "Engine ready flag"),
    MetricDef("read_enabled", "gauge", (), "Catalog read enabled flag"),
    MetricDef("write_enabled", "gauge", (), "Catalog write enabled flag"),
    # NOTE: do not define a gauge named "verify_fail": prometheus_client
    # registers Counter("..._verify_fail_total") under the base name
    # "..._verify_fail", which collides with a gauge of that name and
    # raises DuplicateTimeseries in real vLLM.
    MetricDef("load_failure_total", "counter", ("reason",), "Load key failures by reason"),
    MetricDef("store_jobs_total", "counter", ("result",), "Store job results"),
    MetricDef("hints_rejected_total", "counter", ("reason",), "Rejected client hint payloads"),
    MetricDef("zero_copy_objects", "gauge", (), "GET objects written directly into slots"),
    MetricDef("zero_copy_bytes", "gauge", (), "Bytes written directly into slots"),
    MetricDef("rdma_get_objects", "gauge", (), "GET objects completed via RDMA native transfer"),
    MetricDef("rdma_get_bytes", "gauge", (), "Bytes transferred via RDMA native transfer"),
    MetricDef("rdma_fallbacks", "gauge", (), "RDMA requests served over HTTP fallback"),
    MetricDef("rdma_declines", "gauge", (), "RDMA requests explicitly declined by server"),
    MetricDef("rdma_uncertain", "gauge", (), "Uncertain RDMA GET outcomes (deferred release)"),
    MetricDef("rdma_pending_releases", "gauge", (), "Pending RDMA deferred release tokens"),
    MetricDef("rdma_enabled", "gauge", (), "RDMA transport enabled flag"),
    MetricDef("rdma_mode", "gauge", (), "Effective RDMA mode 0=http 1=get 2=rdma"),
    MetricDef("rdma_degraded", "gauge", (), "RDMA adaptive fallback degraded flag"),
    MetricDef("prefetch_requests", "gauge", (), "Scratch prefetch requests submitted"),
    MetricDef("prefetch_hits", "gauge", (), "GETs served from the scratch prefetch cache"),
    MetricDef("prefetch_drops", "gauge", (), "Prefetch entries discarded or failed"),
    MetricDef("rdma_put_objects", "gauge", (), "PUT objects staged via RDMA multipart upload"),
    MetricDef("rdma_put_bytes", "gauge", (), "PUT bytes staged via RDMA multipart upload"),
    MetricDef("rdma_put_fallbacks", "gauge", (), "RDMA PUT attempts that fell back to HTTP PUT"),
    MetricDef("rdma_put_declines", "gauge", (), "RDMA PUT parts declined by server"),
    MetricDef("rdma_put_uncertain", "gauge", (), "Uncertain RDMA PUT outcomes"),
    MetricDef("report_buf_access_len", "gauge", (), "Buffered access reports awaiting next report"),
    MetricDef("report_access_dropped", "gauge", (), "Access reports dropped due to buffer overflow"),
    MetricDef("write_budget_denied", "gauge", (), "Writes skipped because write budget was insufficient"),
    MetricDef("write_budget_refunded_bytes", "gauge", (), "Write budget bytes refunded on job end or cancel"),
    MetricDef("write_budget_enforced", "gauge", (), "Write budget enforcement enabled flag"),
    MetricDef("write_durability_temp", "gauge", (), "PUT durability class is temp flag"),
    MetricDef("put_attempts", "gauge", (), "Actual PUT data attempts (HTTP PUT, RDMA UploadPart, segment PUT)"),
    MetricDef("put_attempt_bytes", "gauge", (), "Bytes sent by actual PUT data attempts"),
    MetricDef("put_orphan_bytes", "gauge", (), "Uploaded or attempted logical bytes never published or abandoned"),
    MetricDef("put_physical_wa", "gauge", (), "Write amplification: put_attempt_bytes / bytes_put"),
    MetricDef("put_temp_objects", "gauge", (), "Successful PUT keys/objects resolved to temp durability"),
    MetricDef("put_durable_objects", "gauge", (), "Successful PUT keys/objects resolved to durable durability"),
    MetricDef("presence_adds_len", "gauge", (), "Presence filter add delta entries"),
    MetricDef("presence_removes_len", "gauge", (), "Presence filter remove delta entries"),
    MetricDef("dropped_publishes", "gauge", (), "Publishes dropped due to staleness or full queue"),
    MetricDef("dropped_publishes_stale_ns", "gauge", (), "Publishes dropped because namespace became stale"),
    MetricDef("dropped_publishes_queue_full", "gauge", (), "Publishes dropped because publish queue was full"),
    MetricDef("put_seg_objects", "gauge", (), "PUT segment objects packed and uploaded"),
    MetricDef("put_seg_chunks", "gauge", (), "PUT chunks uploaded inside segment objects"),
    MetricDef("put_seg_fallbacks", "gauge", (), "PUT segment groups that fell back to per-key uploads"),
    MetricDef("get_seg_requests", "gauge", (), "GET ranged segment requests issued"),
    MetricDef("get_seg_chunks", "gauge", (), "GET chunks fetched via ranged segment requests"),
    MetricDef("get_seg_range_ignored", "gauge", (), "Segment GETs served with HTTP 200 Range ignored"),
    MetricDef("get_seg_map_fail", "gauge", (), "GET jobs failed due to kvcat segmap lookup failure"),
)
_DEFS_BY_NAME: dict[str, MetricDef] = {d.name: d for d in _METRIC_DEFS}


def build_metric_definitions() -> list[MetricDef]:
    """Return a fresh list copy of the immutable metric definitions."""
    return list(_METRIC_DEFS)


@functools.lru_cache(maxsize=None)
def _import_cached(name: str, importer: Any) -> Any:
    """Cache module imports while remaining sensitive to monkeypatched importers."""
    return importer(name)


def _load_metadata_classes():
    try:
        mod = _import_cached("vllm.v1.kv_offload.base", importlib.import_module)
        return (
            mod.OffloadingCounterMetadata,
            mod.OffloadingGaugeMetadata,
            mod.OffloadingHistogramMetadata,
        )
    except (ImportError, AttributeError) as exc:
        raise ImportError("vLLM metric metadata classes unavailable") from exc


@functools.lru_cache(maxsize=None)
def _vllm_metric_definitions_cached(loader: Any) -> dict[str, Any]:
    try:
        counter_cls, gauge_cls, hist_cls = loader()
    except ImportError:
        return {d.full_name: d for d in _METRIC_DEFS}
    out: dict[str, Any] = {}
    for d in _METRIC_DEFS:
        if d.type == "counter":
            md = counter_cls(documentation=d.help, labelnames=d.labels)
        elif d.type == "gauge":
            md = gauge_cls(documentation=d.help, labelnames=d.labels)
        else:
            md = hist_cls(documentation=d.help, labelnames=d.labels)
        out[d.full_name] = md
    return out


def vllm_metric_definitions(extra_config: Any = None) -> dict[str, Any]:
    """Return Prometheus definitions keyed by full metric name.

    Uses vLLM's OffloadingMetricMetadata classes when available; falls back to
    MetricDef in the lightweight mock environment. Results are cached per
    metadata loader so repeated scrapes do not rebuild definition objects.
    """
    return dict(_vllm_metric_definitions_cached(_load_metadata_classes))


def _real_stats_class():
    try:
        mod = _import_cached(
            "vllm.distributed.kv_transfer.kv_connector.v1.offloading.metrics",
            importlib.import_module,
        )
        return mod.OffloadingConnectorStats
    except (ImportError, AttributeError):
        return None


def _label_values(d: MetricDef, labels: tuple[tuple[str, str], ...]) -> tuple[str, ...]:
    if not d.labels:
        return ()
    mapping = dict(labels)
    return tuple(mapping.get(name, "") for name in d.labels)


def _fill_real_stats(stats: Any, metrics: "Metrics", engine_stats: Optional[dict[str, Any]]) -> None:
    defs = _DEFS_BY_NAME
    for (name, labels), value in metrics.counters.items():
        d = defs[name]
        stats.increase_counter(PREFIX + name, value, _label_values(d, labels))
    for (name, labels), value in metrics.gauges.items():
        d = defs[name]
        stats.set_gauge(PREFIX + name, value, _label_values(d, labels))
    for (name, labels), vals in metrics.histograms.items():
        d = defs[name]
        lv = _label_values(d, labels)
        for x in vals:
            stats.observe_histogram(PREFIX + name, x, lv)
    if engine_stats:
        for k, v in engine_stats.items():
            if not isinstance(v, (int, float)) or isinstance(v, bool):
                continue
            if k.startswith("verify_fail:"):
                reason = k.split(":", 1)[1]
                stats.increase_counter(PREFIX + "verify_fail_total", float(v), (reason,))
            elif k in defs:
                stats.set_gauge(PREFIX + k, float(v))


def make_connector_stats(metrics: "Metrics", engine_stats: Optional[dict[str, Any]] = None):
    real_cls = _real_stats_class()
    if real_cls is not None:
        stats = real_cls()
        _fill_real_stats(stats, metrics, engine_stats)
        return stats
    from vllm.v1.kv_offload.tiering.base import OffloadingConnectorStats as MockStats
    return MockStats(metrics=metrics.flatten(engine_stats))


def _labels_key(labels: Optional[dict[str, str]]) -> tuple[tuple[str, str], ...]:
    if not labels:
        return ()
    return tuple(sorted((str(k), str(v)) for k, v in labels.items()))


def _format_labels(labels: tuple[tuple[str, str], ...]) -> str:
    if not labels:
        return ""
    return "{" + ",".join(f'{k}="{v}"' for k, v in labels) + "}"


@dataclass
class Metrics:
    counters: dict[tuple[str, tuple[tuple[str, str], ...]], float] = field(default_factory=dict)
    gauges: dict[tuple[str, tuple[tuple[str, str], ...]], float] = field(default_factory=dict)
    histograms: dict[tuple[str, tuple[tuple[str, str], ...]], list[float]] = field(default_factory=dict)

    def inc(self, name: str, labels: Optional[dict[str, str]] = None, value: float = 1.0) -> None:
        key = (name, _labels_key(labels))
        self.counters[key] = self.counters.get(key, 0.0) + value

    def set_gauge(self, name: str, labels: Optional[dict[str, str]], value: float) -> None:
        self.gauges[(name, _labels_key(labels))] = float(value)

    def observe(self, name: str, labels: Optional[dict[str, str]], value: float) -> None:
        key = (name, _labels_key(labels))
        self.histograms.setdefault(key, []).append(float(value))

    def flatten(self, engine_stats: Optional[dict[str, Any]] = None) -> dict[str, float]:
        out: dict[str, float] = {}
        for (name, labels), value in self.counters.items():
            out[name + _format_labels(labels)] = value
        for (name, labels), value in self.gauges.items():
            out[name + _format_labels(labels)] = value
        for (name, labels), vals in self.histograms.items():
            out[name + "_count" + _format_labels(labels)] = float(len(vals))
            out[name + "_sum" + _format_labels(labels)] = float(sum(vals))
        if engine_stats:
            for k, v in engine_stats.items():
                if isinstance(v, (int, float)) and not isinstance(v, bool):
                    out[str(k)] = float(v)
        return out


def render_prometheus(definitions: list[MetricDef], stats: dict[str, float]) -> str:
    lines: list[str] = []
    for d in definitions:
        full = d.full_name
        lines.append(f"# TYPE {full} {d.type}")
        matched = []
        for key, val in stats.items():
            if key == d.name or key.startswith(d.name + "{") or key.startswith(d.name + "_count") or key.startswith(d.name + "_sum"):
                matched.append((key, val))
        if not matched:
            lines.append(f"{full} 0")
        else:
            for key, val in sorted(matched):
                lines.append(f"{full}{key[len(d.name):]} {val}")
    return "\n".join(lines) + "\n"
