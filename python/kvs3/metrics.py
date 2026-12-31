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
    buckets: tuple[float, ...] = ()

    @property
    def full_name(self) -> str:
        return PREFIX + self.name


METHOD_SECONDS_BUCKETS = (
    1e-5, 2e-5, 5e-5, 1e-4, 2e-4, 5e-4,
    1e-3, 2e-3, 5e-3, 1e-2, 2e-2, 5e-2,
)
LOAD_PRED_BUCKETS = (0.25, 0.5, 0.67, 0.8, 0.9, 1.0, 1.1, 1.2, 1.5, 2.0, 4.0)
DEFAULT_SECONDS_BUCKETS = (
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
)

_METRIC_DEFS: tuple[MetricDef, ...] = (
    MetricDef("requests_total", "counter", ("op", "result"), "Tier requests by operation and result"),
    MetricDef("request_seconds", "histogram", ("op",), "Tier request latency", DEFAULT_SECONDS_BUCKETS),
    MetricDef("object_seconds", "histogram", ("op", "phase"), "Object transfer latency", DEFAULT_SECONDS_BUCKETS),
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
    MetricDef("load_pred_over_actual", "histogram", (), "Predicted over actual load time", LOAD_PRED_BUCKETS),
    MetricDef("method_seconds", "histogram", ("method",), "Tier method latency", METHOD_SECONDS_BUCKETS),
    MetricDef("read_admission_total", "counter", ("decision", "reason"), "Read admission decisions"),
    MetricDef("tentative_wait_seconds", "histogram", (), "Time spent waiting on tentative keys", DEFAULT_SECONDS_BUCKETS),
    MetricDef("tentative_total", "counter", ("result",), "Tentative wait results"),
    MetricDef("cold_hit_requests_total", "counter", ("result",), "Cold hit SLO by request"),
    MetricDef("write_rows_total", "counter", ("result",), "Write row outcomes"),
    MetricDef("secret_reload_failed_total", "counter", ("file",), "Secret/credential file reload failures"),
    MetricDef("secret_generation", "gauge", ("file",), "Secret/credential file content generation hash prefix"),
    MetricDef("build_info", "gauge", ("build_id", "version"), "Tier build id and version"),
    MetricDef("log_dropped_total", "counter", (), "Structured log lines dropped"),
    MetricDef("get_retries_total", "counter", ("reason",), "GET object retries"),
    MetricDef("catalog_timeline", "gauge", (), "Catalog timeline generation"),
    MetricDef("publish_replayed_total", "counter", (), "Publish replay count"),
    MetricDef("presence_hold_us_max", "gauge", (), "Max presence write-lock hold in microseconds"),
    MetricDef("poisoned_total", "counter", (), "Poisoned lock recoveries"),
    MetricDef("panics_total", "counter", (), "Supervised panic count"),
    MetricDef("prefault_blocks", "gauge", (), "Total prefault blocks"),
    MetricDef("prefault_blocks_done", "gauge", (), "Completed prefault blocks"),
    MetricDef("prefault_failed", "gauge", (), "Failed prefault blocks"),
    MetricDef("prefault_forced", "gauge", (), "Forced prefault blocks"),
    MetricDef("read_permits_in_use", "gauge", (), "Fleet GET permits held (executor)"),
    MetricDef("read_permits_cwnd", "gauge", (), "Fleet GET permit congestion window"),
    MetricDef("retry_denied", "counter", (), "Retries denied by overload gate"),
    MetricDef("slot_conflict", "counter", (), "Slot lease conflicts"),
    MetricDef("would_eject", "gauge", (), "Endpoints that would be ejected in observe mode"),
    MetricDef("probe_total", "counter", (), "Endpoint probe count"),
    MetricDef("congested_total", "counter", (), "Endpoint congestion signals"),
    MetricDef("admit_bandwidth_bytes_per_s", "gauge", ("kind",), "Admission bandwidth estimate"),
    MetricDef("read_permits", "gauge", ("kind",), "Fleet GET permits held"),
    MetricDef("endpoint_state", "gauge", ("ep",), "Endpoint health summary"),
    MetricDef("register_rejected_total", "counter", ("reason",), "Registration rejections"),
    MetricDef("config_errors_total", "counter", (), "Engine configuration errors"),
    MetricDef("numa_bind_failures_total", "counter", (), "NUMA bind failures"),
    MetricDef("read_share_bytes_per_s", "gauge", (), "kvcat read share"),
    MetricDef("write_share_bytes_per_s", "gauge", (), "kvcat write share"),
    MetricDef("absent_keys", "gauge", (), "Absent keys in local set"),
    MetricDef("gamma", "gauge", (), "Read admission gamma"),
    MetricDef("queue_seconds", "histogram", ("op",), "Tier request queue latency", DEFAULT_SECONDS_BUCKETS),
    MetricDef("service_seconds", "histogram", ("op",), "Tier request service latency", DEFAULT_SECONDS_BUCKETS),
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
    MetricDef("put_rate_bytes_per_s", "gauge", (), "PUT rate estimate in bytes per second"),
    MetricDef("claim_retries", "counter", (), "Catalog claim retries"),
    MetricDef("control_lock_hot", "counter", (), "Control lock hot-path contention events"),
    MetricDef("rx_wakeups", "counter", (), "RX queue wakeups"),
    MetricDef("lowat_leak", "counter", (), "SO_RCVLOWAT leak counters"),
    MetricDef("publish_queue_len", "gauge", (), "Pending publish queue length"),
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
    # Additional engine-emitted keys (EN-14).
    MetricDef("read_demand_bytes_per_s", "gauge", (), "Engine read demand estimate"),
    MetricDef("queued_read_bytes", "gauge", (), "Bytes queued for GET"),
    MetricDef("inflight_read_bytes", "gauge", (), "Bytes in-flight for GET"),
    MetricDef("write_tokens", "gauge", (), "Write budget tokens"),
    MetricDef("none_hash_mismatch", "gauge", (), "NONE_HASH fingerprint mismatch flag"),
    MetricDef("switch_pending", "gauge", (), "Namespace/weights switch pending flag"),
    MetricDef("switch_attempts", "gauge", (), "Namespace/weights switch attempts"),
    MetricDef("mac_enabled", "gauge", (), "Control/data MAC enabled flag"),
    MetricDef("frontier_counts_len", "gauge", (), "Frontier count table entries"),
    MetricDef("frontier_len", "gauge", (), "Frontier entries"),
    MetricDef("frontier_dropped", "gauge", (), "Dropped frontier updates"),
    MetricDef("frontier_rtt_ms", "gauge", (), "Frontier report RTT milliseconds"),
    MetricDef("pending_publishes_len", "gauge", (), "Pending publish entries"),
    MetricDef("pending_releases_len", "gauge", (), "Pending release entries"),
    MetricDef("report_buf_absent_len", "gauge", (), "Buffered absent reports"),
    MetricDef("report_buf_corrupt_len", "gauge", (), "Buffered corrupt reports"),
    MetricDef("report_buf_frontier_len", "gauge", (), "Buffered frontier reports"),
    MetricDef("own_writes_keys", "gauge", (), "Own-write filter keys"),
    MetricDef("key_cooldown", "gauge", (), "Keys in failure cooldown"),
    MetricDef("presence_tentative_len", "gauge", (), "Tentative presence entries"),
    MetricDef("quarantined_slots", "gauge", (), "Quarantined GPU slots"),
    MetricDef("block", "gauge", (), "Read block bitmask"),
    MetricDef("write_block", "gauge", (), "Write block bitmask"),
)
_DEFS_BY_NAME: dict[str, MetricDef] = {d.name: d for d in _METRIC_DEFS}

# Engine stats_map values that are cumulative counters since engine start.
# They must be differenced on the Python side before being emitted to vLLM's
# stats collector (an increase_counter call adds the full cumulative value on
# every scrape otherwise).  Gauges are intentionally excluded.
CUMULATIVE_ENGINE_EXACT = frozenset({
    "config_error",
    "numa_bind_failures",
    "log_dropped_total",
    "probe_total",
    "congested_total",
    "panics_total",
    "poisoned_total",
    "publish_replayed_total",
    "slot_conflict",
    "retry_denied",
    "claim_retries",
    "control_lock_hot",
    "rx_wakeups",
    "lowat_leak",
})
CUMULATIVE_ENGINE_PREFIXES = (
    "verify_fail:",
    "load_outcome_total:",
    "write_rows_total:",
    "register_rejected_total:",
    "register_rejected:",
    "get_retries_total:",
)


def is_cumulative_engine_stat(key: str) -> bool:
    return key in CUMULATIVE_ENGINE_EXACT or key.startswith(CUMULATIVE_ENGINE_PREFIXES)


def delta_engine_stats(engine_stats: dict[str, Any],
                       baseline: dict[str, float]) -> dict[str, Any]:
    """Return engine_stats with cumulative keys replaced by their delta.

    baseline is updated in place with the observed cumulative values.  Negative
    deltas (engine generation reset or a counter rollback) clamp to 0.
    """
    out: dict[str, Any] = {}
    for key, value in engine_stats.items():
        if (is_cumulative_engine_stat(key)
                and isinstance(value, (int, float))
                and not isinstance(value, bool)):
            cur = float(value)
            prev = baseline.get(key, 0.0)
            delta = cur - prev
            if delta < 0.0:
                delta = 0.0
            baseline[key] = cur
            out[key] = delta
        else:
            out[key] = value
    return out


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


def _make_metadata(counter_cls: Any, gauge_cls: Any, hist_cls: Any, d: MetricDef) -> Any:
    if d.type == "counter":
        return counter_cls(documentation=d.help, labelnames=d.labels)
    if d.type == "gauge":
        return gauge_cls(documentation=d.help, labelnames=d.labels)
    try:
        return hist_cls(documentation=d.help, labelnames=d.labels, buckets=list(d.buckets))
    except TypeError:
        return hist_cls(documentation=d.help, labelnames=d.labels)


@functools.lru_cache(maxsize=None)
def _metadata_classes_cached(loader: Any) -> tuple[Any, Any, Any]:
    return loader()


@functools.lru_cache(maxsize=None)
def _vllm_metric_definitions_cached(loader: Any) -> dict[str, Any]:
    try:
        counter_cls, gauge_cls, hist_cls = _metadata_classes_cached(loader)
    except ImportError:
        return {d.full_name: d for d in _METRIC_DEFS}
    out: dict[str, Any] = {}
    for d in _METRIC_DEFS:
        out[d.full_name] = _make_metadata(counter_cls, gauge_cls, hist_cls, d)
    return out


def _engine_metric_defs() -> list[MetricDef]:
    try:
        from . import _native  # type: ignore[attr-defined]
        raw = _native.engine_metric_descs()  # type: ignore[attr-defined]
    except Exception:  # noqa: BLE001 - old engine or stub
        return []
    defs: list[MetricDef] = []
    for item in raw or ():
        try:
            name, kind, labels, help_text = item
        except (TypeError, ValueError):
            continue
        if isinstance(labels, str):
            names = tuple(
                token.split("=", 1)[0] for token in labels.split(",") if token.strip()
            )
        else:
            names = tuple(labels or ())
        typ = "counter" if str(kind).lower().startswith("count") else "gauge"
        defs.append(MetricDef(str(name), typ, names, str(help_text)))
    return defs


def vllm_metric_definitions(extra_config: Any = None) -> dict[str, Any]:
    """Return Prometheus definitions keyed by full metric name.

    Uses vLLM's OffloadingMetricMetadata classes when available; falls back to
    MetricDef in the lightweight mock environment. Results are cached per
    metadata loader so repeated scrapes do not rebuild definition objects.
    """
    loader = _load_metadata_classes
    out = dict(_vllm_metric_definitions_cached(loader))
    engine_defs = _engine_metric_defs()
    if engine_defs:
        try:
            counter_cls, gauge_cls, hist_cls = _metadata_classes_cached(loader)
        except ImportError:
            for d in engine_defs:
                out.setdefault(PREFIX + d.name, d)
        else:
            for d in engine_defs:
                out.setdefault(PREFIX + d.name, _make_metadata(counter_cls, gauge_cls, hist_cls, d))
    return out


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


_SKIP_ENGINE_STATS = frozenset({
    "adds_keys", "removes_keys", "prefetch_requests", "prefetch_hits",
    "prefetch_drops",
})


def resolve_engine_stat(key: str) -> Optional[tuple[str, tuple[tuple[str, str], ...]]]:
    """Map one engine stats_map key to (metric name, label pairs).

    Returns None for historical keys intentionally dropped from the emitted
    metric set. Raises AssertionError for unregistered keys so a new engine
    counter cannot silently disappear from the scrape contract.
    """
    if key in _SKIP_ENGINE_STATS:
        return None
    if key == "config_error":
        return ("config_errors_total", ())
    if key == "numa_bind_failures":
        return ("numa_bind_failures_total", ())
    if ":" in key:
        base_name, label = key.split(":", 1)
        if key.startswith("verify_fail:"):
            return ("verify_fail_total", (("reason", label),))
        for prefix, metric_name, label_name in (
            ("load_outcome_total:", "load_outcome_total", "outcome"),
            ("write_rows_total:", "write_rows_total", "result"),
            ("register_rejected_total:", "register_rejected_total", "reason"),
            ("register_rejected:", "register_rejected_total", "reason"),
        ):
            if key.startswith(prefix):
                return (metric_name, ((label_name, label),))
        base_def = _DEFS_BY_NAME.get(base_name)
        if base_def is not None and base_def.labels:
            return (base_name, ((base_def.labels[0], label),))
    md = _DEFS_BY_NAME.get(key)
    assert md is not None, f"unregistered engine metric: {key}"
    return (key, ())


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
        keys = set(engine_stats)
        for k, v in engine_stats.items():
            if not isinstance(v, (int, float)) or isinstance(v, bool):
                continue
            if (k.startswith("register_rejected:")
                    and not k.startswith("register_rejected_total:")):
                # Legacy duplicate alias: when the canonical key is present the
                # alias is rejected rather than double-counted.
                label = k.split(":", 1)[1]
                if f"register_rejected_total:{label}" in keys:
                    continue
            target = resolve_engine_stat(k)
            if target is None:
                continue
            metric_name, label_pairs = target
            d = defs[metric_name]
            lv = _label_values(d, label_pairs)
            if d.type == "counter":
                stats.increase_counter(PREFIX + metric_name, float(v), lv)
            else:
                stats.set_gauge(PREFIX + metric_name, float(v), lv)


def make_connector_stats(metrics: "Metrics", engine_stats: Optional[dict[str, Any]] = None):
    real_cls = _real_stats_class()
    if real_cls is not None:
        stats = real_cls()
        _fill_real_stats(stats, metrics, engine_stats)
        return stats
    mod = __import__(
        "vllm.v1.kv_offload.tiering.base",
        fromlist=["OffloadingConnectorStats"],
    )
    return mod.OffloadingConnectorStats(metrics=metrics.flatten(engine_stats))


def _labels_key(labels: Optional[dict[str, str]]) -> tuple[tuple[str, str], ...]:
    if not labels:
        return ()
    return tuple(sorted((str(k), str(v)) for k, v in labels.items()))


def _format_labels(labels: tuple[tuple[str, str], ...]) -> str:
    if not labels:
        return ""
    return "{" + ",".join(f'{k}="{v}"' for k, v in labels) + "}"


class CounterCell:
    """Pre-bound counter handle: hot paths only do one dict update."""
    __slots__ = ("key", "v", "_d")

    def __init__(self, counters: dict, key: tuple[str, tuple[tuple[str, str], ...]], v: float = 0.0):
        self._d = counters
        self.key = key
        self.v = v

    def add(self, n: float = 1.0) -> None:
        self.v += n
        self._d[self.key] = self._d.get(self.key, 0.0) + n


@dataclass
class Metrics:
    counters: dict[tuple[str, tuple[tuple[str, str], ...]], float] = field(default_factory=dict)
    gauges: dict[tuple[str, tuple[tuple[str, str], ...]], float] = field(default_factory=dict)
    histograms: dict[tuple[str, tuple[tuple[str, str], ...]], list[float]] = field(default_factory=dict)

    def inc(self, name: str, labels: Optional[dict[str, str]] = None, value: float = 1.0) -> None:
        key = (name, _labels_key(labels))
        self.counters[key] = self.counters.get(key, 0.0) + value

    def counter(self, name: str, labels: Optional[dict[str, str]] = None, **extra: str) -> CounterCell:
        if labels:
            merged: dict[str, str] = {str(k): str(v) for k, v in labels.items()}
        else:
            merged = {}
        for k, v in extra.items():
            merged[str(k)] = str(v)
        key = (name, _labels_key(merged))
        return CounterCell(self.counters, key, self.counters.get(key, 0.0))

    def set_gauge(self, name: str, labels: Optional[dict[str, str]], value: float) -> None:
        self.gauges[(name, _labels_key(labels))] = float(value)

    def observe(self, name: str, labels: Optional[dict[str, str]], value: float) -> None:
        key = (name, _labels_key(labels))
        self.histograms.setdefault(key, []).append(float(value))

    def move_into(self, stats: Any) -> None:
        _fill_real_stats(stats, self, None)
        self.counters = {}
        self.histograms = {}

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

# Fixed sample id ordering for drain_samples(): the Rust side drains in this
# order.  Each entry is (metric name, label tuple).
_SAMPLE_SERIES: tuple[tuple[str, tuple[tuple[str, str], ...]], ...] = (
    ("object_seconds", (("op", "get"), ("phase", "queue"))),
    ("object_seconds", (("op", "get"), ("phase", "first_byte"))),
    ("object_seconds", (("op", "get"), ("phase", "body"))),
    ("object_seconds", (("op", "put"), ("phase", "queue"))),
    ("object_seconds", (("op", "put"), ("phase", "first_byte"))),
    ("object_seconds", (("op", "put"), ("phase", "body"))),
    ("request_seconds", (("op", "get"),)),
    ("request_seconds", (("op", "put"),)),
    ("request_seconds", (("op", "claim"),)),
    ("request_seconds", (("op", "publish"),)),
    ("request_seconds", (("op", "report"),)),
    ("request_seconds", (("op", "heartbeat"),)),
    ("request_seconds", (("op", "delta"),)),
    ("request_seconds", (("op", "snapshot"),)),
    ("request_seconds", (("op", "register"),)),
)


def parse_desc_labels(labels: str) -> tuple[tuple[str, str], ...]:
    """Parse an engine descriptor label string like 'op=get,phase=body'."""
    if not labels:
        return ()
    out: list[tuple[str, str]] = []
    for token in labels.split(","):
        token = token.strip()
        if not token:
            continue
        if "=" in token:
            k, v = token.split("=", 1)
            out.append((k.strip(), v.strip()))
        else:
            out.append((token, ""))
    return tuple(out)


class Emitter:
    """Delta emitter from engine stats frames/samples to vLLM stats objects."""

    FULL_EVERY = 30.0

    def __init__(self, engine: Any, metrics: "Metrics", stats_cls: Any,
                 descs: Optional[list[tuple[str, str, str, str]]] = None):
        self._engine = engine
        self._metrics = metrics
        self._stats_cls = stats_cls
        if descs is None:
            try:
                from . import _native  # type: ignore[attr-defined]
                descs = list(_native.engine_metric_descs())  # type: ignore[attr-defined]
            except Exception:  # noqa: BLE001
                descs = []
        parsed = []
        for item in descs or ():
            name, kind, labels, _help = item
            parsed.append((
                PREFIX + str(name),
                str(kind).lower().startswith("count"),
                parse_desc_labels(str(labels)),
            ))
        self._descs = parsed
        self._last = [0.0] * len(parsed)
        self._full_at = 0.0

    @property
    def has_native(self) -> bool:
        return bool(self._descs) and hasattr(self._engine, "stats_frame")

    def collect(self, now: float) -> Any:
        if not self.has_native:
            return None
        out = self._stats_cls()
        raw = self._engine.stats_frame()
        if isinstance(raw, (bytes, bytearray, memoryview)) and len(raw) >= 8:
            import array
            header = bytes(raw[:8])
            generation = int.from_bytes(header, "little")
            vals = list(array.array("d", bytes(raw[8:])))
            if len(vals) < len(self._descs):
                vals.extend([0.0] * (len(self._descs) - len(vals)))
        else:
            vals = [float(x) for x in (raw or [])]
            generation = 0
            del generation
        full = now >= self._full_at
        if full:
            self._full_at = now + self.FULL_EVERY
        old_vals = self._last
        for idx, (name, is_counter, labels) in enumerate(self._descs):
            new = vals[idx] if idx < len(vals) else 0.0
            old = old_vals[idx] if idx < len(old_vals) else 0.0
            if is_counter:
                if full or new > old:
                    out.increase_counter(name, max(0.0, new - old), tuple(
                        v for _k, v in labels))
            else:
                if full or new != old:
                    out.set_gauge(name, new, tuple(v for _k, v in labels))
        self._last = vals
        drain = getattr(self._engine, "drain_samples", None)
        if drain is not None:
            for entry in drain() or ():
                try:
                    sid, payload = entry
                except (TypeError, ValueError):
                    continue
                if sid < 0 or sid >= len(_SAMPLE_SERIES):
                    continue
                name, labels = _SAMPLE_SERIES[sid]
                if isinstance(payload, (bytes, bytearray, memoryview)):
                    import array
                    samples = list(array.array("f", bytes(payload)))
                else:
                    samples = list(payload or ())
                lv = tuple(v for _k, v in labels)
                for x in samples:
                    out.observe_histogram(PREFIX + name, float(x), lv)
        self._metrics.move_into(out)
        is_empty = getattr(out, "is_empty", None)
        if callable(is_empty) and is_empty():
            return None
        return out

