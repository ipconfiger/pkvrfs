import json
import math
import os
import runpy
import struct
import sys
from types import SimpleNamespace

import pytest

from conftest import tier_cfg_dict
from kvs3.config import ConfigError, TierConfig
from kvs3.tools import configure as c
from kvs3.tools import lint


QWEN15 = {
    "architectures": ["Qwen2ForCausalLM"], "model_type": "qwen2",
    "hidden_size": 1536, "num_hidden_layers": 28, "num_attention_heads": 12,
    "num_key_value_heads": 2, "torch_dtype": "bfloat16", "max_position_embeddings": 131072,
}
CFG8B = {
    "architectures": ["LlamaForCausalLM"], "model_type": "llama",
    "hidden_size": 4096, "num_hidden_layers": 32, "num_attention_heads": 32,
    "num_key_value_heads": 8, "torch_dtype": "bfloat16", "max_position_embeddings": 131072,
}
CFG32B = {
    "architectures": ["Qwen3ForCausalLM"], "model_type": "qwen3",
    "hidden_size": 5120, "num_hidden_layers": 64, "num_attention_heads": 64,
    "num_key_value_heads": 8, "head_dim": 128, "torch_dtype": "bfloat16", "max_position_embeddings": 131072,
}
CFG70B = {
    "architectures": ["LlamaForCausalLM"], "model_type": "llama",
    "hidden_size": 8192, "num_hidden_layers": 80, "num_attention_heads": 64,
    "num_key_value_heads": 8, "torch_dtype": "bfloat16", "max_position_embeddings": 131072,
}
DSV3 = {
    "architectures": ["DeepseekV3ForCausalLM"], "model_type": "deepseek_v3",
    "num_hidden_layers": 61, "kv_lora_rank": 512, "qk_rope_head_dim": 64,
    "torch_dtype": "bfloat16", "max_position_embeddings": 131072,
}


def wj(path, obj):
    path.write_text(json.dumps(obj), encoding="utf-8")
    return str(path)


def mkd(tmp_path, cfg, name="m", weights=True):
    d = tmp_path / name
    d.mkdir(parents=True, exist_ok=True)
    (d / "config.json").write_text(json.dumps(cfg), encoding="utf-8")
    if weights:
        (d / "model.safetensors").write_bytes(struct.pack("<Q", 2) + b"{}")
    return str(d)


def base_cfg(creds, **tier_overrides):
    tier = tier_cfg_dict(creds, **tier_overrides)
    return {
        "kv_connector": "OffloadingConnector",
        "kv_role": "kv_both",
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {
            "spec_name": "TieringOffloadingSpec",
            "cpu_bytes_to_use": 536870912,
            "block_size": 64,
            "eviction_policy": "arc",
            "offload_prompt_only": True,
            "sync_load_budget_bytes": 134217728,
            "canonical_layout": False,
            "secondary_tiers": [tier],
        },
    }


def calib_dict(a=5.05e-5, b=4.73e-10, counts=(20, 20, 20, 20), lengths=(2048, 8192, 32768, 65536),
               with_controls=True, custom=None):
    samples = []
    if custom is not None:
        samples = custom
    else:
        for L, n in zip(lengths, counts):
            val = a * L + b * L * L
            samples.extend({"length_tokens": L, "ttft_s": val} for _ in range(n))
    out = {"schema_version": 1, "t0_7": {"samples": samples}}
    if with_controls:
        out.update({"h2d_bytes_per_s": 2.5e10, "write_rate_bytes_s": 1.25e8, "t_fixed_s": 0.05})
    return out


def run_cli(capsys, *argv):
    rc = c.main(list(argv))
    out, err = capsys.readouterr()
    return rc, out, err


# ---------------------------------------------------------------------------
# Base helpers
# ---------------------------------------------------------------------------
def test_number_int_helpers():
    assert c._number(1, "x") == 1.0
    assert c._number(1.5, "x", strictly_positive=True) == 1.5
    assert c._number(0, "x", minimum=0.0) == 0.0
    for bad, kwargs in [(True, {}), ("x", {}), (float("nan"), {}), (float("inf"), {}), (0, {"strictly_positive": True}), (-1, {"minimum": 0.0})]:
        with pytest.raises(c.ConfigureError):
            c._number(bad, "x", **kwargs)
    assert c._positive_int(2, "x") == 2
    assert c._nonneg_int(0, "x") == 0
    for bad in (True, "2", 0, -1, 1.5):
        with pytest.raises(c.ConfigureError):
            c._positive_int(bad, "x")
    for bad in (True, "0", -1, 1.0):
        with pytest.raises(c.ConfigureError):
            c._nonneg_int(bad, "x")


def test_load_and_atomic_io(tmp_path, monkeypatch):
    with pytest.raises(c.ConfigureError):
        c.load_json_file(str(tmp_path / "missing.json"))
    bad = tmp_path / "bad.json"
    bad.write_text("{", encoding="utf-8")
    with pytest.raises(c.ConfigureError):
        c.load_json_file(str(bad))
    assert c.load_json_file(wj(tmp_path / "ok.json", {"a": 1})) == {"a": 1}
    with pytest.raises(c.ConfigureError):
        c.read_text_file(str(tmp_path / "missing.txt"))
    txt = tmp_path / "t.txt"
    txt.write_text("hi", encoding="utf-8")
    assert c.read_text_file(str(txt)) == "hi"
    with pytest.raises(c.ConfigureError):
        c.atomic_write_text(str(tmp_path / "nodir" / "x"), "x")
    dest = tmp_path / "out.txt"
    c.atomic_write_text(str(dest), "hello")
    assert dest.read_text() == "hello"

    def boom(*a, **k):
        raise OSError("mk failed")
    monkeypatch.setattr(c.tempfile, "mkstemp", boom)
    with pytest.raises(c.ConfigureError):
        c.atomic_write_text(str(dest), "hello")
    monkeypatch.undo()

    def bad_replace(*a, **k):
        raise OSError("replace failed")
    monkeypatch.setattr(c.os, "replace", bad_replace)
    with pytest.raises(c.ConfigureError):
        c.atomic_write_text(str(dest), "hello")
    # cleanup unlink exception branch
    def bad_unlink(*a, **k):
        raise OSError("unlink failed")
    monkeypatch.setattr(c.os, "unlink", bad_unlink)
    with pytest.raises(c.ConfigureError):
        c.atomic_write_text(str(dest), "hello")


# ---------------------------------------------------------------------------
# Model introspection
# ---------------------------------------------------------------------------
def test_model_config_and_weight_evidence(tmp_path):
    d = mkd(tmp_path, QWEN15, weights=False)
    assert c.load_model_config(d)["model_type"] == "qwen2"
    assert c.has_weight_evidence(d) is False
    (tmp_path / "m" / "model.safetensors").write_bytes(struct.pack("<Q", 2) + b"{}")
    assert c.has_weight_evidence(d) is True
    d2 = mkd(tmp_path, QWEN15, name="m2", weights=False)
    (tmp_path / "m2" / "model.safetensors.index.json").write_text("{}")
    assert c.has_weight_evidence(d2) is True
    bad = tmp_path / "badcfg"
    bad.mkdir()
    (bad / "config.json").write_text("[]")
    with pytest.raises(c.ConfigureError):
        c.load_model_config(str(bad))


def test_dtype_and_b_tok_derivations():
    assert c._dtype_bytes(QWEN15, "fp8") == 1
    assert c._dtype_bytes(QWEN15, "int8") == 1
    assert c._dtype_bytes(QWEN15, "auto") == 2
    assert c._dtype_bytes({"torch_dtype": "torch.float32"}, "auto") == 4
    assert c._dtype_bytes({"dtype": "float64"}, "auto") == 8
    with pytest.raises(c.ConfigureError):
        c._dtype_bytes(QWEN15, "weird")
    with pytest.raises(c.ConfigureError):
        c._dtype_bytes({}, "auto")
    with pytest.raises(c.ConfigureError):
        c._dtype_bytes({"torch_dtype": "mystery"}, "auto")

    assert c.derive_b_tok(QWEN15)["b_tok_bytes"] == 28672
    assert c.derive_b_tok(CFG8B)["b_tok_bytes"] == 131072
    assert c.derive_b_tok(CFG32B)["b_tok_bytes"] == 262144
    assert c.derive_b_tok(CFG70B)["b_tok_bytes"] == 327680
    assert c.derive_b_tok(DSV3)["b_tok_bytes"] == 70272
    assert c.derive_b_tok(QWEN15, b_tok_override=123)["source"] == "override"
    with pytest.raises(c.ConfigureError):
        c.derive_b_tok(QWEN15, b_tok_override=0)
    # quantization warning
    q = dict(QWEN15, quantization_config={"quant_method": "x"})
    assert any(w["code"] == "WEIGHT_QUANTIZATION_IGNORED_FOR_KV" for w in c.derive_b_tok(q)["warnings"])
    # missing kv_heads defaults to heads
    nh = dict(QWEN15)
    nh.pop("num_key_value_heads")
    nh["head_dim"] = 128
    assert c.derive_b_tok(nh)["b_tok_bytes"] == 28672 * 6
    # explicit head_dim
    hd = dict(QWEN15, head_dim=64)
    assert c.derive_b_tok(hd)["b_tok_bytes"] == 28672 // 2
    # unsupported / malformed
    for cfg in (
        dict(QWEN15, use_sliding_window=True),
        dict(QWEN15, layer_types=["full_attention", "sliding_attention"]),
        dict(QWEN15, model_type="mamba"),
        dict(QWEN15, architectures=["MambaForCausalLM"]),
        dict(QWEN15, model_type="ssm"),
    ):
        with pytest.raises(c.ConfigureError):
            c.derive_b_tok(cfg)
    assert c.derive_b_tok(dict(QWEN15, architectures="notalist"))["arch"] == "qwen2"
    bad_div = dict(QWEN15, hidden_size=1537)
    with pytest.raises(c.ConfigureError):
        c.derive_b_tok(bad_div)
    with pytest.raises(c.ConfigureError):
        c.derive_b_tok({"num_hidden_layers": 2, "kv_lora_rank": 512, "torch_dtype": "bfloat16"})
    with pytest.raises(c.ConfigureError):
        c.derive_b_tok({"num_hidden_layers": 2, "qk_rope_head_dim": 64, "torch_dtype": "bfloat16"})
    # arch fallback when architectures absent
    noarch = dict(QWEN15)
    noarch.pop("architectures")
    assert c.derive_b_tok(noarch)["arch"] == "qwen2"
    noarch.pop("model_type")
    assert c.derive_b_tok(noarch)["arch"] == "unknown"
    assert c.model_max_context(QWEN15) == 131072
    assert c.model_max_context({}) is None
    assert c.model_max_context({"max_position_embeddings": True}) is None


def test_runtime_log_parser():
    txt = ("Registering full CPU offload region rank=0 (row=1835008, slot=1835008 bytes)\n"
           "tokens_per_chunk: 64\ntp_size=2\nmla_single_copy=false\n")
    out = c.parse_runtime_log(txt)
    assert out["row_bytes"] == 1835008
    assert out["tokens_per_chunk"] == 64
    assert out["tp_size"] == 2
    assert out["mla_single_copy"] is False
    assert out["warnings"] == []
    out2 = c.parse_runtime_log("tokens_per_hash=32\nblocks_per_chunk=2\n")
    assert out2["tokens_per_chunk"] == 64
    assert any(w["code"] == "RUNTIME_ROW_MISSING" for w in out2["warnings"])
    out3 = c.parse_runtime_log("tokens_per_hash=32\n")
    assert out3["tokens_per_chunk"] == 32
    out4 = c.parse_runtime_log("no matches")
    assert any(w["code"] == "RUNTIME_TCP_MISSING" for w in out4["warnings"])
    assert any(w["code"] == "RUNTIME_ROW_MISSING" for w in out4["warnings"])
    # conflicting values
    with pytest.raises(c.ConfigureError):
        c.parse_runtime_log("tokens_per_chunk=64\ntokens_per_chunk=128\n")
    # same duplicate is fine
    assert c.parse_runtime_log("tokens_per_chunk=64\ntokens_per_chunk=64\n")["tokens_per_chunk"] == 64
    # zero/malformed
    with pytest.raises(c.ConfigureError):
        c.parse_runtime_log("tokens_per_chunk=0\n")
    with pytest.raises(c.ConfigureError):
        c.parse_runtime_log("Registering full CPU offload region rank=0 (row=0, slot=0 bytes)\n")
    with pytest.raises(c.ConfigureError):
        c.parse_runtime_log("tokens_per_hash=0\n")
    with pytest.raises(c.ConfigureError):
        c.parse_runtime_log("tokens_per_hash=8\nblocks_per_chunk=0\n")
    with pytest.raises(c.ConfigureError):
        c.parse_runtime_log("tp_size=0\n")
    assert c.parse_runtime_log("Registering full CPU offload region rank=0 (row=1, slot=x bytes)\n")["row_bytes"] is None
    assert c.parse_runtime_log("mla_single_copy=true\n")["mla_single_copy"] is True
    assert c.parse_runtime_log("kv lcm block sizes 576\n")["gpu_block_size"] == 576
    assert c.parse_runtime_log("kv lcm block sizes 576\nkv lcm block sizes 576\n")["gpu_block_size"] == 576
    with pytest.raises(c.ConfigureError):
        c.parse_runtime_log("kv lcm block sizes 0\n")
    with pytest.raises(c.ConfigureError):
        c.parse_runtime_log("kv lcm block sizes 576\nkv lcm block sizes 1152\n")


# ---------------------------------------------------------------------------
# Calibration / fit
# ---------------------------------------------------------------------------
def test_calibration_file_parsing(tmp_path):
    p = tmp_path / "cal.json"
    wj(p, {"schema_version": 1, "h2d_bytes_per_s": 2e10, "write_rate_bytes_s": 1e8,
           "t_fixed_s": 0.01, "t0_7": {"samples": [{"length_tokens": 2048, "ttft_s": 0.2}]}})
    out = c.parse_calibration_file(str(p))
    assert out["h2d_bytes_per_s"] == 2e10 and out["samples"] == [(2048, 0.2)]
    wj(p, {"schema_version": 1})
    out = c.parse_calibration_file(str(p))
    assert out["samples"] is None and out["h2d_bytes_per_s"] is None
    for obj in ([], {"schema_version": 2}, {"schema_version": 1, "t0_7": []},
                {"schema_version": 1, "t0_7": {"samples": {}}},
                {"schema_version": 1, "t0_7": {"samples": [1]}}):
        wj(p, obj)
        with pytest.raises(c.ConfigureError):
            c.parse_calibration_file(str(p))


def test_fit_prefill_cost_and_prefill_arg():
    cal = {"samples": c.parse_calibration_file(wj(__import__("pathlib").Path("/tmp/_unused.json"), {})) and None} if False else None
    # exact quadratic fit
    a0, b0 = 5.05e-5, 4.73e-10
    samples = []
    for L in (2048, 8192, 32768, 65536):
        samples.extend((L, a0 * L + b0 * L * L) for _ in range(20))
    fit = c.fit_prefill_cost({"samples": samples})
    assert fit["source"] == "calibration" and fit["r2"] >= 0.95
    assert math.isclose(fit["a"], a0, rel_tol=1e-9) and math.isclose(fit["b"], b0, rel_tol=1e-9)
    # 3 lengths sparse warning
    fit3 = c.fit_prefill_cost({"samples": [s for s in samples if s[0] != 65536]})
    assert any(w["code"] == "FIT_SPARSE_LENGTHS" for w in fit3["warnings"])
    # low samples: strict error vs allow
    low = {"samples": [(L, a0 * L + b0 * L * L) for L in (2048, 8192, 32768)]}
    with pytest.raises(c.ConfigureError):
        c.fit_prefill_cost(low)
    fitl = c.fit_prefill_cost(low, allow_low_samples=True)
    assert fitl["low_samples"] is True and any(w["code"] == "LOW_SAMPLE_COUNT" for w in fitl["warnings"])
    with pytest.raises(c.ConfigureError):
        c.fit_prefill_cost({"samples": []})
    with pytest.raises(c.ConfigureError):
        c.fit_prefill_cost({"samples": [(2048, 1.0), (4096, 2.0)]})
    # constant zero ttft -> r2=1.0 branch, zero coefficients
    const = {"samples": [(L, 0.0) for L in (2048, 8192, 32768) for _ in range(20)]}
    fc = c.fit_prefill_cost(const)
    assert fc["r2"] == 1.0
    # noisy/non-quadratic with positive coefficients but R2 < 0.95
    noisy = {"samples": [(2048, 0.1)] * 20 + [(8192, 0.1)] * 20 + [(32768, 0.1)] * 20 + [(65536, 0.4)] * 20}
    with pytest.raises(c.ConfigureError):
        c.fit_prefill_cost(noisy)
    # negative coefficient
    neg = {"samples": [(2048, 1.0)] * 20 + [(8192, 0.0)] * 20 + [(32768, 0.0)] * 20}
    with pytest.raises(c.ConfigureError):
        c.fit_prefill_cost(neg)

    assert c.parse_prefill_cost_arg("1e-5,1e-10")["source"] == "cli"
    with pytest.raises(c.ConfigureError):
        c.parse_prefill_cost_arg("1,2,3")
    with pytest.raises(c.ConfigureError):
        c.parse_prefill_cost_arg("x,2")
    with pytest.raises(c.ConfigureError):
        c.parse_prefill_cost_arg("-1,2")
    with pytest.raises(c.ConfigureError):
        c.parse_prefill_cost_arg("1,-2")


# ---------------------------------------------------------------------------
# Layout / cost / topology / policy
# ---------------------------------------------------------------------------
def test_choose_block_size_and_resolve_layout():
    for b, tpc, row in [(131072, 128, 16777216), (262144, 64, 16777216), (327680, 64, 20971520), (70272, 256, 17989632)]:
        got, got_row, warn = c.choose_block_size(b)
        assert (got, got_row, warn) == (tpc, row, False)
    got, row, warn = c.choose_block_size(28672)
    assert got == 512 and row == 14680064 and warn is True
    with pytest.raises(c.ConfigureError):
        c.choose_block_size(1000, 4)

    b = 28672
    l = c.resolve_layout(b, None, None, "gqa_formula")
    assert l["tokens_per_chunk"] == 512 and l["tpc_source"] == "derived"
    assert any(w["code"] == "ROW_TARGET_UNREACHABLE" for w in l["warnings"])
    assert not any(w["code"] == "ROW_SIZE_OUTSIDE_TARGET" for w in l["warnings"])
    # explicit CLI tpc and row outside target
    l2 = c.resolve_layout(131072, None, 8, "gqa_formula")
    assert l2["tokens_per_chunk"] == 8 and l2["tpc_source"] == "cli"
    assert any(w["code"] == "ROW_SIZE_OUTSIDE_TARGET" for w in l2["warnings"])
    # runtime tpc, runtime row matching, cli mismatch warning
    rt = {"tokens_per_chunk": 64, "row_bytes": 1835008, "tp_size": None, "mla_single_copy": None, "warnings": []}
    l3 = c.resolve_layout(28672, rt, 32, "gqa_formula")
    assert l3["runtime_checked"] is True and l3["b_tok_source"] == "gqa_formula"
    assert any(w["code"] == "CLI_TCP_OVERRIDDEN" for w in l3["warnings"])
    # runtime row mismatch overrides b_tok
    rt2 = dict(rt, row_bytes=1835008, tokens_per_chunk=128)
    l4 = c.resolve_layout(10000, rt2, None, "gqa_formula")
    assert l4["b_tok_bytes"] == 1835008 // 128 and l4["b_tok_source"] == "runtime"
    assert any(w["code"] == "RUNTIME_ROW_MISMATCH" for w in l4["warnings"])
    # runtime row without tpc, mismatch warning
    rt3 = {"tokens_per_chunk": None, "row_bytes": 123456, "tp_size": None, "mla_single_copy": None, "warnings": []}
    l5 = c.resolve_layout(131072, rt3, None, "gqa_formula")
    assert any(w["code"] == "RUNTIME_ROW_MISMATCH_TCP_UNKNOWN" for w in l5["warnings"])
    # runtime row without tpc, matching no mismatch
    rt4 = {"tokens_per_chunk": None, "row_bytes": 131072 * 128, "tp_size": None, "mla_single_copy": None, "warnings": []}
    l6 = c.resolve_layout(131072, rt4, None, "gqa_formula")
    assert not any(w["code"] == "RUNTIME_ROW_MISMATCH_TCP_UNKNOWN" for w in l6["warnings"])
    # divisibility error
    rt5 = {"tokens_per_chunk": 64, "row_bytes": 1835009, "tp_size": None, "mla_single_copy": None, "warnings": []}
    with pytest.raises(c.ConfigureError):
        c.resolve_layout(28672, rt5, None, "gqa_formula")
    with pytest.raises(c.ConfigureError):
        c.resolve_layout(131072, None, 0, "gqa_formula")
    with pytest.raises(c.ConfigureError):
        c.resolve_layout(131072, dict(rt, tokens_per_chunk=0), None, "gqa_formula")
    assert c._round_up_multiple(0, 64) == 0
    assert c._round_up_multiple(128, 64) == 128
    assert c._round_up_multiple(65, 64) == 128
    # Hybrid: chunk must be a multiple of the runtime GPU block size.
    got, row, warn = c.choose_block_size(20480, 4096, 576)
    assert (got, row, warn) == (1152, 23592960, True)
    got, row, warn = c.choose_block_size(20480, 1000, 1152)
    assert (got, row, warn) == (1152, 23592960, True)
    with pytest.raises(c.ConfigureError):
        c.choose_block_size(20480, 4096, 0)
    # Runtime block size aligns derived chunk and validates runtime row.
    rt_hy = {"tokens_per_chunk": None, "row_bytes": 12288 * 1728, "tp_size": None,
             "mla_single_copy": None, "gpu_block_size": 576, "warnings": []}
    lh = c.resolve_layout(12288, rt_hy, None, "gqa_formula", max_tokens_per_chunk=4096, hybrid=True)
    assert lh["tokens_per_chunk"] == 1728 and lh["runtime_checked"] is True
    assert not any(w["code"] == "HYBRID_BLOCK_ALIGNMENT_UNVERIFIED" for w in lh["warnings"])
    with pytest.raises(c.ConfigureError):
        c.resolve_layout(12288, rt_hy, 1024, "gqa_formula", max_tokens_per_chunk=4096, hybrid=True)
    # Hybrid without runtime block size warns because alignment is runtime-derived.
    lhn = c.resolve_layout(12288, None, None, "gqa_formula", max_tokens_per_chunk=4096, hybrid=True)
    assert any(w["code"] == "HYBRID_BLOCK_ALIGNMENT_UNVERIFIED" for w in lhn["warnings"])
    # Runtime row matching a derived non-hybrid chunk is marked checked.
    rt_match = {"tokens_per_chunk": None, "row_bytes": 131072 * 128, "tp_size": None,
                "mla_single_copy": None, "gpu_block_size": None, "warnings": []}
    lm = c.resolve_layout(131072, rt_match, None, "gqa_formula")
    assert lm["runtime_checked"] is True


def test_compute_cost_plan_branches():
    layout8 = {"tokens_per_chunk": 128, "row_bytes": 16777216}
    fit = {"a": 5.05e-5, "b": 4.73e-10}
    co = c.compute_cost_plan(layout8, fit, gamma=1.2, ttft_budget_s=10, h2d=25e9, t_fixed_s=0.05,
                             link_bytes_per_s=12_000_000_000, fleet_size=8, max_context=131072, target_context=32768,
                             tp_size=8, mla_single_copy=False)
    assert co["recommendation"] == "throughput"
    co2 = c.compute_cost_plan(layout8, fit, gamma=1.2, ttft_budget_s=10, h2d=25e9, t_fixed_s=0.05,
                              link_bytes_per_s=30e9, fleet_size=1, max_context=131072, target_context=32768,
                              tp_size=1, mla_single_copy=False)
    assert co2["recommendation"] == "ttft"
    co3 = c.compute_cost_plan(layout8, fit, gamma=1.2, ttft_budget_s=0.1, h2d=25e9, t_fixed_s=0.05,
                              link_bytes_per_s=12_000_000_000, fleet_size=8, max_context=131072, target_context=32768,
                              tp_size=8, mla_single_copy=False)
    assert co3["recommendation"] == "none"
    co4 = c.compute_cost_plan(layout8, None, gamma=1.2, ttft_budget_s=10, h2d=25e9, t_fixed_s=0.05,
                              link_bytes_per_s=12_000_000_000, fleet_size=8, max_context=131072, target_context=32768,
                              tp_size=8, mla_single_copy=True)
    assert co4["recommendation"] == "unknown" and co4["tp_eff"] == 1
    # target shorter than chunk -> size 0, b* None
    tiny_layout = {"tokens_per_chunk": 64, "row_bytes": 1000}
    co5 = c.compute_cost_plan(tiny_layout, fit, gamma=1.2, ttft_budget_s=10, h2d=25e9, t_fixed_s=0.05,
                              link_bytes_per_s=12_000_000_000, fleet_size=1, max_context=32, target_context=16,
                              tp_size=1, mla_single_copy=False)
    assert co5["target"]["bytes"] == 0 and co5["target"]["b_star_faster"] is None
    # denominator <= 0
    co6 = c.compute_cost_plan(layout8, {"a": 1e-9, "b": 0.0}, gamma=1.2, ttft_budget_s=10, h2d=1e9,
                              t_fixed_s=0.05, link_bytes_per_s=12_000_000_000, fleet_size=1, max_context=32768,
                              target_context=32768, tp_size=1, mla_single_copy=False)
    assert co6["target"]["b_star_faster"] is None
    with pytest.raises(c.ConfigureError):
        c.compute_cost_plan(layout8, fit, gamma=1.2, ttft_budget_s=10, h2d=25e9, t_fixed_s=0.05,
                            link_bytes_per_s=12_000_000_000, fleet_size=0, max_context=131072, target_context=32768,
                            tp_size=8, mla_single_copy=True)


def test_topology_and_benchmark_signature():
    w = []
    assert c.resolve_topology(None, None, None, w) == (11500000000, 1)
    assert any(x["code"] == "TOPOLOGY_ASSUMED" for x in w)
    assert c.resolve_topology({"io": {"link_bytes_per_s": 5, "fleet_size": 2}}, None, None, []) == (5, 2)
    assert c.resolve_topology(None, 7, 3, []) == (7, 3)
    assert c.resolve_topology({"io": "bad"}, 7, 3, []) == (7, 3)
    assert c.resolve_topology(None, 1, 29, []) == (1, 29)
    with pytest.raises(c.ConfigureError):
        c.resolve_topology(None, 0, 1, [])
    tier = {"read_policy": {"deadline_floor_ms": 30000, "ttft_budget_s": 60}, "breaker": {"p99_s": 2}}
    assert c._benchmark_signature(tier) is True
    tier2 = {"breaker": {"p99_s": 120}}
    assert c._benchmark_signature(tier2) is True
    assert c._benchmark_signature({"read_policy": "bad", "breaker": "bad"}) is False
    assert c._benchmark_signature({"read_policy": {"deadline_floor_ms": 30000}, "breaker": {"p99_s": 2}}) is False


def test_derive_policy_branches():
    layout = {"tokens_per_chunk": 128, "row_bytes": 16777216}
    fit = {"a": 5.05e-5, "b": 4.73e-10, "source": "calibration"}
    base = {"read_policy": {"gamma": 1.2, "deadline_beta": 1.0, "min_load_tokens": 2048,
                            "t_fixed_s": 0.05, "h2d_bytes_per_s_per_gpu": 2.5e10,
                            "ttft_budget_s": 10.0, "mode": "ttft"},
            "write_policy": {"min_store_prompt_tokens": 2048, "static_rate_bytes_s": 125000000,
                             "max_pending_bytes": 8589934592},
            "io": {"max_inflight_puts": 3, "link_bytes_per_s": 12e9, "fleet_size": 8}}
    ns = SimpleNamespace(h2d_bytes_per_s=None, write_rate_bytes_s=None, gamma=None,
                         ttft_budget_s=None, min_load_tokens=None, min_store_prompt_tokens=None,
                         read_mode="auto", _fleet_size=8)
    cal = {"h2d_bytes_per_s": 2.5e10, "write_rate_bytes_s": 1.25e8, "t_fixed_s": 0.05, "samples": None}
    pol, cost, w = c.derive_policy(layout, fit, calibration=cal, base_tier=base, ns=ns,
                                   max_context=131072, target_context=32768, link=12e9, fleet=8,
                                   benchmark_reset=False, tp_size=8, mla_single_copy=False)
    assert pol["mode"] == "throughput"
    assert any(x["code"] == "THROUGHPUT_MAY_INCREASE_TTFT" for x in w)
    # default fallbacks no calibration, no base values
    ns2 = SimpleNamespace(h2d_bytes_per_s=None, write_rate_bytes_s=None, gamma=1.0,
                          ttft_budget_s=10.0, min_load_tokens=0, min_store_prompt_tokens=0,
                          read_mode="ttft", _fleet_size=8)
    pol2, cost2, w2 = c.derive_policy(layout, fit, calibration=None, base_tier=None, ns=ns2,
                                      max_context=131072, target_context=32768, link=12e9, fleet=8,
                                      benchmark_reset=False, tp_size=8, mla_single_copy=True)
    codes = {x["code"] for x in w2}
    assert {"H2D_ASSUMED", "T_FIXED_ASSUMED", "WRITE_RATE_UNMEASURED"} <= codes
    assert "READ_MODE_INFEASIBLE" in codes
    # CLI overrides + rounding + reduction + max_pending below row
    base_small = {"read_policy": {"gamma": 1.0, "min_load_tokens": 2048, "t_fixed_s": 0.05},
                  "write_policy": {"min_store_prompt_tokens": 2048, "static_rate_bytes_s": 125000000,
                                   "max_pending_bytes": 100},
                  "io": {"max_inflight_puts": 3}}
    ns3 = SimpleNamespace(h2d_bytes_per_s=1e10, write_rate_bytes_s=1e8, gamma=1.5,
                          ttft_budget_s=5.0, min_load_tokens=50, min_store_prompt_tokens=60,
                          read_mode="auto", _fleet_size=10)
    pol3, cost3, w3 = c.derive_policy(layout, fit, calibration=None, base_tier=base_small, ns=ns3,
                                      max_context=131072, target_context=32768, link=12e9, fleet=10,
                                      benchmark_reset=True, tp_size=4, mla_single_copy=False)
    codes3 = {x["code"] for x in w3}
    assert {"H2D_CLI", "WRITE_RATE_CLI", "MIN_LOAD_ROUNDED", "MIN_STORE_ROUNDED",
            "MAX_PENDING_BELOW_ROW", "MAX_INFLIGHT_PUTS_REDUCED"} <= codes3
    assert pol3["max_inflight_puts"] == 2 and pol3["min_load_tokens"] == 128 and pol3["min_store_prompt_tokens"] == 128
    # benchmark reset uses budget 10 when not CLI
    assert pol3["ttft_budget_s"] == 5.0
    # no fit -> mode ttft, deadlines None
    ns4 = SimpleNamespace(h2d_bytes_per_s=None, write_rate_bytes_s=None, gamma=None,
                          ttft_budget_s=None, min_load_tokens=None, min_store_prompt_tokens=None,
                          read_mode="auto", _fleet_size=8)
    pol4, cost4, w4 = c.derive_policy(layout, None, calibration=cal, base_tier=base, ns=ns4,
                                      max_context=131072, target_context=32768, link=12e9, fleet=8,
                                      benchmark_reset=False, tp_size=8, mla_single_copy=False)
    assert pol4["mode"] == "ttft" and pol4["deadline_floor_ms"] is None
    # draft fit
    draft_fit = {"a": 0.0, "b": 0.0, "source": "draft"}
    pol5, cost5, w5 = c.derive_policy(layout, draft_fit, calibration=cal, base_tier=base, ns=ns4,
                                      max_context=131072, target_context=32768, link=12e9, fleet=8,
                                      benchmark_reset=False, tp_size=8, mla_single_copy=False)
    codes5 = {x["code"] for x in w5}
    assert pol5["mode"] == "ttft" and "DRAFT_FAIL_CLOSED" in codes5 and "DEADLINE_CAP_RAISED_TO_FLOOR" in codes5
    # forced throughput feasible / rec none
    ns6 = SimpleNamespace(h2d_bytes_per_s=None, write_rate_bytes_s=None, gamma=None,
                          ttft_budget_s=0.1, min_load_tokens=None, min_store_prompt_tokens=None,
                          read_mode="auto", _fleet_size=8)
    pol6, _, w6 = c.derive_policy(layout, fit, calibration=cal, base_tier=base, ns=ns6,
                                  max_context=131072, target_context=32768, link=12e9, fleet=8,
                                  benchmark_reset=False, tp_size=8, mla_single_copy=False)
    assert "NO_VIABLE_READ_AT_TARGET" in {x["code"] for x in w6}
    # floor/cap clamps: huge min_load and huge beta/fit
    ns7 = SimpleNamespace(h2d_bytes_per_s=None, write_rate_bytes_s=None, gamma=None,
                          ttft_budget_s=None, min_load_tokens=10**9, min_store_prompt_tokens=None,
                          read_mode="auto", _fleet_size=8)
    pol7, _, w7 = c.derive_policy(layout, fit, calibration=cal, base_tier=base, ns=ns7,
                                  max_context=131072, target_context=32768, link=1, fleet=8,
                                  benchmark_reset=False, tp_size=8, mla_single_copy=False)
    assert pol7["deadline_floor_ms"] == 50000 and "DEADLINE_FLOOR_CLAMPED" in {x["code"] for x in w7}
    huge_fit = {"a": 1.0, "b": 0.0, "source": "calibration"}
    base_big = {"read_policy": {"gamma": 1.2, "deadline_beta": 1.0, "min_load_tokens": 2048, "t_fixed_s": 0.05},
                "write_policy": {"static_rate_bytes_s": 125000000}, "io": {"max_inflight_puts": 3}}
    pol8, _, w8 = c.derive_policy(layout, huge_fit, calibration=cal, base_tier=base_big, ns=ns4,
                                  max_context=131072, target_context=32768, link=12e9, fleet=8,
                                  benchmark_reset=False, tp_size=8, mla_single_copy=False)
    assert pol8["deadline_cap_ms"] == 50000 and "DEADLINE_CAP_CLAMPED" in {x["code"] for x in w8}


# ---------------------------------------------------------------------------
# Base template / validation / reporting
# ---------------------------------------------------------------------------
def test_find_tier_and_load_base(tmp_path, creds_file):
    for bad in (None, {}, {"kv_connector_extra_config": None},
                {"kv_connector_extra_config": {}},
                {"kv_connector_extra_config": {"secondary_tiers": {}}},
                {"kv_connector_extra_config": {"secondary_tiers": [{"type": "obj"}]}}):
        with pytest.raises(c.ConfigureError):
            c._find_tier(bad)
    cfg = base_cfg(creds_file)
    p = wj(tmp_path / "base.json", cfg)
    loaded, tier = c.load_base_template(p)
    assert loaded["kv_connector"] == "OffloadingConnector"
    assert tier["type"] == "RustFSKVTier"


def test_apply_infra_overrides():
    base = base_cfg("/nope")
    tier = base["kv_connector_extra_config"]["secondary_tiers"][0]
    ns = SimpleNamespace(bucket="kv-new", endpoint=["http://a:1", "http://b:2"],
                         catalog_url="http://cat:7070", credentials_file="/x/creds.json",
                         fleet_size=4, link_bytes_per_s=1000, cpu_list="0-1")
    c._apply_infra_overrides(base, tier, ns)
    assert tier["bucket"] == "kv-new" and tier["endpoints"] == ["http://a:1", "http://b:2"]
    assert tier["catalog_url"] == "http://cat:7070" and tier["credentials_file"] == "/x/creds.json"
    assert tier["io"]["fleet_size"] == 4 and tier["io"]["link_bytes_per_s"] == 1000 and tier["io"]["cpu_list"] == "0-1"
    # empty / None branch
    ns2 = SimpleNamespace(bucket=None, endpoint=None, catalog_url=None, credentials_file=None,
                          fleet_size=None, link_bytes_per_s=None, cpu_list=None)
    base2 = base_cfg("/nope")
    t2 = base2["kv_connector_extra_config"]["secondary_tiers"][0]
    c._apply_infra_overrides(base2, t2, ns2)
    assert t2["bucket"] == "kv-tier1"
    with pytest.raises(c.ConfigureError):
        ns3 = SimpleNamespace(bucket=None, endpoint=None, catalog_url=None, credentials_file=None,
                              fleet_size=0, link_bytes_per_s=None, cpu_list=None)
        c._apply_infra_overrides(base2, t2, ns3)


def test_credential_state_and_validate_config(tmp_path, creds_file, monkeypatch):
    cfg = base_cfg(creds_file)
    tier = cfg["kv_connector_extra_config"]["secondary_tiers"][0]
    tier["namespace"]["model_fp"] = "aaaaaaaaaaaaaaaa"
    out = c.validate_config_for_tool(cfg)
    assert out["errors"] == [] and out["structural_only"] is False
    # tier None with find error
    bad = {"kv_connector_extra_config": {}}
    out = c.validate_config_for_tool(bad)
    assert out["errors"][0]["code"] == "E_BASE_TIER"
    # credential file missing -> structural warning
    tier2 = dict(tier, credentials_file=str(tmp_path / "missing-creds.json"))
    cfg2 = copy_cfg = json.loads(json.dumps(cfg))
    cfg2["kv_connector_extra_config"]["secondary_tiers"][0] = tier2
    out2 = c.validate_config_for_tool(cfg2)
    assert out2["structural_only"] is True
    assert any(w["code"] == "CREDENTIALS_UNVERIFIED" for w in out2["warnings"])
    assert out2["errors"] == []
    # credentials_file None + env missing vs set
    monkeypatch.delenv("AWS_ACCESS_KEY_ID", raising=False)
    monkeypatch.delenv("AWS_SECRET_ACCESS_KEY", raising=False)
    cfg3 = json.loads(json.dumps(cfg))
    cfg3["kv_connector_extra_config"]["secondary_tiers"][0]["credentials_file"] = None
    out3 = c.validate_config_for_tool(cfg3)
    assert any(w["code"] == "CREDENTIALS_ENV_MISSING" for w in out3["warnings"])
    assert out3["errors"] == []
    monkeypatch.setenv("AWS_ACCESS_KEY_ID", "ak")
    monkeypatch.setenv("AWS_SECRET_ACCESS_KEY", "sk")
    out4 = c.validate_config_for_tool(cfg3)
    assert out4["structural_only"] is False and not any(w["code"] == "CREDENTIALS_ENV_MISSING" for w in out4["warnings"])
    # explicit errors: connector, role, spec, https endpoints/catalog, placeholder, runtime keys
    cfg5 = json.loads(json.dumps(cfg))
    cfg5["kv_connector"] = "bad"
    cfg5["kv_role"] = "bad"
    cfg5["kv_connector_extra_config"]["spec_name"] = "bad"
    t5 = cfg5["kv_connector_extra_config"]["secondary_tiers"][0]
    t5["endpoints"] = ["https://x:9000", 123]
    t5["catalog_url"] = "https://cat:7070"
    t5["namespace"]["model_fp"] = c.PLACEHOLDER_FP
    t5["tokens_per_chunk"] = 64
    t5["row_bytes"] = 8
    t5["namespace"] = t5["namespace"]
    out5 = c.validate_config_for_tool(cfg5, tier=t5)
    codes = {e["code"] for e in out5["errors"]}
    assert {"E_CONNECTOR", "E_KV_ROLE", "E_SPEC_NAME", "E_HTTP_SCHEME",
            "E_PLACEHOLDER_MODEL_FP", "E_RUNTIME_KEY", "E_LINT"} <= codes
    # non-list endpoints + non-dict namespace branches
    cfg6 = json.loads(json.dumps(cfg))
    t6 = cfg6["kv_connector_extra_config"]["secondary_tiers"][0]
    t6["endpoints"] = "http://x"
    t6["namespace"] = "bad"
    out6 = c.validate_config_for_tool(cfg6, tier=t6)
    assert out6["errors"]
    # lint error branch via invalid bucket
    cfg7 = json.loads(json.dumps(cfg))
    cfg7["kv_connector_extra_config"]["secondary_tiers"][0]["bucket"] = "BAD"
    out7 = c.validate_config_for_tool(cfg7)
    assert any(e["code"] == "E_LINT" for e in out7["errors"])


def test_render_report_and_output_paths(tmp_path, capsys):
    assert c.format_bytes(None) == "n/a"
    assert "MiB" in c.format_bytes(16777216)
    ns = argparse_ns()
    base_path = tmp_path / "base.json"
    # construct minimal report using build_plan_core fixture-like
    # easier: use real minimal args via parser
    m = mkd(tmp_path, CFG8B)
    cal = tmp_path / "cal.json"
    wj(cal, calib_dict())
    parser = c.build_parser()
    args = parser.parse_args(["plan", "--model-dir", m, "--revision", "r", "--quant", "q", "--calibration", str(cal)])
    result = c.build_plan_core(args, None, None, mode="plan")
    report = result["report"]
    human = c.render_human(report)
    assert "fit:" in human and "blocker" not in human
    # missing fit human branch
    result2 = c.build_plan_core(args, None, None, mode="plan") if False else None
    args2 = parser.parse_args(["plan", "--model-dir", m, "--revision", "r", "--quant", "q", "--model-fp", "aaaaaaaaaaaaaaaa"])
    report_nofit = c.build_plan_core(args2, None, None, mode="plan")["report"]
    assert "fit: missing" in c.render_human(report_nofit)
    # warnings/blockers/validation errors rendering branches
    report_nofit["warnings"].append({"code": "W", "field": "f", "message": "m"})
    report_nofit["blockers"].append({"code": "B", "field": "f", "message": "m"})
    report_nofit["validation"]["errors"].append({"code": "E", "field": "f", "message": "m"})
    h2 = c.render_human(report_nofit)
    assert "warning [W]" in h2 and "blocker [B]" in h2 and "error [E]" in h2
    # report writing
    c._write_report(None, report)
    p = tmp_path / "report.json"
    c._write_report(str(p), report)
    assert json.loads(p.read_text())["status"] == report["status"]
    c._write_report("-", report)
    captured = capsys.readouterr()
    assert captured.out.strip().startswith("{")
    # output path checks
    c._check_output_paths("a", "b")
    c._check_output_paths("-", "b")
    c._check_output_paths("a", "-")
    with pytest.raises(c.ConfigureError):
        c._check_output_paths("-", "-")
    with pytest.raises(c.ConfigureError):
        c._check_output_paths(str(p), str(p))
    with pytest.raises(c.ConfigureError):
        c._check_output_paths(str(p), str(tmp_path / "." / p.name))


def argparse_ns(**kw):
    d = dict(model_dir="", revision="r", quant="q", attn_backend="FLASH_ATTN", hf_overrides="{}",
             full_hash=False, kv_cache_dtype="auto", tp_size=None, mla_single_copy=None,
             runtime_log=None, calibration=None, model_fp=None, tokens_per_chunk=None,
             base=None, b_tok_override=None, prefill_cost=None, h2d_bytes_per_s=None,
             write_rate_bytes_s=None, link_bytes_per_s=None, fleet_size=None,
             target_context=None, max_context=None, read_mode="auto",
             min_load_tokens=None, min_store_prompt_tokens=None, ttft_budget_s=None,
             gamma=None, allow_low_samples=False, bucket=None, endpoint=None,
             catalog_url=None, credentials_file=None, cpu_list=None, json=False)
    d.update(kw)
    return SimpleNamespace(**d)


# ---------------------------------------------------------------------------
# build_plan_core / policy / generation / check / CLI
# ---------------------------------------------------------------------------
def test_build_plan_core_branches(tmp_path, creds_file):
    m8 = mkd(tmp_path, CFG8B)
    m15 = mkd(tmp_path, QWEN15, name="m15")
    cal = tmp_path / "cal.json"
    wj(cal, calib_dict())
    rt = tmp_path / "rt.log"
    rt.write_text("Registering full CPU offload region rank=0 (row=16777216, slot=16777216 bytes)\n"
                  "tokens_per_chunk=128\ntp_size=2\nmla_single_copy=true\n")
    base = base_cfg(creds_file)
    bpath = wj(tmp_path / "base.json", base)
    # minimal plan, no calibration -> blocker PREFILL, fit None, topology assumed, max_context fallback if missing
    m_nomax = mkd(tmp_path, {k: v for k, v in CFG8B.items() if k != "max_position_embeddings"}, name="mnomax")
    ns = argparse_ns(model_dir=m_nomax, revision="r", quant="q", model_fp="aaaaaaaaaaaaaaaa")
    res = c.build_plan_core(ns, None, None, mode="plan")
    rep = res["report"]
    assert rep["status"] == "assumed"
    assert any(b["code"] == "PREFILL_COST_MISSING" for b in res["blockers"])
    assert any(w["code"] == "MAX_CONTEXT_ASSUMED" for w in rep["warnings"])
    assert any(w["code"] == "TOPOLOGY_ASSUMED" for w in rep["warnings"])
    # explicit max_context, target cli clipped, runtime log, tp/mla, calibration
    ns2 = argparse_ns(model_dir=m8, revision="r", quant="q", calibration=str(cal),
                      runtime_log=str(rt), max_context=65536, target_context=99999,
                      link_bytes_per_s=12_000_000_000, fleet_size=8, allow_low_samples=True)
    res2 = c.build_plan_core(ns2, None, None, mode="plan")
    rep2 = res2["report"]
    assert any(w["code"] == "TARGET_CONTEXT_CLIPPED" for w in rep2["warnings"])
    assert rep2["model"]["tp_size"] == 2 and rep2["model"]["mla_single_copy"] is True
    # base with CLI overrides, benchmark base, session conflict, valid computed fp
    base_bench = base_cfg(creds_file)
    t = base_bench["kv_connector_extra_config"]["secondary_tiers"][0]
    t["read_policy"]["deadline_floor_ms"] = 30000
    t["read_policy"]["ttft_budget_s"] = 60
    t["breaker"]["p99_s"] = 120
    t["write_policy"]["session_decode_blocks"] = True
    ns3 = argparse_ns(model_dir=m8, revision="r", quant="q", calibration=str(cal),
                      bucket="kv-new", endpoint=["http://x:9000"], catalog_url="http://cat:7000",
                      credentials_file="/tmp/c.json", fleet_size=4, link_bytes_per_s=5_000_000_000,
                      cpu_list="0-3", gamma=1.1, ttft_budget_s=None, min_load_tokens=100,
                      min_store_prompt_tokens=101, read_mode="ttft")
    res3 = c.build_plan_core(ns3, base_bench, t, mode="plan")
    codes3 = {w["code"] for w in res3["report"]["warnings"]}
    assert {"SESSION_DECODE_CONFLICT", "BENCHMARK_VALUES_RESET", "MIN_LOAD_ROUNDED",
            "MIN_STORE_ROUNDED"} <= codes3
    # CLI prefill cost + forced mode + cli fp invalid/computed + no weights error
    ns4 = argparse_ns(model_dir=m8, revision="r", quant="q", prefill_cost="5e-5,5e-10",
                      model_fp="bbbbbbbbbbbbbbbb", read_mode="throughput", max_context=100,
                      target_context=100, h2d_bytes_per_s=1e10, write_rate_bytes_s=1e8,
                      min_load_tokens=0, min_store_prompt_tokens=0)
    res4 = c.build_plan_core(ns4, base_cfg(creds_file), base_cfg(creds_file)["kv_connector_extra_config"]["secondary_tiers"][0], mode="plan")
    assert res4["report"]["status"] == "assumed"
    ns_badfp = argparse_ns(model_dir=m8, revision="r", quant="q", model_fp="zz")
    with pytest.raises(c.ConfigureError):
        c.build_plan_core(ns_badfp, None, None, mode="plan")
    mnow = mkd(tmp_path, CFG8B, name="mnow", weights=False)
    ns_now = argparse_ns(model_dir=mnow, revision="r", quant="q")
    with pytest.raises(c.ConfigureError):
        c.build_plan_core(ns_now, None, None, mode="plan")
    # computed fingerprint branch
    ns_comp = argparse_ns(model_dir=m8, revision="r", quant="q", calibration=str(cal))
    res_comp = c.build_plan_core(ns_comp, None, None, mode="plan")
    assert res_comp["report"]["fingerprint"]["source"] == "computed"
    # generate with allow_draft missing calibration
    ns_draft = argparse_ns(model_dir=m8, revision="r", quant="q", model_fp="aaaaaaaaaaaaaaaa")
    res_draft = c.build_plan_core(ns_draft, base_cfg(creds_file),
                                  base_cfg(creds_file)["kv_connector_extra_config"]["secondary_tiers"][0],
                                  mode="generate", allow_draft=True)
    assert res_draft["report"]["status"] == "draft"
    assert res_draft["fit"]["source"] == "draft"
    # generate without allow_draft -> blocker
    res_block = c.build_plan_core(ns_draft, base_cfg(creds_file),
                                  base_cfg(creds_file)["kv_connector_extra_config"]["secondary_tiers"][0],
                                  mode="generate", allow_draft=False)
    assert res_block["blockers"]
    # base offload_prompt_only false branch / write_policy non-dict
    base_alt = base_cfg(creds_file)
    base_alt["kv_connector_extra_config"]["offload_prompt_only"] = False
    t_alt = base_alt["kv_connector_extra_config"]["secondary_tiers"][0]
    t_alt["write_policy"] = "bad"
    ns_alt = argparse_ns(model_dir=m8, revision="r", quant="q", calibration=str(cal), model_fp="aaaaaaaaaaaaaaaa")
    c.build_plan_core(ns_alt, base_alt, t_alt, mode="plan")


def test_apply_plan_to_config_and_missing_tier(tmp_path, creds_file):
    m8 = mkd(tmp_path, CFG8B)
    cal = tmp_path / "cal.json"
    wj(cal, calib_dict())
    base = base_cfg(creds_file)
    t = base["kv_connector_extra_config"]["secondary_tiers"][0]
    ns = argparse_ns(model_dir=m8, revision="r", quant="q", calibration=str(cal), model_fp="aaaaaaaaaaaaaaaa")
    res = c.build_plan_core(ns, base, t, mode="plan")
    # force None deadlines branch directly
    res["report"]["policy"]["deadline_floor_ms"] = None
    res["report"]["policy"]["deadline_cap_ms"] = None
    out = c.apply_plan_to_config(base, t, res)
    assert out["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"]["model_fp"] == "aaaaaaaaaaaaaaaa"
    assert out["kv_connector_extra_config"]["secondary_tiers"][0]["read_policy"]["mode"] in ("ttft", "throughput")
    # benchmark tier triggers breaker reset branch
    base_bench = base_cfg(creds_file)
    t_b = base_bench["kv_connector_extra_config"]["secondary_tiers"][0]
    t_b["breaker"]["p99_s"] = 120
    res["report"]["policy"]["deadline_floor_ms"] = 100
    res["report"]["policy"]["deadline_cap_ms"] = 100
    out_b = c.apply_plan_to_config(base_bench, t_b, res)
    assert out_b["kv_connector_extra_config"]["secondary_tiers"][0]["breaker"]["p99_s"] == 2.0
    with pytest.raises(c.ConfigureError):
        c.apply_plan_to_config({"kv_connector_extra_config": {"secondary_tiers": []}}, t, res)


# ---------------------------------------------------------------------------
# CLI / end-to-end tool tests
# ---------------------------------------------------------------------------
def test_cli_plan_and_errors(tmp_path, capsys, creds_file, monkeypatch):
    m8 = mkd(tmp_path, CFG8B)
    m15 = mkd(tmp_path, QWEN15, name="m15")
    cal = tmp_path / "cal.json"
    wj(cal, calib_dict(a=5.05e-5, b=4.73e-10))
    base = base_cfg(creds_file)
    bpath = wj(tmp_path / "base.json", base)
    rt = tmp_path / "rt.log"
    rt.write_text("Registering full CPU offload region rank=0 (row=16777216, slot=16777216 bytes)\n"
                  "tokens_per_chunk=128\ntp_size=1\nmla_single_copy=false\n")
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--calibration", str(cal), "--json")
    assert rc == 0 and json.loads(out)["status"] in ("ok", "assumed")
    # human plan with base + overrides + runtime + forced mode
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--calibration", str(cal), "--base", bpath, "--bucket", "kv-other",
                           "--endpoint", "http://127.0.0.1:9000", "--catalog-url", "http://127.0.0.1:7070",
                           "--credentials-file", creds_file, "--fleet-size", "8", "--link-bytes-per-s", "12000000000",
                           "--cpu-list", "0-9", "--runtime-log", str(rt), "--target-context", "32768",
                           "--read-mode", "ttft", "--min-load-tokens", "2048", "--min-store-prompt-tokens", "2048",
                           "--ttft-budget-s", "10", "--gamma", "1.2", "--allow-low-samples")
    assert rc == 0 and "layout:" in out and "policy:" in out
    # missing fit -> blocker in report, exit 0 for plan
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--prefill-cost", "5e-5,5e-10", "--model-fp", "aaaaaaaaaaaaaaaa", "--b-tok-override", "131072")
    assert rc == 0 and "blocker" not in out  # prefill cost supplied
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--model-fp", "aaaaaaaaaaaaaaaa", "--read-mode", "throughput")
    assert rc == 0 and "blocker [PREFILL_COST_MISSING]" in out
    # error paths return 2
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--model-fp", "zz")
    assert rc == 2 and "configure:" in err
    rc, out, err = run_cli(capsys, "plan", "--model-dir", str(tmp_path / "nope"), "--revision", "r", "--quant", "q")
    assert rc == 2
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--calibration", str(tmp_path / "nope.json"))
    assert rc == 2
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--runtime-log", str(tmp_path / "nope.log"))
    assert rc == 2
    # plan with base and transport overrides human/json done; base invalid path errors
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--base", str(tmp_path / "nope-base.json"), "--model-fp", "aaaaaaaaaaaaaaaa")
    assert rc == 2
    # argparse error exit SystemExit 2
    with pytest.raises(SystemExit):
        c.main(["plan"])


def test_cli_generate_variants(tmp_path, capsys, creds_file, monkeypatch):
    m8 = mkd(tmp_path, CFG8B)
    cal = tmp_path / "cal.json"
    wj(cal, calib_dict(a=5.05e-5, b=4.73e-10))
    base = base_cfg(creds_file)
    bpath = wj(tmp_path / "base.json", base)
    out_path = tmp_path / "cfg.json"
    report_path = tmp_path / "report.json"
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(out_path), "--report", str(report_path))
    assert rc == 0 and out == "" and "status:" in err
    cfg = json.loads(out_path.read_text())
    tier = cfg["kv_connector_extra_config"]["secondary_tiers"][0]
    assert tier["namespace"]["model_fp"] != c.PLACEHOLDER_FP
    assert cfg["kv_connector_extra_config"]["block_size"] == 128
    for k in c.RUNTIME_KEYS:
        assert k not in tier
    assert json.loads(report_path.read_text())["status"] == "ok"
    # overwrite refusal and force
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(out_path))
    assert rc == 2
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(out_path), "--force")
    assert rc == 0
    # stdout config + report stderr; report '-' stdout while out file
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal), "--out", "-")
    assert rc == 0 and json.loads(out)["kv_connector"] == "OffloadingConnector" and "status:" in err
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(tmp_path / "x.json"), "--report", "-", "--force")
    assert rc == 0 and json.loads(out)["schema_version"] == 1
    # collisions / bad dir
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", "-", "--report", "-")
    assert rc == 2
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(out_path), "--report", str(out_path), "--force")
    assert rc == 2
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(tmp_path / "missingdir" / "x.json"))
    assert rc == 2
    # missing calibration no draft -> exit 1, no config, blockers report
    out_missing = tmp_path / "missing.json"
    rep_missing = tmp_path / "missing-report.json"
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--out", str(out_missing),
                           "--report", str(rep_missing))
    assert rc == 1 and not out_missing.exists()
    assert any(b["code"] == "PREFILL_COST_MISSING" for b in json.loads(rep_missing.read_text())["blockers"])
    # allow-draft -> exit 3, fail-closed ttft 0/0
    out_draft = tmp_path / "draft.json"
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--out", str(out_draft), "--allow-draft")
    assert rc == 3
    draft_cfg = json.loads(out_draft.read_text())
    dtier = draft_cfg["kv_connector_extra_config"]["secondary_tiers"][0]
    assert dtier["read_policy"]["prefill_cost"] == {"a_s_per_tok": 0.0, "b_s_per_tok2": 0.0}
    assert dtier["read_policy"]["mode"] == "ttft"
    # absent credentials file -> structural warning but output generated
    base_nocreds = base_cfg(str(tmp_path / "absent-creds.json"))
    bpath2 = wj(tmp_path / "base2.json", base_nocreds)
    out_nc = tmp_path / "nocreds.json"
    rc, out, err = run_cli(capsys, "generate", "--base", bpath2, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(out_nc))
    assert rc == 0 and out_nc.exists() and "CREDENTIALS_UNVERIFIED" in err
    # validation error in generated config (https endpoint) -> exit1 and no out
    base_https = base_cfg(creds_file)
    base_https["kv_connector_extra_config"]["secondary_tiers"][0]["endpoints"] = ["https://x:9000"]
    bpath_https = wj(tmp_path / "base-https.json", base_https)
    out_bad = tmp_path / "bad.json"
    rep_bad = tmp_path / "bad-report.json"
    rc, out, err = run_cli(capsys, "generate", "--base", bpath_https, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(out_bad), "--report", str(rep_bad))
    assert rc == 1 and not out_bad.exists()
    assert any(e["code"] == "E_HTTP_SCHEME" for e in json.loads(rep_bad.read_text())["validation"]["errors"])
    # base with no RustFS tier
    rc, out, err = run_cli(capsys, "generate", "--base", wj(tmp_path / "emptybase.json", {}),
                           "--model-dir", m8, "--revision", "r", "--quant", "q",
                           "--calibration", str(cal), "--out", str(tmp_path / "never.json"))
    assert rc == 2
    # invalid model fp / missing weights
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--model-fp", "zz", "--out", str(tmp_path / "zz.json"))
    assert rc == 2
    mnow = mkd(tmp_path, CFG8B, name="mnow", weights=False)
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", mnow,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(tmp_path / "nw.json"))
    assert rc == 2


def make_generated_config(tmp_path, creds_file, m8, cal):
    base = base_cfg(creds_file)
    bpath = wj(tmp_path / "genbase.json", base)
    cfgp = tmp_path / "generated.json"
    rc = c.main(["generate", "--base", bpath, "--model-dir", m8, "--revision", "r", "--quant", "q",
                 "--calibration", str(cal), "--out", str(cfgp), "--force"])
    assert rc == 0
    return json.loads(cfgp.read_text()), cfgp, bpath


def test_cli_check_branches(tmp_path, capsys, creds_file, monkeypatch):
    m8 = mkd(tmp_path, CFG8B)
    cal = tmp_path / "cal.json"
    wj(cal, calib_dict(a=5.05e-5, b=4.73e-10))
    cfg, cfgp, bpath = make_generated_config(tmp_path, creds_file, m8, cal)
    # clean human and json
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q")
    assert rc == 0 and "status: ok" in out
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--json")
    assert rc == 0 and json.loads(out)["status"] == "ok"
    # calibration match
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal), "--json")
    assert rc == 0
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--base", bpath)
    assert rc == 0
    # base bucket differs warning
    other_base = base_cfg(creds_file, bucket="kv-different")
    obp = wj(tmp_path / "otherbase.json", other_base)
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--base", obp)
    assert rc == 0 and "BASE_BUCKET_DIFFERS" in out
    # invalid config base tier -> exit 1 both modes
    badp = wj(tmp_path / "badcfg.json", {})
    rc, out, err = run_cli(capsys, "check", "--config", str(badp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q")
    assert rc == 1 and "invalid:" in out
    rc, out, err = run_cli(capsys, "check", "--config", str(badp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--json")
    assert rc == 1 and json.loads(out)["status"] == "invalid"
    # fingerprint mismatch
    cfg_mis = json.loads(json.dumps(cfg))
    cfg_mis["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"]["model_fp"] = "bbbbbbbbbbbbbbbb"
    p_mis = wj(tmp_path / "mis.json", cfg_mis)
    rc, out, err = run_cli(capsys, "check", "--config", str(p_mis), "--model-dir", m8,
                           "--revision", "r", "--quant", "q")
    assert rc == 1 and "E_MODEL_FP_MISMATCH" in out
    # explicit model-fp match / invalid / missing weights
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--model-fp", cfg["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"]["model_fp"])
    assert rc == 0
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--model-fp", "zz")
    assert rc == 2
    mnow = mkd(tmp_path, CFG8B, name="mnow", weights=False)
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", mnow,
                           "--revision", "r", "--quant", "q")
    assert rc == 2
    # block size differs + outside target warning; missing block_size branch
    cfg_bs = json.loads(json.dumps(cfg))
    cfg_bs["kv_connector_extra_config"]["block_size"] = 64
    p_bs = wj(tmp_path / "bs.json", cfg_bs)
    rc, out, err = run_cli(capsys, "check", "--config", str(p_bs), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--json")
    rep = json.loads(out)
    codes = {w["code"] for w in rep["warnings"]}
    assert rc == 0 and "BLOCK_SIZE_DIFFERS" in codes and "ROW_SIZE_OUTSIDE_TARGET" in codes
    cfg_nb = json.loads(json.dumps(cfg))
    del cfg_nb["kv_connector_extra_config"]["block_size"]
    p_nb = wj(tmp_path / "nb.json", cfg_nb)
    rc, out, err = run_cli(capsys, "check", "--config", str(p_nb), "--model-dir", m8,
                           "--revision", "r", "--quant", "q")
    assert rc == 0
    # calibration mismatch error + calibration without samples
    cal_bad = wj(tmp_path / "calbad.json", calib_dict(a=1e-5, b=1e-10))
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal_bad))
    assert rc == 1 and "E_PREFILL_COST_MISMATCH" in out
    cal_nos = wj(tmp_path / "calnos.json", {"schema_version": 1, "h2d_bytes_per_s": 1e10})
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal_nos))
    assert rc == 0
    # existing prefill zero -> skip cost
    cfg_zero = json.loads(json.dumps(cfg))
    cfg_zero["kv_connector_extra_config"]["secondary_tiers"][0]["read_policy"]["prefill_cost"] = {
        "a_s_per_tok": 0.0, "b_s_per_tok2": 0.0}
    p_zero = wj(tmp_path / "zero.json", cfg_zero)
    rc, out, err = run_cli(capsys, "check", "--config", str(p_zero), "--model-dir", m8,
                           "--revision", "r", "--quant", "q")
    assert rc == 0
    # B* infeasible warning: fleet 8 / link shared
    cfg_f8 = json.loads(json.dumps(cfg))
    t8 = cfg_f8["kv_connector_extra_config"]["secondary_tiers"][0]
    t8["io"]["fleet_size"] = 8
    t8["io"]["max_inflight_puts"] = 3
    t8["read_policy"]["prefill_cost"] = {"a_s_per_tok": 5e-5, "b_s_per_tok2": 5e-10}
    p_f8 = wj(tmp_path / "f8.json", cfg_f8)
    rc, out, err = run_cli(capsys, "check", "--config", str(p_f8), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--json")
    assert rc == 0 and "B_STAR_INFEASIBLE" in {w["code"] for w in json.loads(out)["warnings"]}
    # benchmark signature warning
    cfg_bm = json.loads(json.dumps(cfg))
    tbm = cfg_bm["kv_connector_extra_config"]["secondary_tiers"][0]
    tbm["read_policy"]["deadline_floor_ms"] = 30000
    tbm["read_policy"]["ttft_budget_s"] = 60
    tbm["read_policy"]["deadline_cap_ms"] = 50000
    tbm["breaker"]["p99_s"] = 120
    p_bm = wj(tmp_path / "bm.json", cfg_bm)
    rc, out, err = run_cli(capsys, "check", "--config", str(p_bm), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--json")
    assert rc == 0 and "BENCHMARK_VALUES_PRESENT" in {w["code"] for w in json.loads(out)["warnings"]}
    # runtime log + target clipping + tp/mla CLI/runtime branches
    rt = tmp_path / "rt.log"
    rt.write_text("Registering full CPU offload region rank=0 (row=16777216, slot=16777216 bytes)\n"
                  "tokens_per_chunk=128\ntp_size=2\nmla_single_copy=true\n")
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--runtime-log", str(rt),
                           "--max-context", "4096", "--target-context", "5000", "--json")
    rep_rt = json.loads(out)
    assert rc == 0 and any(w["code"] == "TARGET_CONTEXT_CLIPPED" for w in rep_rt["warnings"])
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--tp-size", "4", "--mla-single-copy")
    assert rc == 0
    # fleet mismatch and matching
    cfg_other = json.loads(json.dumps(cfg))
    cfg_other["kv_connector_extra_config"]["secondary_tiers"][0]["bucket"] = "kv-other"
    p_other = wj(tmp_path / "other.json", cfg_other)
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--fleet", str(p_other))
    assert rc == 1 and "E_FLEET" in out
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--fleet", str(cfgp))
    assert rc == 0
    # structural credentials warning + lint error branch
    cfg_nc = json.loads(json.dumps(cfg))
    cfg_nc["kv_connector_extra_config"]["secondary_tiers"][0]["credentials_file"] = str(tmp_path / "absent")
    p_nc = wj(tmp_path / "nc.json", cfg_nc)
    rc, out, err = run_cli(capsys, "check", "--config", str(p_nc), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--json")
    assert rc == 0 and "CREDENTIALS_UNVERIFIED" in {w["code"] for w in json.loads(out)["warnings"]}
    cfg_lint = json.loads(json.dumps(cfg))
    cfg_lint["kv_connector_extra_config"]["secondary_tiers"][0]["bucket"] = "BAD"
    p_lint = wj(tmp_path / "lintbad.json", cfg_lint)
    rc, out, err = run_cli(capsys, "check", "--config", str(p_lint), "--model-dir", m8,
                           "--revision", "r", "--quant", "q")
    assert rc == 1 and "E_LINT" in out
    # invalid CLI model files
    rc, out, err = run_cli(capsys, "check", "--config", str(cfgp), "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(tmp_path / "nocal.json"))
    assert rc == 2


def test_lint_config_credentials_toggle_and_entrypoint(tmp_path, capsys, creds_file, monkeypatch):
    cfg = base_cfg(str(tmp_path / "missing.json"))
    cfg["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"]["model_fp"] = "aaaaaaaaaaaaaaaa"
    errors = lint.lint_config(cfg)
    assert errors
    assert lint.lint_config(cfg, require_credentials_file=False, check_credentials_file=False) == []
    # missing namespace object branch in lint
    cfg2 = json.loads(json.dumps(cfg))
    cfg2["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"] = []
    assert any("namespace" in e for e in lint.lint_config(cfg2, require_credentials_file=False, check_credentials_file=False))
    # weights_epoch fenced valid branch
    cfg3 = json.loads(json.dumps(cfg))
    cfg3["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"] = {
        "model_fp": "aaaaaaaaaaaaaaaa", "hash_algo": "sha256_cbor", "weights_epoch": "fenced",
        "tenant_partition": None, "weights_version_file": "/run/kvs3/weights-version"}
    fenced_errors = lint.lint_config(cfg3, require_credentials_file=False, check_credentials_file=False)
    assert any("allow-fenced" in e for e in fenced_errors)
    assert lint.lint_config(cfg3, require_credentials_file=False, check_credentials_file=False,
                            allow_fenced=True) == []
    # entrypoint runpy
    m8 = mkd(tmp_path, CFG8B)
    monkeypatch.setattr(sys, "argv", ["kvs3-configure", "plan", "--model-dir", m8,
                                      "--revision", "r", "--quant", "q", "--model-fp", "aaaaaaaaaaaaaaaa", "--json"])
    with pytest.raises(SystemExit) as ei:
        runpy.run_module("kvs3.tools.configure", run_name="__main__")
    assert ei.value.code == 0
    capsys.readouterr()


QWEN35_MOE = {
    "architectures": ["Qwen3_5MoeForConditionalGeneration"], "model_type": "qwen3_5_moe",
    "quantization_config": {"quant_method": "gptq", "bits": 4},
    "text_config": {
        "model_type": "qwen3_5_moe_text", "dtype": "bfloat16",
        "hidden_size": 2048, "num_hidden_layers": 40, "num_attention_heads": 16,
        "num_key_value_heads": 2, "head_dim": 256, "full_attention_interval": 4,
        "layer_types": (["linear_attention"] * 3 + ["full_attention"]) * 10,
        "max_position_embeddings": 262144,
    },
    "vision_config": {"hidden_size": 1152, "depth": 27},
}
QWEN35_DENSE = {
    "architectures": ["Qwen3_5ForConditionalGeneration"], "model_type": "qwen3_5",
    "text_config": {
        "model_type": "qwen3_5_text", "dtype": "bfloat16",
        "hidden_size": 1024, "num_hidden_layers": 24, "num_attention_heads": 8,
        "num_key_value_heads": 2, "head_dim": 256,
        "layer_types": (["linear_attention"] * 3 + ["full_attention"]) * 6,
        "max_position_embeddings": 262144,
    },
}


def test_qwen35_nested_hybrid_support(tmp_path, creds_file, capsys):
    out = c.derive_b_tok(QWEN35_MOE, "auto")
    assert out["b_tok_bytes"] == 20480
    assert any(w["code"] == "HYBRID_LINEAR_ATTENTION_STATE" for w in out["warnings"])
    assert "layer_types" in out["fields_used"]
    assert out["arch"] == "Qwen3_5MoeForConditionalGeneration"
    out_dense = c.derive_b_tok(QWEN35_DENSE, "auto")
    assert out_dense["b_tok_bytes"] == 12288
    assert c.model_max_context(QWEN35_MOE) == 262144
    assert c.model_max_context(QWEN35_DENSE) == 262144
    tpc, row, warn = c.choose_block_size(20480)
    assert (tpc, row, warn) == (1024, 20971520, False)
    tpc2, row2, warn2 = c.choose_block_size(12288)
    assert (tpc2, row2, warn2) == (1024, 12582912, True)
    with pytest.raises(c.ConfigureError):
        c.derive_b_tok(QWEN35_MOE, "fp8") if False else c.derive_b_tok(dict(QWEN35_MOE, text_config=dict(QWEN35_MOE["text_config"], layer_types=["full_attention", "sliding_attention"])))
    with pytest.raises(c.ConfigureError):
        c.derive_b_tok(dict(QWEN35_MOE, text_config=dict(QWEN35_MOE["text_config"], layer_types=["linear_attention"])))
    with pytest.raises(c.ConfigureError):
        c.derive_b_tok(dict(QWEN35_MOE, text_config=dict(QWEN35_MOE["text_config"], layer_types=[])))
    pure_full = dict(QWEN35_MOE, text_config=dict(QWEN35_MOE["text_config"], layer_types=["full_attention"] * 40))
    assert c.derive_b_tok(pure_full)["b_tok_bytes"] == 20480 * 4
    with pytest.raises(c.ConfigureError):
        c.derive_b_tok(dict(QWEN35_MOE, text_config=dict(QWEN35_MOE["text_config"], use_sliding_window=True)))
    # CLI generate/check on Qwen3.5 MoE nested config (GPTQ model config)
    m = mkd(tmp_path, QWEN35_MOE, name="q35moe")
    cal = tmp_path / "q35cal.json"
    wj(cal, calib_dict(a=5.05e-5, b=4.73e-10))
    base = base_cfg(creds_file)
    base["kv_connector_extra_config"]["block_size"] = 256
    bpath = wj(tmp_path / "q35base.json", base)
    out_cfg = tmp_path / "q35-vllm.json"
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m,
                           "--revision", "r", "--quant", "gptq-int4", "--calibration", str(cal),
                           "--out", str(out_cfg), "--report", str(tmp_path / "q35rep.json"))
    assert rc == 0 and out_cfg.exists()
    cfg = json.loads(out_cfg.read_text())
    tier = cfg["kv_connector_extra_config"]["secondary_tiers"][0]
    assert cfg["kv_connector_extra_config"]["block_size"] == 1024
    assert tier["namespace"]["model_fp"] != c.PLACEHOLDER_FP
    rep = json.loads((tmp_path / "q35rep.json").read_text())
    assert rep["model"]["b_tok_bytes"] == 20480
    assert any(w["code"] == "HYBRID_LINEAR_ATTENTION_STATE" for w in rep["warnings"])
    assert any(w["code"] == "WEIGHT_QUANTIZATION_IGNORED_FOR_KV" for w in rep["warnings"])
    rc, out, err = run_cli(capsys, "check", "--config", str(out_cfg), "--model-dir", m,
                           "--revision", "r", "--quant", "gptq-int4", "--calibration", str(cal), "--json")
    assert rc == 0


def test_c169_fingerprint_oserror_returns_configure_error(tmp_path, capsys, creds_file, monkeypatch):
    m8 = mkd(tmp_path, CFG8B)
    cal = tmp_path / "cal.json"
    wj(cal, calib_dict(a=5.05e-5, b=4.73e-10))
    bpath = wj(tmp_path / "base.json", base_cfg(creds_file))
    out_cfg = tmp_path / "cfg.json"
    rc, out, err = run_cli(capsys, "generate", "--base", bpath, "--model-dir", m8,
                           "--revision", "r", "--quant", "q", "--calibration", str(cal),
                           "--out", str(out_cfg))
    assert rc == 0

    def boom(*args, **kwargs):
        raise PermissionError(13, "Permission denied", "model.safetensors")

    monkeypatch.setattr(c.fingerprint, "compute_fingerprint", boom)
    monkeypatch.setattr(c.fingerprint, "fingerprint_report", boom)
    rc, out, err = run_cli(capsys, "plan", "--model-dir", m8,
                           "--revision", "r", "--quant", "q")
    assert rc == 2 and "configure:" in err and "Traceback" not in err
    rc, out, err = run_cli(capsys, "check", "--config", str(out_cfg),
                           "--model-dir", m8, "--revision", "r", "--quant", "q")
    assert rc == 2 and "configure:" in err and "Traceback" not in err


def test_c171_kvcat_out_path_collisions_and_force(tmp_path, capsys, creds_file):
    import tomllib
    m8 = mkd(tmp_path, CFG8B)
    cal = tmp_path / "cal.json"
    wj(cal, calib_dict(a=5.05e-5, b=4.73e-10))
    bpath = wj(tmp_path / "base.json", base_cfg(creds_file))
    common = ["generate", "--base", bpath, "--model-dir", m8,
              "--revision", "r", "--quant", "q", "--calibration", str(cal)]

    same = tmp_path / "same.out"
    rc, out, err = run_cli(capsys, *common, "--out", str(same),
                           "--kvcat-out", str(same))
    assert rc == 2 and "must be different" in err and not same.exists()

    rc, out, err = run_cli(capsys, *common, "--out", "-", "--kvcat-out", "-")
    assert rc == 2 and "cannot both be '-'" in err

    rep = tmp_path / "rep.json"
    rc, out, err = run_cli(capsys, *common, "--out", str(tmp_path / "cfg.json"),
                           "--report", str(rep), "--kvcat-out", str(rep))
    assert rc == 2 and "must be different" in err and not rep.exists()

    # Existing --kvcat-out needs --force and must not overwrite --out first.
    kvout = tmp_path / "kvcat.toml"
    kvout.write_text("keep = true\n", encoding="utf-8")
    out_cfg = tmp_path / "cfg-out.json"
    rc, out, err = run_cli(capsys, *common, "--out", str(out_cfg),
                           "--kvcat-out", str(kvout))
    assert rc == 2 and "output exists (use --force)" in err
    assert kvout.read_text(encoding="utf-8") == "keep = true\n"
    assert not out_cfg.exists()
    rc, out, err = run_cli(capsys, *common, "--out", str(out_cfg),
                           "--kvcat-out", str(kvout), "--force")
    assert rc == 0 and out_cfg.exists()
    parsed = tomllib.loads(kvout.read_text(encoding="utf-8"))
    assert "temp_ttl_s" in parsed and "s3_bucket" in parsed
