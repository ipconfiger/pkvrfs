"""C062 metric registry, stats-map, native descriptor and Emitter consistency."""
from __future__ import annotations

import re
import struct
import tomllib
from pathlib import Path

from conftest import build_tier, make_job, make_key, make_req_ctx
from kvs3 import _native, identity
from kvs3.metrics import (
    CUMULATIVE_ENGINE_EXACT,
    PREFIX,
    Emitter,
    Metrics,
    _engine_metric_defs,
    _fill_real_stats,
    build_metric_definitions,
    delta_engine_stats,
    is_cumulative_engine_stat,
    parse_desc_labels,
    render_prometheus,
    resolve_engine_stat,
)
from vllm.v1.kv_offload.base import LookupResult
from vllm.v1.kv_offload.tiering.base import Completion

ROOT = Path(__file__).resolve().parents[2]


def _stats_map_keys() -> set[str]:
    src = (ROOT / "crates" / "kvs3-engine" / "src" / "lib.rs").read_text(encoding="utf-8")
    body = src[src.index("pub(crate) fn stats_map"):src.index("/// Per-boot random 16 hex chars")]
    keys: set[str] = set()
    for m in re.finditer(r'map\.insert\(\s*"([^"]+)"', body):
        keys.add(m.group(1))
    for m in re.finditer(r'map\.insert\(\s*format!\(\s*"([^"]+)"', body):
        keys.add(re.sub(r"\{[^}]+\}", "sample", m.group(1)))
    return keys


class _Stats:
    def __init__(self):
        self.calls: list[tuple[str, str, float, tuple[str, ...]]] = []

    def increase_counter(self, name, value, labelvalues=()):
        self.calls.append(("counter", name, value, tuple(labelvalues)))

    def set_gauge(self, name, value, labelvalues=()):
        self.calls.append(("gauge", name, value, tuple(labelvalues)))

    def observe_histogram(self, name, value, labelvalues=()):
        self.calls.append(("histogram", name, value, tuple(labelvalues)))


class _EmptyMetrics(Metrics):
    def __init__(self):
        super().__init__()


def test_c062_expected_metrics_manifest_matches_definitions():
    raw = tomllib.loads((ROOT / "tests" / "unit" / "expected_metrics.toml").read_text(encoding="utf-8"))
    assert raw["schema"] == 1
    entries = raw["metric"]
    names = [e["name"] for e in entries]
    assert len(names) == len(set(names))
    assert {"build_info", "read_permits", "admit_bandwidth_bytes_per_s",
            "object_seconds", "quarantined_slots"} <= set(names)
    defs = {d.name: d for d in build_metric_definitions()}
    assert len(defs) == len(build_metric_definitions())
    for entry in entries:
        d = defs.get(entry["name"])
        assert d is not None, entry["name"]
        assert d.type == entry["type"], entry["name"]
        assert list(d.labels) == entry["labels"], entry["name"]
        assert d.help
        assert entry["since"] in ("R5.0", "R5.1", "R5.2")


def test_c062_stats_map_keys_map_exactly_and_uniquely():
    keys = _stats_map_keys()
    assert len(keys) > 90
    assert {"register_rejected_total:sample", "endpoint_state:sample",
            "admit_bandwidth_bytes_per_s:cap", "read_permits:granted",
            "verify_fail:sample", "config_error"} <= keys

    expected_calls = []
    targets: list[tuple[str, tuple[str, ...]]] = []
    for key in sorted(keys):
        target = resolve_engine_stat(key)
        if key in ("adds_keys", "removes_keys", "prefetch_requests",
                   "prefetch_hits", "prefetch_drops"):
            assert target is None, key
            continue
        assert target is not None, key
        name, label_pairs = target
        defs = {d.name: d for d in build_metric_definitions()}
        d = defs[name]
        assert d.labels == tuple(label for label, _ in label_pairs), key
        label_values = tuple(value for _, value in label_pairs)
        kind = "counter" if d.type == "counter" else "gauge"
        expected_calls.append((kind, PREFIX + name, 1.5, label_values))
        targets.append((name, label_values))
    # Every stats_map key maps to one distinct (metric, label-values) target.
    assert len(targets) == len(set(targets))

    out = _Stats()
    engine_stats = {key: 1.5 for key in sorted(keys)}
    _fill_real_stats(out, _EmptyMetrics(), engine_stats)
    assert out.calls == expected_calls


def test_c062_duplicate_register_rejected_alias_rejected():
    canonical = resolve_engine_stat("register_rejected_total:busy")
    legacy = resolve_engine_stat("register_rejected:busy")
    assert canonical == legacy == ("register_rejected_total", (("reason", "busy"),))

    out = _Stats()
    _fill_real_stats(out, _EmptyMetrics(), {
        "register_rejected_total:busy": 7.0,
        "register_rejected:busy": 99.0,
    })
    assert out.calls == [
        ("counter", PREFIX + "register_rejected_total", 7.0, ("busy",)),
    ]
    out2 = _Stats()
    _fill_real_stats(out2, _EmptyMetrics(), {"register_rejected:slow": 5.0})
    assert out2.calls == [
        ("counter", PREFIX + "register_rejected_total", 5.0, ("slow",)),
    ]


def test_c062_all_stats_map_counters_are_cumulative_and_delta_twice():
    keys = _stats_map_keys()
    counters: set[str] = set()
    gauges: set[str] = set()
    for key in keys:
        target = resolve_engine_stat(key)
        if target is None:
            continue
        name, _labels = target
        d = {x.name: x for x in build_metric_definitions()}[name]
        if d.type == "counter":
            counters.add(key)
        else:
            gauges.add(key)
    assert counters
    assert gauges
    for key in sorted(counters):
        assert is_cumulative_engine_stat(key), key
    assert {"claim_retries", "control_lock_hot"} <= CUMULATIVE_ENGINE_EXACT

    engine = {key: float(i + 1) for i, key in enumerate(sorted(keys))}
    base: dict[str, float] = {}
    first = delta_engine_stats(engine, base)
    for key in counters:
        assert first[key] == engine[key], key
    for key in gauges:
        assert first[key] == engine[key], key
    second = delta_engine_stats(engine, base)
    for key in counters:
        assert second[key] == 0.0, key
    for key in gauges:
        assert second[key] == engine[key], key
    # A real counter increase is emitted as the delta, rollback clamps to 0.
    first_key = sorted(counters)[0]
    engine[first_key] += 3.0
    third = delta_engine_stats(engine, base)
    assert third[first_key] == 3.0
    engine[first_key] = 1.0
    fourth = delta_engine_stats(engine, base)
    assert fourth[first_key] == 0.0
    assert base[first_key] == 1.0


def test_c062_native_descs_match_defs_and_emitter_frame():
    raw = _native.engine_metric_descs()
    assert raw and all(len(x) == 4 for x in raw)
    defs = {d.name: d for d in build_metric_definitions()}
    expected_frame = []
    for name, kind, labels, help_text in raw:
        d = defs.get(name)
        assert d is not None, name
        assert d.type == ("counter" if kind.lower().startswith("count") else "gauge"), name
        assert d.help
        desc_labels = parse_desc_labels(labels)
        assert d.labels == tuple(k for k, _ in desc_labels), name
        expected_frame.append((
            name, d.type, tuple(k for k, _ in desc_labels), help_text,
        ))
    parsed = _engine_metric_defs()
    assert len(parsed) == len(raw)
    assert [(d.name, d.type, d.labels, d.help) for d in parsed] == expected_frame
    assert callable(getattr(_native.Engine, "stats_frame", None))

    class Stats:
        def __init__(self):
            self.counters = {}
            self.gauges = {}
            self.hists = []

        def increase_counter(self, name, value, labelvalues=()):
            self.counters[(name, tuple(labelvalues))] = value

        def set_gauge(self, name, value, labelvalues=()):
            self.gauges[(name, tuple(labelvalues))] = value

        def observe_histogram(self, name, value, labelvalues=()):
            self.hists.append((name, value, tuple(labelvalues)))

        def is_empty(self):
            return not (self.counters or self.gauges or self.hists)

    class FrameEngine:
        def __init__(self, vals):
            self.vals = list(vals)
            self.samples: list = []

        def stats_frame(self):
            return struct.pack("<Q", 1) + struct.pack("<" + "d" * len(self.vals), *self.vals)

        def drain_samples(self):
            out, self.samples = self.samples, []
            return out

    n = len(raw)
    vals = [float(i + 1) for i in range(n)]
    eng = FrameEngine(vals)
    em = Emitter(eng, Metrics(), Stats, descs=None)
    assert len(em._descs) == n
    out = em.collect(100.0)
    expected_counters = {}
    expected_gauges = {}
    for idx, (name, kind, labels, _help) in enumerate(raw):
        label_values = tuple(v for _, v in parse_desc_labels(labels))
        key = (PREFIX + name, label_values)
        if kind.lower().startswith("count"):
            expected_counters[key] = vals[idx]
        else:
            expected_gauges[key] = vals[idx]
    assert len(expected_counters) + len(expected_gauges) == n
    assert out.counters == expected_counters
    assert out.gauges == expected_gauges
    assert em.collect(101.0) is None
    # Counter delta and gauge change only report changed series.
    for idx, (name, kind, labels, _help) in enumerate(raw):
        if kind.lower().startswith("count"):
            eng.vals[idx] += 5.0
            changed_key = (PREFIX + name, tuple(v for _, v in parse_desc_labels(labels)))
            break
    out2 = em.collect(102.0)
    assert out2.counters == {changed_key: 5.0}
    assert not out2.gauges


def test_c062_real_emission_paths_and_prometheus_renderer(monkeypatch, creds_file, tmp_path):
    tier, eng, _ = build_tier(monkeypatch, creds_file, cfg_overrides={
        "read_policy": {"mode": "throughput", "ttft_budget_s": 100.0,
                        "min_load_tokens": 4},
    })
    assert any(name == "build_info" for (name, _labels) in tier._metrics.gauges)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("c062-a", positions={k1: 4, k2: 8},
                       kv_transfer_params={"kvs3": {"class": "shared"}},
                       num_prompt_tokens=16)
    tier.on_new_request(ctx)
    eng.present = set()
    eng.contiguous_map = {k1: True}
    eng.b_share = 1e12
    eng.inflight_read = 0
    eng.probe_runs = None
    eng.probe_flags = 1

    tier.submit_store(make_job(1, [k1], ctx=ctx))
    eng.polled.append(Completion(1, [True], bytes=64, seconds=0.01, finished_at=1.0))
    tier.get_finished_jobs()
    eng.present = {k1}

    assert tier.lookup(k1, ctx) in (LookupResult.HIT, LookupResult.RETRY)
    tier.submit_load(make_job(2, [k1], ctx=ctx))
    eng.polled.append(Completion(2, [True], bytes=64, seconds=0.02, finished_at=2.0))
    tier.get_finished_jobs()
    snapshot = Metrics(
        counters=dict(tier._metrics.counters),
        gauges=dict(tier._metrics.gauges),
        histograms=dict(tier._metrics.histograms),
    )
    flat = snapshot.flatten()
    assert flat["store_jobs_total{result=\"ok\"}"] == 1.0
    assert flat["bytes_total{op=\"put\"}"] == 64.0
    assert flat["bytes_total{op=\"get\"}"] == 64.0
    assert flat["lookup_decisions_total{decision=\"hit\"}"] == 1.0
    assert flat["load_outcome_total{outcome=\"ok\"}"] == 1.0
    assert flat["request_seconds_count{op=\"put\"}"] == 1.0
    assert flat["request_seconds_sum{op=\"put\"}"] > 0.0
    assert any(k.startswith("build_info{") for k in flat)
    stats = tier.get_stats()
    assert stats is not None
    assert stats.counters[(PREFIX + "store_jobs_total", ("ok",))] == 1.0
    assert stats.counters[(PREFIX + "bytes_total", ("put",))] == 64.0
    assert stats.counters[(PREFIX + "bytes_total", ("get",))] == 64.0
    assert stats.counters[(PREFIX + "load_outcome_total", ("ok",))] == 1.0
    assert any(h[0] == PREFIX + "request_seconds" and h[2] == ("put",)
               for h in stats.histograms)
    # Secret reload failure is a registered real emission too.
    bad = tmp_path / "bad.key"
    bad.write_bytes(b"\xff\xfe")
    bad.chmod(0o600)
    secret_metrics = Metrics()
    sf = identity.SecretFile(str(bad), metrics=secret_metrics)
    try:
        assert ("secret_reload_failed_total",
                (("file", str(bad)),)) in secret_metrics.counters
    finally:
        sf.stop()
    secret_out = _Stats()
    _fill_real_stats(secret_out, secret_metrics, None)
    secret_calls = [c for c in secret_out.calls
                    if c[1] == PREFIX + "secret_reload_failed_total"
                    and c[3] == (str(bad),)]
    assert len(secret_calls) == 1
    assert secret_calls[0][0] == "counter" and secret_calls[0][2] >= 1.0
    tier.shutdown()

    defs = build_metric_definitions()
    text = render_prometheus(defs, flat)
    assert text.count("# TYPE ") == len(defs)
    line_map: dict[str, float] = {}
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        metric, value = line.rsplit(" ", 1)
        assert metric not in line_map, f"duplicate sample line: {metric}"
        line_map[metric] = float(value)
    for series in (
        "store_jobs_total{result=\"ok\"}",
        "bytes_total{op=\"put\"}",
        "bytes_total{op=\"get\"}",
        "load_outcome_total{outcome=\"ok\"}",
        "request_seconds_count{op=\"put\"}",
        "request_seconds_sum{op=\"put\"}",
    ):
        assert PREFIX + series in line_map, series
        assert line_map[PREFIX + series] == flat[series]
    assert any(k.startswith(PREFIX + "build_info{") for k in line_map)
    # Populated definitions must not also emit the renderer's zero placeholder.
    assert PREFIX + "store_jobs_total" not in line_map
    assert PREFIX + "bytes_total" not in line_map
