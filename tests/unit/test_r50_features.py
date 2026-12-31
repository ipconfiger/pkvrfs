"""EN-04 feature container, interlocks, lint and registry checks."""
from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

from kvs3 import features as F
from kvs3.config import PLACEHOLDER_FPS, ConfigError, TierConfig
from kvs3.metrics import build_metric_definitions
from kvs3.tools import lint
from conftest import build_tier, make_cfg, tier_cfg_dict


def test_feature_registry_defaults_and_coercion(creds_file):
    assert F.REGISTRY["read_exec"].default == "v1"
    assert F.REGISTRY["read_exec"].consumer == "both"
    assert F.REGISTRY["fp_verify"].default == "on"
    assert F.REGISTRY["tentative_wait_ms"].default == 300
    assert F.REGISTRY["endpoint_health"].default == "observe"
    notes: list[F.Note] = []
    feats = F.parse_features({
        "get_retries": 99,
        "tentative_wait_ms": -5,
        "fp_verify": "future-value",
        "read_exec": "v2",
        "catalog_urls": ["http://a:1"],
        "fp_extras": {"quant": "bf16", "hf_overrides": {"x": 1}, "attn_backend": "FLASH_ATTN"},
        "raed_exec": True,
    }, notes)
    assert feats.get_retries == 3
    assert feats.tentative_wait_ms == 0
    assert feats.fp_verify == "on"
    assert feats.read_exec == "v2"
    assert feats.catalog_urls == ["http://a:1"]
    assert feats.fp_extras == {"quant": "bf16", "hf_overrides": {"x": 1}, "attn_backend": "FLASH_ATTN"}
    kinds = [(n.kind, n.path) for n in notes]
    assert ("clamped", "features.get_retries") in kinds
    assert ("clamped", "features.tentative_wait_ms") in kinds
    assert ("clamped", "features.fp_verify") in kinds
    assert ("unknown", "features.raed_exec") in kinds
    assert any("read_exec" in n.detail for n in notes if n.kind == "unknown")
    # Type mismatches are errors.
    for bad in [
        {"read_stop": 1},
        {"read_exec": 2},
        {"get_retries": True},
        {"catalog_urls": "x"},
        {"catalog_urls": [1]},
        {"fp_extras": []},
        {"fp_extras": {"quant": 1}},
        {"fp_extras": {"unknown": "x"}},
        {"weights_dir": 5},
    ]:
        with pytest.raises(ConfigError):
            F.parse_features(bad, [])
    with pytest.raises(ConfigError):
        F.parse_features([], [])
    assert F.parse_features(None, []).read_exec == "v1"


def test_feature_dependencies_and_to_json(creds_file, monkeypatch):
    notes: list[F.Note] = []
    feats = F.parse_features({
        "read_exec": "v2", "read_stop": True, "admission_bw": "v2",
        "seg2_read": True, "seg2_write": True, "rdma": "on",
    }, notes)
    resolved = F.evaluate_dependencies(feats, notes, rdma_mode="rdma", segment_max_chunks=2)
    assert resolved.read_exec == "v1"
    assert resolved.read_stop is False
    assert resolved.admission_bw == "v1"
    assert resolved.seg2_read is False
    assert resolved.seg2_write is False
    assert resolved.rdma == "off"
    assert any(n.path == "features.read_exec" and n.kind == "clamped" for n in notes)

    notes2: list[F.Note] = []
    feats2 = F.parse_features({"read_exec": "v2", "read_stop": True, "admission_bw": "v2"},
                              notes2)
    resolved2 = F.evaluate_dependencies(feats2, notes2)
    assert resolved2.read_exec == "v2"
    assert resolved2.read_stop is True
    assert resolved2.admission_bw == "v2"
    with pytest.raises(ConfigError):
        F.evaluate_dependencies(F.parse_features({"mac_v2": "write"}, []), [], has_mac_key=False)

    # to_json emits only engine/both keys with resolved values.
    d = tier_cfg_dict(creds_file, features={
        "read_exec": "v2", "read_stop": True, "admission_bw": "v2",
        "get_retries": 9, "segment_v1_unsafe": True,
    }, io={"segment_max_chunks": 2})
    cfg = TierConfig.parse(d)
    data = json.loads(cfg.to_json())
    feats_json = data["features"]
    assert feats_json["read_exec"] == "v1"  # downgraded by dependency
    assert feats_json["read_stop"] is False
    assert feats_json["admission_bw"] == "v1"
    assert feats_json["get_retries"] == 3
    assert "fp_verify" not in feats_json  # tier-side only
    assert "segment_v1_unsafe" not in feats_json
    assert "weights_dir" not in feats_json
    assert any(n.path == "features.read_exec" for n in cfg.notes)


def test_four_interlock_rules_and_env_override(creds_file, monkeypatch):
    monkeypatch.delenv("KVS3_TRANSPORT_MODE", raising=False)
    # 1. segment_max_chunks >= 2
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(tier_cfg_dict(creds_file, io={"segment_max_chunks": 2}))
    assert "segment_v1_unsafe" in str(ei.value)
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, io={"segment_max_chunks": 2},
                                       features={"rdma_unsafe": True}))
    TierConfig.parse(tier_cfg_dict(creds_file, io={"segment_max_chunks": 2},
                                   features={"segment_v1_unsafe": True}))
    # 2. effective rdma.mode != http (config and env override)
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(tier_cfg_dict(creds_file, rdma={"mode": "rdma"}))
    assert "rdma_unsafe" in str(ei.value)
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, rdma={"mode": "rdma"},
                                       features={"prefetch_unsafe": True}))
    TierConfig.parse(tier_cfg_dict(creds_file, rdma={"mode": "rdma"},
                                   features={"rdma_unsafe": True}))
    monkeypatch.setenv("KVS3_TRANSPORT_MODE", "rdma")
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(tier_cfg_dict(creds_file, rdma={"mode": "http"}))
    assert "rdma_unsafe" in str(ei.value)
    TierConfig.parse(tier_cfg_dict(creds_file, rdma={"mode": "http"},
                                   features={"rdma_unsafe": True}))
    monkeypatch.delenv("KVS3_TRANSPORT_MODE", raising=False)
    # 3. prefetch_window > 0 is rejected (DP-17 removed scratch prefetch)
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(tier_cfg_dict(creds_file, read_policy={"prefetch_window": 2}))
    assert "removed" in str(ei.value)
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, read_policy={"prefetch_window": 2},
                                       features={"prefetch_unsafe": True}))
    # 4. fenced without weights_version_file
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(tier_cfg_dict(creds_file, namespace={"weights_epoch": "fenced"}))
    assert "fenced_unversioned_unsafe" in str(ei.value)
    TierConfig.parse(tier_cfg_dict(creds_file, namespace={"weights_epoch": "fenced"},
                                   features={"fenced_unversioned_unsafe": True}))
    TierConfig.parse(tier_cfg_dict(
        creds_file, namespace={"weights_epoch": "fenced",
                               "weights_version_file": "/run/kvs3/weights-version"}))


def test_finite_checks_write_burst_and_placeholder(creds_file):
    for section, key, val in [
        ("read_policy", "gamma", float("nan")),
        ("read_policy", "gamma", float("inf")),
        ("read_policy", "prefill_cost", {"a_s_per_tok": 0.0, "b_s_per_tok2": float("inf")}),
        ("breaker", "error_rate", float("nan")),
    ]:
        d = tier_cfg_dict(creds_file)
        d[section][key] = val
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(d)
        assert key.split("_")[0] in str(ei.value) or key in str(ei.value)
    cfg = TierConfig.parse(tier_cfg_dict(creds_file, write_policy={"write_burst_bytes": 123}))
    assert cfg.write_policy.write_burst_bytes == 123
    assert json.loads(cfg.to_json())["write_policy"]["write_burst_bytes"] == 123
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, write_policy={"write_burst_bytes": -1}))
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, write_policy={"write_burst_bytes": True}))
    for fp in list(PLACEHOLDER_FPS) + ["REPLACE_WITH_KVS3_FINGERPRINT"]:
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(tier_cfg_dict(creds_file, namespace={"model_fp": fp}))
        assert "model_fp" in str(ei.value)


def test_lint_feature_warnings_and_strict(tmp_path, creds_file, monkeypatch, capsys):
    cfg = {
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {"secondary_tiers": [
            tier_cfg_dict(creds_file, features={"raed_exec": True}),
        ]},
    }
    warnings: list[str] = []
    assert lint.lint_config(cfg, warnings=warnings) == []
    assert any("raed_exec" in w and "read_exec" in w for w in warnings)
    errs = lint.lint_config(cfg, strict_features=True)
    assert any("raed_exec" in e for e in errs)
    p = tmp_path / "cfg.json"
    p.write_text(json.dumps(cfg))
    monkeypatch.setattr(sys, "argv", ["kvs3-lint", "--config", str(p)])
    with pytest.raises(SystemExit) as ei:
        import runpy
        runpy.run_module("kvs3.tools.lint", run_name="__main__")
    assert ei.value.code == 0
    captured = capsys.readouterr()
    assert "warning:" in captured.err and "read_exec" in captured.err
    monkeypatch.setattr(sys, "argv", ["kvs3-lint", "--config", str(p), "--strict-features"])
    with pytest.raises(SystemExit) as ei:
        runpy.run_module("kvs3.tools.lint", run_name="__main__")
    assert ei.value.code == 1
    capsys.readouterr()


def test_tier_converts_notes_metrics_and_unsafe_warning(monkeypatch, creds_file, caplog):
    import logging
    caplog.set_level(logging.INFO, logger="kvs3.tier")
    tier, _eng, _ = build_tier(
        monkeypatch, creds_file,
        cfg_overrides={
            "features": {"raed_exec": True, "rdma_unsafe": True},
            "read_policy": {"gamma": 1.2, "deadline_beta": 1.0},
        },
    )
    counters = tier._metrics.counters
    assert counters[("config_unknown_total", ())] == 1.0
    assert counters[("config_clamped_total", ())] >= 1.0
    text = caplog.text
    assert "event=config_note" in text and "features.raed_exec" in text
    assert "event=unsafe_feature_enabled feature=rdma_unsafe" in text
    names = {d.name for d in build_metric_definitions()}
    assert {"config_unknown_total", "config_clamped_total", "load_outcome_total",
            "weights_state"} <= names


def test_features_markdown_cli(capsys):
    import runpy
    import sys
    monkeypatch_argv = ["python -m kvs3.features", "--markdown"]
    old = sys.argv
    try:
        sys.argv = monkeypatch_argv
        with pytest.raises(SystemExit) as ei:
            runpy.run_module("kvs3.features", run_name="__main__")
        assert ei.value.code == 0
    finally:
        sys.argv = old
    out = capsys.readouterr().out
    assert "| 键 |" in out and "`read_exec`" in out


def test_check_features_docs_matches_real_config_reference(tmp_path):
    import importlib.util
    root = Path(__file__).resolve().parents[2]
    spec = importlib.util.spec_from_file_location(
        "check_features_real", root / "ci" / "check_features.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    real_docs = root / "docs" / "config-reference.md"
    assert mod.check_docs(real_docs) == []
    # A tampered copy of the real reference is detected.
    text = real_docs.read_text(encoding="utf-8")
    tampered = tmp_path / "config-reference.md"
    tampered.write_text(text.replace("| `read_exec`", "| `read_exec_bogus`", 1),
                        encoding="utf-8")
    assert mod.check_docs(tampered)


def test_check_features_registry_docs_tamper(tmp_path):
    import importlib.util
    root = Path(__file__).resolve().parents[2]
    spec = importlib.util.spec_from_file_location("check_features", root / "ci" / "check_features.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    reg_path = root / "ci" / "features.toml"
    data = mod.load_registry(reg_path)
    assert mod.check_registry(data) == []
    assert mod.check_lifecycle(data) == []
    docs = tmp_path / "docs.md"
    docs.write_text("intro\n<!-- BEGIN FEATURES -->\n" + F.markdown() +
                    "<!-- END FEATURES -->\nend\n")
    assert mod.check_docs(docs) == []
    # docs tamper
    docs.write_text(docs.read_text().replace("| `read_exec`", "| `read_exec2`"))
    assert mod.check_docs(docs)
    # registry rename, default tamper, expiry
    bad = json.loads(json.dumps(data))
    bad["feature"][0]["name"] = "renamed_feature"
    assert mod.check_registry(bad)
    bad = json.loads(json.dumps(data))
    bad["feature"][0]["default"] = True
    assert mod.check_registry(bad)
    bad = json.loads(json.dumps(data))
    bad["feature"][0]["remove_in"] = "R5.0"
    assert mod.check_lifecycle(bad)
    bad = json.loads(json.dumps(data))
    bad["feature"][0]["flip"] = "R5.0"
    assert mod.check_lifecycle(bad)
    # temp registry in TOML file + CLI returns 1 on tamper
    reg = tmp_path / "features.toml"
    import tomllib
    reg.write_text(reg_path.read_text().replace('name = "segment_v1_unsafe"',
                                                'name = "segment_v1_unsafex"'))
    assert mod.main(["--registry", str(reg), "--docs", str(docs)]) == 1
