"""CS-02 interim TTL, gamma defaults/clamp and configure kvcat/fp_extras integration."""
from __future__ import annotations

import json
import struct
import sys
from types import SimpleNamespace

import pytest

from kvs3.config import ConfigError, TierConfig
from kvs3.tools import configure as c
from kvs3.tools import lint
from conftest import make_cfg, tier_cfg_dict

CFG8B = {
    "architectures": ["LlamaForCausalLM"], "model_type": "llama",
    "hidden_size": 4096, "num_hidden_layers": 32, "num_attention_heads": 32,
    "num_key_value_heads": 8, "torch_dtype": "bfloat16", "max_position_embeddings": 131072,
}


def _model_dir(tmp_path, name="m"):
    d = tmp_path / name
    d.mkdir(parents=True, exist_ok=True)
    (d / "config.json").write_text(json.dumps(CFG8B))
    header = b"{}"
    (d / "model.safetensors").write_bytes(struct.pack("<Q", len(header)) + header)
    return str(d)


def _cal(tmp_path):
    samples = []
    for L in (2048, 8192, 32768, 65536):
        for _ in range(20):
            samples.append({"length_tokens": L, "ttft_s": 5.05e-5 * L + 4.73e-10 * L * L})
    p = tmp_path / "cal.json"
    p.write_text(json.dumps({
        "schema_version": 1,
        "h2d_bytes_per_s": 2.5e10,
        "write_rate_bytes_s": 1.25e8,
        "t_fixed_s": 0.05,
        "t0_7": {"samples": samples},
    }))
    return str(p)


def _base(creds):
    return {
        "kv_connector": "OffloadingConnector",
        "kv_role": "kv_both",
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {
            "spec_name": "TieringOffloadingSpec",
            "block_size": 64,
            "secondary_tiers": [tier_cfg_dict(creds)],
        },
    }


def test_interim_temp_ttl_s_three_row_sizes():
    assert c.interim_temp_ttl_s(1835008, 996_000_000) == 415
    assert c.interim_temp_ttl_s(16 * 1024 * 1024, 996_000_000) == 3600
    assert c.interim_temp_ttl_s(20 * 1024 * 1024, 996_000_000) == 3600
    with pytest.raises(c.ConfigureError):
        c.interim_temp_ttl_s(0, 1)
    with pytest.raises(c.ConfigureError):
        c.interim_temp_ttl_s(100, float("nan"))


def test_gamma_default_and_clamp_config(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file, read_policy={"gamma": None}
                                         if False else {}))
    # tier_cfg_dict sets gamma=1.2; build a default-only config.
    d = tier_cfg_dict(creds_file)
    d["read_policy"].pop("gamma")
    cfg_default = TierConfig.parse(d)
    assert cfg_default.read_policy.gamma == pytest.approx(0.85)

    d1 = tier_cfg_dict(creds_file, read_policy={"gamma": 1.2, "deadline_beta": 1.0})
    c1 = TierConfig.parse(d1)
    assert c1.read_policy.gamma == pytest.approx(0.95)
    assert any(n.kind == "clamped" and n.path == "read_policy.gamma" for n in c1.notes)
    d2 = tier_cfg_dict(creds_file, read_policy={"gamma": 0.85, "deadline_beta": 0.8})
    c2 = TierConfig.parse(d2)
    assert c2.read_policy.gamma == pytest.approx(0.76)
    assert any(n.path == "read_policy.gamma" for n in c2.notes)
    assert cfg.read_policy.gamma == pytest.approx(0.95)
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, read_policy={"gamma": 0.5}))


def test_configure_gamma_default_clamp_and_fleet_100(tmp_path, creds_file):
    layout = {"tokens_per_chunk": 128, "row_bytes": 16 * 1024 * 1024}
    fit = {"a": 5.05e-5, "b": 4.73e-10, "source": "calibration"}
    cal = {"h2d_bytes_per_s": 2.5e10, "write_rate_bytes_s": 1.25e8,
           "t_fixed_s": 0.05, "samples": None}
    base = {"read_policy": {"deadline_beta": 1.0, "min_load_tokens": 2048,
                            "t_fixed_s": 0.05},
            "write_policy": {"static_rate_bytes_s": 125000000},
            "io": {"max_inflight_puts": 3}}
    ns = SimpleNamespace(h2d_bytes_per_s=None, write_rate_bytes_s=None, gamma=None,
                         ttft_budget_s=None, min_load_tokens=None,
                         min_store_prompt_tokens=None, read_mode="auto", _fleet_size=100)
    pol, _cost, warnings = c.derive_policy(
        layout, fit, calibration=cal, base_tier=base, ns=ns,
        max_context=131072, target_context=32768, link=12e9, fleet=100,
        benchmark_reset=False, tp_size=8, mla_single_copy=False)
    assert pol["gamma"] == pytest.approx(0.85)
    assert pol["max_inflight_puts"] == 1
    assert any(w["code"] == "MAX_INFLIGHT_PUTS_REDUCED" for w in warnings)
    ns_clamp = SimpleNamespace(**{**ns.__dict__, "gamma": 1.2})
    pol2, _, warnings2 = c.derive_policy(
        layout, fit, calibration=cal, base_tier=base, ns=ns_clamp,
        max_context=131072, target_context=32768, link=12e9, fleet=8,
        benchmark_reset=False, tp_size=8, mla_single_copy=False)
    assert pol2["gamma"] == pytest.approx(0.95)
    assert any(w["code"] == "GAMMA_CLAMPED" for w in warnings2)
    assert c.resolve_topology(None, 1, 100, []) == (1, 100)


def test_kvcat_update_preserves_features_and_warns_delete_rate(tmp_path, creds_file):
    base = tmp_path / "kvcat.toml"
    base.write_text(
        "# comment preserved\n"
        "listen = \"127.0.0.1:7070\"\n"
        "s3_bucket = \"old-bucket\"\n"
        "w_avg_bytes_per_s = 996000000\n"
        "link_bytes_per_s = 1\n"
        "\n"
        "[features]\n"
        "snapshot_mode = \"exact\"\n"
    )
    ns = SimpleNamespace(kvcat_base=str(base), kvcat_out=str(tmp_path / "out.toml"))
    result = {"layout": {"row_bytes": 1835008}}
    out_cfg = {"kv_connector_extra_config": {"secondary_tiers": [{
        "type": "RustFSKVTier", "bucket": "kv-new",
        "io": {"link_bytes_per_s": 123456},
    }]}}
    text, warnings = c._plan_kvcat_update(ns, result, out_cfg)
    assert any(w["code"] == "TTL_DELETE_RATE" for w in warnings)
    import tomllib
    parsed = tomllib.loads(text)
    assert parsed["s3_bucket"] == "kv-new"
    assert parsed["temp_ttl_s"] == 415
    assert parsed["temp_grace_s"] == 60
    assert parsed["link_bytes_per_s"] == 123456
    assert parsed["features"] == {"snapshot_mode": "exact"}
    assert "# comment preserved" in text
    assert "listen = \"127.0.0.1:7070\"" in text


def test_configure_generate_kvcat_and_fp_extras(tmp_path, creds_file, capsys):
    m = _model_dir(tmp_path)
    cal = _cal(tmp_path)
    basep = tmp_path / "base.json"
    basep.write_text(json.dumps(_base(creds_file)))
    kvbase = tmp_path / "kvcat-in.toml"
    kvbase.write_text(
        "listen = \"127.0.0.1:7070\"\n"
        "s3_bucket = \"old\"\n"
        "\n[features]\nstate_format = \"v1\"\n"
    )
    kvout = tmp_path / "kvcat-out.toml"
    out = tmp_path / "out.json"
    rc = c.main([
        "generate", "--base", str(basep), "--model-dir", m, "--revision", "r",
        "--quant", "bf16", "--attn-backend", "FLASH_ATTN",
        "--calibration", cal, "--out", str(out), "--force",
        "--kvcat-base", str(kvbase), "--kvcat-out", str(kvout),
    ])
    assert rc == 0
    cfg = json.loads(out.read_text())
    tier = cfg["kv_connector_extra_config"]["secondary_tiers"][0]
    assert tier["features"]["fp_extras"] == {
        "quant": "bf16", "hf_overrides": {}, "attn_backend": "FLASH_ATTN"}
    import tomllib
    kvd = tomllib.loads(kvout.read_text())
    assert kvd["s3_bucket"] == "kv-tier1"
    assert kvd["temp_ttl_s"] == 3600 and kvd["temp_grace_s"] == 60
    assert kvd["features"] == {"state_format": "v1"}
    capsys.readouterr()
    # check validates generated fp_extras.
    rc_check = c.main(["check", "--config", str(out), "--model-dir", m,
                       "--revision", "r", "--quant", "bf16", "--json"])
    assert rc_check == 0
    rep = json.loads(capsys.readouterr().out)
    assert rep["status"] == "ok"
    # explicit --model-fp warns FP_UNVERIFIED; placeholder rejected.
    rep_path = tmp_path / "rep.json"
    out2 = tmp_path / "out2.json"
    rc2 = c.main([
        "generate", "--base", str(basep), "--model-dir", m, "--revision", "r",
        "--quant", "q", "--calibration", cal, "--out", str(out2), "--force",
        "--model-fp", "aaaaaaaaaaaaaaaa", "--report", str(rep_path),
    ])
    assert rc2 == 0
    assert any(w["code"] == "FP_UNVERIFIED"
               for w in json.loads(rep_path.read_text())["warnings"])
    capsys.readouterr()
    rc3 = c.main([
        "generate", "--base", str(basep), "--model-dir", m, "--revision", "r",
        "--quant", "q", "--calibration", cal, "--out", str(tmp_path / "out3.json"),
        "--force", "--model-fp", c.PLACEHOLDER_FP,
    ])
    assert rc3 == 2
    capsys.readouterr()
    # lint/configure placeholder and fp_extras validation integration.
    cfg_bad = json.loads(out.read_text())
    cfg_bad["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"]["model_fp"] = \
        "0123456789abcdef"
    errs = lint.lint_config(cfg_bad, require_credentials_file=False,
                            check_credentials_file=False)
    assert any("placeholder" in e for e in errs)
    val = c.validate_config_for_tool(cfg_bad)
    assert any(e["code"] == "E_PLACEHOLDER_MODEL_FP" for e in val["errors"])
    cfg_bad2 = json.loads(out.read_text())
    cfg_bad2["kv_connector_extra_config"]["secondary_tiers"][0]["features"]["fp_extras"] = {
        "unknown": 1}
    errs2 = lint.lint_config(cfg_bad2, require_credentials_file=False,
                             check_credentials_file=False)
    assert any("fp_extras" in e for e in errs2)
