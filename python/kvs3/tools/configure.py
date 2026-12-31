"""kvs3-configure: model-introspecting planner/generator/validator for vLLM configs.

Subcommands: plan / generate / check. Stdlib only, no network I/O.
Reuses TierConfig/lint_config/check_fleet/compute_fingerprint; never writes
runtime-injected keys; never copies template prefill_cost.
"""
from __future__ import annotations

import argparse
import copy
import json
import math
import os
import re
import statistics
import sys
import tempfile
import tomllib
from typing import Any, Optional

from ..config import PLACEHOLDER_FPS, ConfigError, TierConfig
from . import fingerprint
from .lint import check_fleet, lint_config

MIB = 1024 * 1024
TARGET_ROW_LOW = 16 * MIB
TARGET_ROW_HIGH = 20 * MIB
LAYOUT_ROW_LOW = 12 * MIB
LAYOUT_ROW_HIGH = 24 * MIB
PLAN_LENGTHS = (2048, 8192, 32768, 65536, 131072)
DEFAULT_H2D = 15_000_000_000
RUNTIME_KEYS = ("tokens_per_chunk", "row_bytes", "tp_size", "instance_id", "mla_single_copy")
PLACEHOLDER_FP = "0123456789abcdef"
DEFAULT_STATIC_WRITE = 125_000_000
DEFAULT_MAX_PENDING = 8_589_934_592
DEFAULT_LINK = 11_500_000_000
ASSUMED_CODES = {
    "H2D_ASSUMED", "H2D_CLI", "T_FIXED_ASSUMED", "WRITE_RATE_UNMEASURED",
    "WRITE_RATE_CLI", "NO_R2_EVIDENCE", "LOW_SAMPLE_COUNT", "TOPOLOGY_ASSUMED",
    "MAX_CONTEXT_ASSUMED", "RUNTIME_ROW_MISMATCH_TCP_UNKNOWN",
}


class ConfigureError(ValueError):
    """Input / IO / usage error (CLI exit code 2)."""


def _warn(warnings: list[dict], code: str, field: str, message: str) -> None:
    warnings.append({"code": code, "field": field, "message": message})


def _number(value: Any, name: str, *, minimum: float = 0.0, strictly_positive: bool = False) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ConfigureError(f"{name}: expected number")
    v = float(value)
    if not math.isfinite(v):
        raise ConfigureError(f"{name}: must be finite")
    if strictly_positive and v <= 0:
        raise ConfigureError(f"{name}: must be > 0")
    if v < minimum:
        raise ConfigureError(f"{name}: must be >= {minimum}")
    return v


def _positive_int(value: Any, name: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        raise ConfigureError(f"{name}: expected positive integer")
    return value


def _nonneg_int(value: Any, name: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise ConfigureError(f"{name}: expected non-negative integer")
    return value


N_RELOAD = 516_000
DEFAULT_KVCAT_W_AVG = 996_000_000
KVCAT_TEMP_GRACE_S = 60


def interim_temp_ttl_s(row_bytes: int, w_avg: float, grace_s: int = 60) -> int:
    if row_bytes <= 0:
        raise ConfigureError("row_bytes must be > 0")
    if not math.isfinite(w_avg) or w_avg <= 0:
        raise ConfigureError("w_avg must be finite and > 0")
    rows_per_s = w_avg / row_bytes
    return max(60, min(3600, int(0.5 * N_RELOAD / rows_per_s) - grace_s))


def _toml_value(value: Any) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return str(value)
    return json.dumps(str(value), ensure_ascii=False)


def _update_kvcat_text(text: str, values: dict[str, Any]) -> str:
    lines = text.splitlines(keepends=True)
    first_table = len(lines)
    for i, line in enumerate(lines):
        if line.lstrip().startswith("["):
            first_table = i
            break
    remaining = dict(values)
    for i in range(first_table):
        raw_line = lines[i]
        stripped = raw_line.lstrip()
        if not stripped or stripped.startswith("#"):
            continue
        for key in list(remaining):
            if re.match(rf"^{re.escape(key)}\s*=", stripped):
                indent = raw_line[: len(raw_line) - len(stripped)]
                nl = "\n" if raw_line.endswith("\n") else ""
                lines[i] = f"{indent}{key} = {_toml_value(remaining.pop(key))}{nl}"
                break
    missing = [f"{key} = {_toml_value(value)}\n" for key, value in remaining.items()]
    if missing:
        if first_table > 0 and not lines[first_table - 1].endswith("\n"):
            lines[first_table - 1] += "\n"
        if first_table == len(lines) and lines and not lines[-1].endswith("\n"):
            lines[-1] += "\n"
        lines[first_table:first_table] = missing
    return "".join(lines)


def _read_kvcat_base(path: str) -> tuple[str, dict]:
    text = read_text_file(path)
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        raise ConfigureError(f"{path}: invalid TOML: {exc}") from exc
    return text, data


def _fp_extras_from_ns(ns: argparse.Namespace) -> dict:
    extras: dict[str, Any] = {}
    quant = getattr(ns, "quant", None)
    if quant is not None:
        extras["quant"] = quant
    hf_raw = getattr(ns, "hf_overrides", None)
    if hf_raw is not None:
        if isinstance(hf_raw, str):
            try:
                hf = json.loads(hf_raw)
            except json.JSONDecodeError as exc:
                raise ConfigureError(f"--hf-overrides: invalid JSON: {exc}") from exc
        else:
            hf = hf_raw
        if not isinstance(hf, dict):
            raise ConfigureError("--hf-overrides: expected JSON object")
        extras["hf_overrides"] = hf
    attn = getattr(ns, "attn_backend", None)
    if attn is not None:
        extras["attn_backend"] = attn
    return extras


def _stored_fp_extras(tier: dict) -> Optional[dict]:
    features = tier.get("features")
    if isinstance(features, dict) and isinstance(features.get("fp_extras"), dict):
        return dict(features["fp_extras"])
    return None


def _compute_model_fp(ns: argparse.Namespace, model_dir: str,
                      extras: dict) -> tuple[str, Optional[dict]]:
    """Compute model_fp and, with --full-hash, the per-shard full hashes."""
    if getattr(ns, "full_hash", False):
        rep = fingerprint.fingerprint_report(
            model_dir, extras=extras, full_hash=True,
        )
        return rep["model_fp"], rep.get("full_hash") or {}
    return fingerprint.compute_fingerprint(model_dir, extras=extras), None


def _plan_kvcat_update(ns: argparse.Namespace, result: dict, out_cfg: dict) -> tuple[Optional[str], list[dict]]:
    warnings: list[dict] = []
    row_bytes = int(result["layout"]["row_bytes"])
    base_path = getattr(ns, "kvcat_base", None)
    out_path = getattr(ns, "kvcat_out", None)
    base_text = ""
    w_avg = float(DEFAULT_KVCAT_W_AVG)
    if base_path:
        base_text, base_data = _read_kvcat_base(base_path)
        if "w_avg_bytes_per_s" in base_data:
            w_avg = _number(base_data["w_avg_bytes_per_s"], "kvcat.w_avg_bytes_per_s", strictly_positive=True)
    rows_per_s = w_avg / row_bytes if row_bytes > 0 else 0.0
    if rows_per_s > 120.0:
        _warn(
            warnings, "TTL_DELETE_RATE", "kvcat.temp_ttl_s",
            f"row rate {rows_per_s:.1f}/s exceeds measured delete rate; "
            f"reduce write budget to {int(119 * row_bytes)}..{int(237 * row_bytes)} B/s",
        )
    if not out_path:
        return None, warnings
    ttl = interim_temp_ttl_s(row_bytes, w_avg, KVCAT_TEMP_GRACE_S)
    out_tier = _find_tier(out_cfg)
    io = out_tier.get("io") if isinstance(out_tier.get("io"), dict) else {}
    values = {
        "s3_bucket": out_tier.get("bucket"),
        "temp_ttl_s": ttl,
        "temp_grace_s": KVCAT_TEMP_GRACE_S,
        "link_bytes_per_s": io.get("link_bytes_per_s", DEFAULT_LINK),
    }
    text = _update_kvcat_text(base_text, values)
    try:
        parsed = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        raise ConfigureError(f"kvcat output invalid TOML: {exc}") from exc
    for key, expected in values.items():
        if key not in parsed or parsed[key] != expected:
            raise ConfigureError(f"kvcat output missing top-level {key}={expected!r}")
    if base_path:
        _, base_data = _read_kvcat_base(base_path)
        if "features" in base_data and parsed.get("features") != base_data["features"]:
            raise ConfigureError("kvcat output altered [features] table")
    return text, warnings


def load_json_file(path: str) -> Any:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            return json.load(fh)
    except (OSError, json.JSONDecodeError) as exc:
        raise ConfigureError(f"{path}: {exc}") from exc


def read_text_file(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            return fh.read()
    except OSError as exc:
        raise ConfigureError(f"{path}: {exc}") from exc


def atomic_write_text(path: str, text: str) -> None:
    directory = os.path.dirname(os.path.abspath(path))
    if not os.path.isdir(directory):
        raise ConfigureError(f"output directory does not exist: {directory}")
    try:
        fd, tmp = tempfile.mkstemp(prefix=".kvs3-configure-", dir=directory)
    except OSError as exc:
        raise ConfigureError(f"cannot create temp file in {directory}: {exc}") from exc
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, path)
        tmp = None
    except OSError as exc:
        raise ConfigureError(f"cannot write {path}: {exc}") from exc
    finally:
        if tmp is not None:
            try:
                os.unlink(tmp)
            except OSError:
                pass


# ---------------------------------------------------------------------------
# Model introspection
# ---------------------------------------------------------------------------
def load_model_config(model_dir: str) -> dict:
    cfg = load_json_file(os.path.join(model_dir, "config.json"))
    if not isinstance(cfg, dict):
        raise ConfigureError("model config.json must be an object")
    return cfg


def has_weight_evidence(model_dir: str) -> bool:
    if os.path.isfile(os.path.join(model_dir, "model.safetensors.index.json")):
        return True
    return any(name.endswith(".safetensors") for name in os.listdir(model_dir))


def _dtype_bytes(config: dict, kv_cache_dtype: str) -> int:
    if kv_cache_dtype in ("fp8", "int8"):
        return 1
    if kv_cache_dtype != "auto":
        raise ConfigureError(f"kv_cache_dtype: unsupported value {kv_cache_dtype!r}")
    raw = config.get("torch_dtype") or config.get("dtype")
    if not isinstance(raw, str):
        raise ConfigureError("config: torch_dtype/dtype is required for kv_cache_dtype=auto")
    name = raw.lower()
    if name.startswith("torch."):
        name = name[6:]
    table = {
        "bfloat16": 2, "float16": 2, "half": 2,
        "float32": 4, "float": 4, "float64": 8, "double": 8,
        "float8_e4m3fn": 1, "int8": 1,
    }
    if name not in table:
        raise ConfigureError(f"config: unsupported dtype {raw!r}")
    return table[name]


def _text_config(config: dict) -> dict:
    tc = config.get("text_config")
    return tc if isinstance(tc, dict) else config


def is_hybrid(config: dict) -> bool:
    layer_types = _text_config(config).get("layer_types")
    if not isinstance(layer_types, list):
        return False
    return any(x in ("full_attention", "attention") for x in layer_types) and any(
        x == "linear_attention" for x in layer_types
    )


def _unsupported_reason(config: dict) -> Optional[str]:
    tc = _text_config(config)
    if tc.get("use_sliding_window") is True:
        return "sliding_window"
    layer_types = tc.get("layer_types")
    if isinstance(layer_types, list):
        if any(x not in ("full_attention", "attention", "linear_attention") for x in layer_types):
            return "hybrid_layer_types"
        if layer_types and all(x == "linear_attention" for x in layer_types):
            return "attention_free"
    model_type = f"{config.get('model_type', '')} {tc.get('model_type', '')}".lower()
    archs = config.get("architectures", [])
    arch_text = " ".join(str(a) for a in archs).lower() if isinstance(archs, list) else ""
    if "mamba" in model_type or "mamba" in arch_text or "ssm" in model_type:
        return "mamba_ssm"
    return None


def derive_b_tok(config: dict, kv_cache_dtype: str = "auto", b_tok_override: Optional[int] = None) -> dict:
    if b_tok_override is not None:
        b = _positive_int(b_tok_override, "b_tok_override")
        return {"b_tok_bytes": b, "source": "override", "arch": "override", "fields_used": [], "warnings": []}
    reason = _unsupported_reason(config)
    if reason is not None:
        raise ConfigureError(
            f"unsupported model architecture ({reason}); pass --b-tok-override or --runtime-log"
        )
    tc = _text_config(config)
    layers = _positive_int(tc.get("num_hidden_layers"), "config.num_hidden_layers")
    dtype_b = _dtype_bytes(tc, kv_cache_dtype)
    warnings: list[dict] = []
    if config.get("quantization_config"):
        _warn(warnings, "WEIGHT_QUANTIZATION_IGNORED_FOR_KV", "config.quantization_config",
              "weight quantization does not change KV bytes when kv_cache_dtype=auto")
    archs = config.get("architectures")
    arch = archs[0] if isinstance(archs, list) and archs else str(config.get("model_type", "unknown"))
    if "kv_lora_rank" in tc or "qk_rope_head_dim" in tc:
        if "kv_lora_rank" not in tc or "qk_rope_head_dim" not in tc:
            raise ConfigureError("MLA config needs both kv_lora_rank and qk_rope_head_dim")
        lora = _positive_int(tc.get("kv_lora_rank"), "config.kv_lora_rank")
        rope = _positive_int(tc.get("qk_rope_head_dim"), "config.qk_rope_head_dim")
        b = layers * (lora + rope) * dtype_b
        fields = ["num_hidden_layers", "kv_lora_rank", "qk_rope_head_dim", "kv_cache_dtype"]
        return {"b_tok_bytes": b, "source": "mla_formula", "arch": arch, "fields_used": fields, "warnings": warnings}
    layer_types = tc.get("layer_types")
    full_layers = layers
    if isinstance(layer_types, list):
        full_layers = sum(1 for x in layer_types if x in ("full_attention", "attention"))
        if full_layers == 0:
            raise ConfigureError("model has no full_attention layers")
        if full_layers != layers:
            _warn(warnings, "HYBRID_LINEAR_ATTENTION_STATE", "config.text_config.layer_types",
                  f"{layers - full_layers} linear_attention layers use recurrent state, not per-token KV; "
                  "b_tok is attention KV only; verify runtime row_bytes")
    heads = _positive_int(tc.get("num_attention_heads"), "config.num_attention_heads")
    kv_raw = tc.get("num_key_value_heads")
    kv_heads = heads if kv_raw is None else _positive_int(kv_raw, "config.num_key_value_heads")
    head_dim_raw = tc.get("head_dim")
    if head_dim_raw is None:
        hidden = _positive_int(tc.get("hidden_size"), "config.hidden_size")
        if hidden % heads != 0:
            raise ConfigureError("config.hidden_size is not divisible by num_attention_heads")
        head_dim = hidden // heads
    else:
        head_dim = _positive_int(head_dim_raw, "config.head_dim")
    b = 2 * full_layers * kv_heads * head_dim * dtype_b
    fields = ["num_hidden_layers", "num_attention_heads", "num_key_value_heads", "head_dim", "kv_cache_dtype"]
    if full_layers != layers:
        fields.append("layer_types")
    return {"b_tok_bytes": b, "source": "gqa_formula", "arch": arch, "fields_used": fields, "warnings": warnings}


def model_max_context(config: dict) -> Optional[int]:
    for cfg in (config, _text_config(config)):
        v = cfg.get("max_position_embeddings")
        if isinstance(v, int) and not isinstance(v, bool) and v > 0:
            return v
    return None


# ---------------------------------------------------------------------------
# Runtime log / calibration
# ---------------------------------------------------------------------------
def _single_value(values: list, name: str):
    if not values:
        return None
    if len(set(values)) > 1:
        raise ConfigureError(f"conflicting {name} values in runtime log: {sorted(set(values))!r}")
    return values[0]


def parse_runtime_log(text: str) -> dict:
    rows = [int(x) for x in re.findall(r"Registering full CPU offload region rank=0 \(row=(\d+), slot=\d+ bytes\)", text)]
    tpc_vals = [int(x) for x in re.findall(r"tokens_per_chunk[=: ]+(\d+)", text)]
    tph_vals = [int(x) for x in re.findall(r"tokens_per_hash[=: ]+(\d+)", text)]
    bpc_vals = [int(x) for x in re.findall(r"blocks_per_chunk[=: ]+(\d+)", text)]
    tp_vals = [int(x) for x in re.findall(r"tp_size[=: ]+(\d+)", text)]
    mla_vals = [x == "true" for x in re.findall(r"mla_single_copy[=: ]+(true|false)", text)]
    gbs_vals = [int(x) for x in re.findall(r"kv lcm block sizes (\d+)", text)]
    row = _single_value(rows, "row_bytes")
    tpc_explicit = _single_value(tpc_vals, "tokens_per_chunk")
    tph = _single_value(tph_vals, "tokens_per_hash")
    bpc = _single_value(bpc_vals, "blocks_per_chunk")
    tp = _single_value(tp_vals, "tp_size")
    mla = _single_value(mla_vals, "mla_single_copy")
    gpu_block_size = _single_value(gbs_vals, "gpu_block_size")
    if row is not None:
        row = _positive_int(row, "runtime row_bytes")
    if gpu_block_size is not None:
        gpu_block_size = _positive_int(gpu_block_size, "runtime gpu_block_size")
    if tpc_explicit is not None:
        tpc = _positive_int(tpc_explicit, "runtime tokens_per_chunk")
    elif tph is not None:
        tph = _positive_int(tph, "runtime tokens_per_hash")
        if bpc is not None:
            bpc = _positive_int(bpc, "runtime blocks_per_chunk")
            tpc = tph * bpc
        else:
            tpc = tph
    else:
        tpc = None
    if tp is not None:
        tp = _positive_int(tp, "runtime tp_size")
    warnings: list[dict] = []
    if row is None:
        _warn(warnings, "RUNTIME_ROW_MISSING", "runtime_log", "no rank=0 offload region line found")
    if tpc is None:
        _warn(warnings, "RUNTIME_TCP_MISSING", "runtime_log", "no tokens_per_chunk/tokens_per_hash line found")
    return {"row_bytes": row, "tokens_per_chunk": tpc, "tp_size": tp,
            "mla_single_copy": mla, "gpu_block_size": gpu_block_size, "warnings": warnings}


def parse_calibration_file(path: str) -> dict:
    data = load_json_file(path)
    if not isinstance(data, dict):
        raise ConfigureError("calibration: expected JSON object")
    if data.get("schema_version") != 1:
        raise ConfigureError("calibration: schema_version must be 1")
    out: dict[str, Any] = {"samples": None, "h2d_bytes_per_s": None, "write_rate_bytes_s": None, "t_fixed_s": None}
    if "h2d_bytes_per_s" in data:
        out["h2d_bytes_per_s"] = _number(data["h2d_bytes_per_s"], "calibration.h2d_bytes_per_s", strictly_positive=True)
    if "write_rate_bytes_s" in data:
        out["write_rate_bytes_s"] = _number(
            data["write_rate_bytes_s"], "calibration.write_rate_bytes_s", strictly_positive=True
        )
    if "t_fixed_s" in data:
        out["t_fixed_s"] = _number(data["t_fixed_s"], "calibration.t_fixed_s", minimum=0.0)
    if "t0_7" in data:
        t07 = data["t0_7"]
        if not isinstance(t07, dict) or not isinstance(t07.get("samples"), list):
            raise ConfigureError("calibration.t0_7.samples must be a list")
        samples = []
        for item in t07["samples"]:
            if not isinstance(item, dict):
                raise ConfigureError("calibration.t0_7.samples entries must be objects")
            length = _positive_int(item.get("length_tokens"), "calibration.t0_7.length_tokens")
            ttft = _number(item.get("ttft_s"), "calibration.t0_7.ttft_s", strictly_positive=True)
            samples.append((length, ttft))
        out["samples"] = samples
    return out


def fit_prefill_cost(calibration: dict, allow_low_samples: bool = False) -> dict:
    samples = calibration.get("samples")
    if not samples:
        raise ConfigureError("calibration: no T0.7 samples")
    groups: dict[int, list[float]] = {}
    for length, ttft in samples:
        groups.setdefault(length, []).append(ttft)
    if len(groups) < 3:
        raise ConfigureError("T0.7 fit needs at least 3 distinct lengths")
    warnings: list[dict] = []
    if len(groups) < 4:
        _warn(warnings, "FIT_SPARSE_LENGTHS", "calibration.t0_7", "fewer than 4 distinct lengths")
    low_samples = False
    for length, vals in sorted(groups.items()):
        if len(vals) < 20:
            if not allow_low_samples:
                raise ConfigureError(f"T0.7 length {length} has {len(vals)} samples (<20)")
            low_samples = True
            _warn(warnings, "LOW_SAMPLE_COUNT", "calibration.t0_7", f"length {length} has {len(vals)} samples (<20)")
    points = [(L, statistics.median(vals)) for L, vals in sorted(groups.items())]
    xs = [L / 1024.0 for L, _ in points]
    ys = [t for _, t in points]
    sxx = sum(x * x for x in xs)
    sx3 = sum(x ** 3 for x in xs)
    sx4 = sum(x ** 4 for x in xs)
    syt = sum(x * y for x, y in zip(xs, ys))
    sx2y = sum(x * x * y for x, y in zip(xs, ys))
    det = sxx * sx4 - sx3 * sx3
    a_scaled = (syt * sx4 - sx2y * sx3) / det
    b_scaled = (sx2y * sxx - syt * sx3) / det
    a = a_scaled / 1024.0
    b = b_scaled / (1024.0 * 1024.0)
    if not (math.isfinite(a) and math.isfinite(b)) or a < 0 or b < 0:
        raise ConfigureError("T0.7 fit produced invalid coefficients")
    ys_mean = statistics.mean(ys)
    preds = [a_scaled * x + b_scaled * x * x for x in xs]
    ss_res = sum((y - pred) ** 2 for y, pred in zip(ys, preds))
    ss_tot = sum((y - ys_mean) ** 2 for y in ys)
    r2 = 1.0 if ss_tot == 0 else 1.0 - ss_res / ss_tot
    if r2 < 0.95:
        raise ConfigureError(f"T0.7 fit R2={r2:.4f} < 0.95")
    return {"a": a, "b": b, "r2": r2, "n_samples": len(samples), "n_lengths": len(groups),
            "source": "calibration", "warnings": warnings, "low_samples": low_samples}


def parse_prefill_cost_arg(text: str) -> dict:
    parts = text.split(",")
    if len(parts) != 2:
        raise ConfigureError("--prefill-cost expects A,B")
    try:
        a = float(parts[0])
        b = float(parts[1])
    except ValueError as exc:
        raise ConfigureError("--prefill-cost expects numeric A,B") from exc
    a = _number(a, "--prefill-cost.a", minimum=0.0)
    b = _number(b, "--prefill-cost.b", minimum=0.0)
    warnings = [{"code": "NO_R2_EVIDENCE", "field": "read_policy.prefill_cost",
                 "message": "prefill cost supplied via CLI without R2 evidence"}]
    return {"a": a, "b": b, "r2": None, "n_samples": 0, "n_lengths": 0,
            "source": "cli", "warnings": warnings, "low_samples": False}


# ---------------------------------------------------------------------------
# Layout / cost / policy
# ---------------------------------------------------------------------------
def choose_block_size(b_tok: int, max_tokens_per_chunk: int = 1024,
                      gpu_block_size: Optional[int] = None) -> tuple[int, int, bool]:
    if max_tokens_per_chunk < 8:
        raise ConfigureError("max_tokens_per_chunk must be >= 8")
    if gpu_block_size is not None:
        gbs = _positive_int(gpu_block_size, "gpu_block_size")
        count = max(1, max_tokens_per_chunk // gbs)
        candidates = [gbs * k for k in range(1, count + 1)]
    else:
        candidates = []
        value = 8
        while value <= max_tokens_per_chunk:
            candidates.append(value)
            value *= 2
    fits = [t for t in candidates if TARGET_ROW_LOW <= b_tok * t <= TARGET_ROW_HIGH]
    if fits:
        tpc = fits[0]
        return tpc, b_tok * tpc, False
    target = math.sqrt(TARGET_ROW_LOW * TARGET_ROW_HIGH)
    tpc = min(candidates, key=lambda t: abs(math.log((b_tok * t) / target)))
    return tpc, b_tok * tpc, True


def resolve_layout(b_tok: int, runtime: Optional[dict], cli_tpc: Optional[int],
                   b_tok_source: str, max_tokens_per_chunk: int = 1024,
                   hybrid: bool = False) -> dict:
    warnings: list[dict] = []
    gpu_bs = runtime.get("gpu_block_size") if runtime else None
    if gpu_bs is not None:
        gpu_bs = _positive_int(gpu_bs, "runtime gpu_block_size")
    chosen, chosen_row, row_warn = choose_block_size(
        b_tok, max_tokens_per_chunk, gpu_bs
    )
    if row_warn:
        kind = "multiple-of-block-size" if gpu_bs is not None else "power-of-two"
        _warn(warnings, "ROW_TARGET_UNREACHABLE", "block_size",
              f"no {kind} chunk in 16-20MiB (chosen {chosen} => {chosen_row} bytes)")
    if cli_tpc is not None:
        cli_tpc = _positive_int(cli_tpc, "tokens_per_chunk")
    rt_tpc = runtime.get("tokens_per_chunk") if runtime else None
    if rt_tpc is not None:
        rt_tpc = _positive_int(rt_tpc, "runtime tokens_per_chunk")
        if cli_tpc is not None and cli_tpc != rt_tpc:
            _warn(warnings, "CLI_TCP_OVERRIDDEN", "tokens_per_chunk",
                  f"runtime tokens_per_chunk={rt_tpc} overrides CLI {cli_tpc}")
        tpc = rt_tpc
        tpc_source = "runtime"
    elif cli_tpc is not None:
        tpc = cli_tpc
        tpc_source = "cli"
    else:
        tpc = chosen
        tpc_source = "derived"
    if gpu_bs is not None and tpc % gpu_bs != 0:
        raise ConfigureError(
            f"tokens_per_chunk={tpc} is not a multiple of runtime GPU KV block size {gpu_bs}"
        )
    if hybrid and gpu_bs is None:
        _warn(warnings, "HYBRID_BLOCK_ALIGNMENT_UNVERIFIED", "layout",
              "hybrid model GPU block size is runtime-derived; pass --runtime-log "
              "or --tokens-per-chunk to ensure the chunk aligns with vLLM's block size")
    row_bytes = b_tok * tpc
    source = b_tok_source
    runtime_checked = False
    rt_row = runtime.get("row_bytes") if runtime else None
    if rt_row is not None:
        rt_row = _positive_int(rt_row, "runtime row_bytes")
        explicit_tpc = rt_tpc is not None or cli_tpc is not None
        if explicit_tpc:
            if rt_row % tpc != 0:
                raise ConfigureError("runtime row_bytes is not divisible by tokens_per_chunk")
            b_rt = rt_row // tpc
            if b_rt != b_tok:
                _warn(warnings, "RUNTIME_ROW_MISMATCH", "row_bytes",
                      f"runtime row implies b_tok={b_rt}, formula gave {b_tok}; using runtime value")
                b_tok = b_rt
                source = "runtime"
            row_bytes = rt_row
            runtime_checked = True
        elif rt_row == row_bytes:
            runtime_checked = True
        else:
            _warn(warnings, "RUNTIME_ROW_MISMATCH_TCP_UNKNOWN", "row_bytes",
                  f"runtime row={rt_row} vs estimated {row_bytes} (tokens_per_chunk unknown)")
    if not (LAYOUT_ROW_LOW <= row_bytes <= LAYOUT_ROW_HIGH):
        _warn(warnings, "ROW_SIZE_OUTSIDE_TARGET", "row_bytes",
              f"row_bytes={row_bytes} is outside 12-24MiB target range")
    return {"tokens_per_chunk": tpc, "block_size": tpc, "row_bytes": row_bytes,
            "b_tok_bytes": b_tok, "b_tok_source": source, "tpc_source": tpc_source,
            "runtime_checked": runtime_checked, "warnings": warnings}


def _round_up_multiple(value: int, multiple: int) -> int:
    if value == 0 or value % multiple == 0:
        return value
    return ((value // multiple) + 1) * multiple


def compute_cost_plan(layout: dict, fit: Optional[dict], *, gamma: float, ttft_budget_s: float,
                      h2d: float, t_fixed_s: float, link_bytes_per_s: int, fleet_size: int,
                      max_context: int, target_context: int, tp_size: int,
                      mla_single_copy: bool) -> dict:
    if fleet_size <= 0:
        raise ConfigureError("fleet_size must be > 0")
    tp_eff = 1 if mla_single_copy else max(1, tp_size)
    b_share = float(link_bytes_per_s) / float(fleet_size)
    tpc = layout["tokens_per_chunk"]
    row_bytes = layout["row_bytes"]
    lengths = sorted({min(L, max_context) for L in (*PLAN_LENGTHS, target_context)})
    points = []
    target_point = None
    for L in lengths:
        chunks = L // tpc
        l_eff = chunks * tpc
        size = chunks * row_bytes
        point = {"L": L, "chunks": chunks, "bytes": size, "t_rec_s": None, "eta_s": None,
                 "b_star_faster": None, "b_star_admit": None, "ttft_viable": None, "budget_viable": None}
        if fit is not None:
            a, b = fit["a"], fit["b"]
            t_rec = a * l_eff + b * (l_eff ** 2)
            h2d_term = size / (tp_eff * h2d)
            eta = t_fixed_s + size / b_share + h2d_term
            denom_fast = t_rec - t_fixed_s - h2d_term
            denom_admit = gamma * t_rec - t_fixed_s - h2d_term
            point.update({
                "t_rec_s": t_rec,
                "eta_s": eta,
                "b_star_faster": (size / denom_fast) if (size > 0 and denom_fast > 0) else None,
                "b_star_admit": (size / denom_admit) if (size > 0 and denom_admit > 0) else None,
                "ttft_viable": eta <= gamma * t_rec,
                "budget_viable": eta <= ttft_budget_s,
            })
        points.append(point)
        if L == target_context:
            target_point = point
    if fit is None:
        recommendation = "unknown"
    elif target_point["ttft_viable"]:
        recommendation = "ttft"
    elif target_point["budget_viable"]:
        recommendation = "throughput"
    else:
        recommendation = "none"
    return {"b_share": b_share, "tp_eff": tp_eff, "points": points,
            "target_context": target_context, "target": target_point,
            "recommendation": recommendation}


def resolve_topology(base_tier: Optional[dict], cli_link: Optional[int], cli_fleet: Optional[int],
                     warnings: list[dict]) -> tuple[int, int]:
    base_io = (base_tier or {}).get("io")
    base_io = base_io if isinstance(base_io, dict) else {}
    link = cli_link if cli_link is not None else base_io.get("link_bytes_per_s")
    fleet = cli_fleet if cli_fleet is not None else base_io.get("fleet_size")
    assumed = False
    if link is None:
        link = DEFAULT_LINK
        assumed = True
    if fleet is None:
        fleet = 1
        assumed = True
    link = _positive_int(link, "link_bytes_per_s")
    fleet = _positive_int(fleet, "fleet_size")
    if assumed:
        _warn(warnings, "TOPOLOGY_ASSUMED", "io", "link_bytes_per_s/fleet_size missing; assumed defaults")
    return link, fleet


def _benchmark_signature(tier: dict) -> bool:
    rp = tier.get("read_policy")
    rp = rp if isinstance(rp, dict) else {}
    br = tier.get("breaker")
    br = br if isinstance(br, dict) else {}
    floor = rp.get("deadline_floor_ms", 0)
    budget = rp.get("ttft_budget_s", 0)
    p99 = br.get("p99_s", 0)
    return bool((isinstance(floor, (int, float)) and floor >= 30000
                 and isinstance(budget, (int, float)) and budget >= 60)
                or (isinstance(p99, (int, float)) and p99 >= 120))


def derive_policy(layout: dict, fit: Optional[dict], *, calibration: Optional[dict],
                  base_tier: Optional[dict], ns: argparse.Namespace, max_context: int,
                  target_context: int, link: int, fleet: int, benchmark_reset: bool,
                  tp_size: int, mla_single_copy: bool) -> tuple[dict, dict, list[dict]]:
    warnings: list[dict] = []
    rp = (base_tier or {}).get("read_policy")
    rp = rp if isinstance(rp, dict) else {}
    wp = (base_tier or {}).get("write_policy")
    wp = wp if isinstance(wp, dict) else {}
    io = (base_tier or {}).get("io")
    io = io if isinstance(io, dict) else {}

    if ns.h2d_bytes_per_s is not None:
        h2d = _number(ns.h2d_bytes_per_s, "--h2d-bytes-per-s", strictly_positive=True)
        _warn(warnings, "H2D_CLI", "read_policy.h2d_bytes_per_s_per_gpu", "H2D supplied via CLI (unverified)")
    elif calibration is not None and calibration.get("h2d_bytes_per_s") is not None:
        h2d = _number(calibration["h2d_bytes_per_s"], "calibration.h2d_bytes_per_s", strictly_positive=True)
    else:
        h2d = float(DEFAULT_H2D)
        _warn(warnings, "H2D_ASSUMED", "read_policy.h2d_bytes_per_s_per_gpu",
              "no measured H2D bandwidth; assuming 15 GB/s")
    if calibration is not None and calibration.get("t_fixed_s") is not None:
        t_fixed = _number(calibration["t_fixed_s"], "calibration.t_fixed_s", minimum=0.0)
    else:
        t_fixed = _number(rp.get("t_fixed_s", 0.05), "read_policy.t_fixed_s", minimum=0.0)
        _warn(warnings, "T_FIXED_ASSUMED", "read_policy.t_fixed_s", "t_fixed_s not calibrated")
    gamma_raw = ns.gamma if ns.gamma is not None else rp.get("gamma", 0.85)
    gamma = _number(gamma_raw, "read_policy.gamma", strictly_positive=True)
    beta = _number(rp.get("deadline_beta", 1.0), "read_policy.deadline_beta", strictly_positive=True)
    gamma_cap = 0.95 * beta
    if gamma > gamma_cap:
        _warn(warnings, "GAMMA_CLAMPED", "read_policy.gamma",
              f"gamma clamped {gamma} -> {gamma_cap} (0.95 * deadline_beta)")
        gamma = gamma_cap
    if ns.ttft_budget_s is not None:
        ttft_budget = _number(ns.ttft_budget_s, "--ttft-budget-s", strictly_positive=True)
    elif benchmark_reset:
        ttft_budget = 10.0
    else:
        ttft_budget = _number(rp.get("ttft_budget_s", 10.0), "read_policy.ttft_budget_s", strictly_positive=True)

    min_load_raw = _nonneg_int(
        ns.min_load_tokens if ns.min_load_tokens is not None else rp.get("min_load_tokens", 2048),
        "read_policy.min_load_tokens",
    )
    min_load = _round_up_multiple(min_load_raw, layout["tokens_per_chunk"])
    if min_load != min_load_raw:
        _warn(warnings, "MIN_LOAD_ROUNDED", "read_policy.min_load_tokens", f"rounded {min_load_raw} -> {min_load}")
    min_store_raw = _nonneg_int(
        ns.min_store_prompt_tokens if ns.min_store_prompt_tokens is not None else wp.get("min_store_prompt_tokens", 2048),
        "write_policy.min_store_prompt_tokens",
    )
    min_store = _round_up_multiple(min_store_raw, layout["tokens_per_chunk"])
    if min_store != min_store_raw:
        _warn(warnings, "MIN_STORE_ROUNDED", "write_policy.min_store_prompt_tokens",
              f"rounded {min_store_raw} -> {min_store}")

    if ns.write_rate_bytes_s is not None:
        raw_write = _number(ns.write_rate_bytes_s, "--write-rate-bytes-s", strictly_positive=True)
        static_write = int(raw_write * 0.8)
        _warn(warnings, "WRITE_RATE_CLI", "write_policy.static_rate_bytes_s", "write rate supplied via CLI")
    elif calibration is not None and calibration.get("write_rate_bytes_s") is not None:
        raw_write = calibration["write_rate_bytes_s"]
        static_write = int(raw_write * 0.8)
        _warn(warnings, "WRITE_RATE_SCALED", "write_policy.static_rate_bytes_s",
              f"scaled calibrated {raw_write} by 0.8")
    else:
        static_write = _positive_int(wp.get("static_rate_bytes_s", DEFAULT_STATIC_WRITE),
                                     "write_policy.static_rate_bytes_s")
        _warn(warnings, "WRITE_RATE_UNMEASURED", "write_policy.static_rate_bytes_s",
              "static write rate not measured; preserving base/default")
    max_pending = _nonneg_int(wp.get("max_pending_bytes", DEFAULT_MAX_PENDING), "write_policy.max_pending_bytes")
    if 0 < max_pending < layout["row_bytes"]:
        _warn(warnings, "MAX_PENDING_BELOW_ROW", "write_policy.max_pending_bytes",
              "max_pending_bytes is smaller than one row")
    base_puts = _positive_int(io.get("max_inflight_puts", 3), "io.max_inflight_puts")
    puts_limit = max(1, min(base_puts, 28 // fleet))
    if puts_limit != base_puts:
        _warn(warnings, "MAX_INFLIGHT_PUTS_REDUCED", "io.max_inflight_puts",
              f"clamped {base_puts} -> {puts_limit} for fleet_size={fleet}")

    cost = compute_cost_plan(layout, fit, gamma=gamma, ttft_budget_s=ttft_budget, h2d=h2d,
                             t_fixed_s=t_fixed, link_bytes_per_s=link, fleet_size=fleet,
                             max_context=max_context, target_context=target_context,
                             tp_size=tp_size, mla_single_copy=mla_single_copy)
    rec = cost["recommendation"]
    target_point = cost["target"]
    if fit is not None and fit.get("source") == "draft":
        mode = "ttft"
    elif ns.read_mode != "auto":
        mode = ns.read_mode
        if fit is not None:
            viable = target_point["ttft_viable"] if mode == "ttft" else target_point["budget_viable"]
            if not viable:
                _warn(warnings, "READ_MODE_INFEASIBLE", "read_policy.mode", f"forced {mode} is not viable at target")
    elif rec == "ttft":
        mode = "ttft"
    elif rec == "throughput":
        mode = "throughput"
        _warn(warnings, "THROUGHPUT_MAY_INCREASE_TTFT", "read_policy.mode",
              "throughput mode may be slower than recompute; benefit is GPU-seconds")
    else:
        mode = "ttft"
        if rec == "none":
            _warn(warnings, "NO_VIABLE_READ_AT_TARGET", "read_policy.mode",
                  "neither TTFT nor budget admission is viable at target context")

    floor_ms: Optional[int] = None
    cap_ms: Optional[int] = None
    if fit is not None:
        chunks_min = min_load // layout["tokens_per_chunk"]
        s_min = chunks_min * layout["row_bytes"]
        floor_raw = 1000.0 * 1.2 * (t_fixed + s_min / cost["b_share"] + s_min / (cost["tp_eff"] * h2d))
        if floor_raw > 50000.0:
            _warn(warnings, "DEADLINE_FLOOR_CLAMPED", "read_policy.deadline_floor_ms", "clamped to 50000ms")
            floor_ms = 50000
        else:
            floor_ms = int(math.ceil(floor_raw))
        l_max_chunks = max_context // layout["tokens_per_chunk"]
        l_max = l_max_chunks * layout["tokens_per_chunk"]
        t_rec_max = fit["a"] * l_max + fit["b"] * l_max * l_max
        cap_raw = int(math.ceil(1000.0 * beta * t_rec_max))
        cap_ms = max(cap_raw, floor_ms)
        if cap_raw < floor_ms:
            _warn(warnings, "DEADLINE_CAP_RAISED_TO_FLOOR", "read_policy.deadline_cap_ms",
                  f"cap raised from {cap_raw} to floor {floor_ms}")
        if cap_ms > 50000:
            cap_ms = 50000
            _warn(warnings, "DEADLINE_CAP_CLAMPED", "read_policy.deadline_cap_ms", "clamped to 50000ms")
        if fit.get("source") == "draft":
            _warn(warnings, "DRAFT_FAIL_CLOSED", "read_policy",
                  "draft config uses prefill_cost=0,0 and mode=ttft so cold admission fails closed")
    policy = {
        "mode": mode, "gamma": gamma, "min_load_tokens": min_load,
        "deadline_beta": beta, "deadline_floor_ms": floor_ms, "deadline_cap_ms": cap_ms,
        "ttft_budget_s": ttft_budget, "t_fixed_s": t_fixed,
        "h2d_bytes_per_s_per_gpu": int(h2d), "min_store_prompt_tokens": min_store,
        "static_rate_bytes_s": static_write, "max_pending_bytes": max_pending,
        "max_inflight_puts": puts_limit,
    }
    return policy, cost, warnings


# ---------------------------------------------------------------------------
# Planning core / generation / validation
# ---------------------------------------------------------------------------
def _apply_infra_overrides(cfg: dict, tier: dict, ns: argparse.Namespace) -> None:
    if ns.bucket:
        tier["bucket"] = ns.bucket
    if ns.endpoint:
        tier["endpoints"] = list(ns.endpoint)
    if ns.catalog_url:
        tier["catalog_url"] = ns.catalog_url
    if ns.credentials_file is not None:
        tier["credentials_file"] = ns.credentials_file
    if getattr(ns, "catalog_token_file", None) is not None:
        tier["catalog_token_file"] = ns.catalog_token_file
    if getattr(ns, "catalog_meta_bucket", None) is not None:
        tier["catalog_meta_bucket"] = ns.catalog_meta_bucket
    if getattr(ns, "weights_version_file", None) is not None:
        tier.setdefault("namespace", {})["weights_version_file"] = ns.weights_version_file
    if getattr(ns, "allow_unclaimed_writes", None) is not None:
        tier.setdefault("write_policy", {})["allow_unclaimed_writes"] = bool(ns.allow_unclaimed_writes)
    io = tier.setdefault("io", {})
    if ns.fleet_size is not None:
        io["fleet_size"] = _positive_int(ns.fleet_size, "--fleet-size")
    if ns.link_bytes_per_s is not None:
        io["link_bytes_per_s"] = _positive_int(ns.link_bytes_per_s, "--link-bytes-per-s")
    if ns.cpu_list is not None:
        io["cpu_list"] = ns.cpu_list


def _find_tier(cfg: dict) -> dict:
    if not isinstance(cfg, dict):
        raise ConfigureError("config must be a JSON object")
    extra = cfg.get("kv_connector_extra_config")
    if not isinstance(extra, dict):
        raise ConfigureError("missing kv_connector_extra_config")
    tiers = extra.get("secondary_tiers")
    if not isinstance(tiers, list):
        raise ConfigureError("missing secondary_tiers")
    for tier in tiers:
        if isinstance(tier, dict) and tier.get("type") == "RustFSKVTier":
            return tier
    raise ConfigureError("no RustFSKVTier secondary tier")


def load_base_template(path: str) -> tuple[dict, dict]:
    cfg = load_json_file(path)
    return cfg, _find_tier(cfg)


def build_plan_core(ns: argparse.Namespace, base_cfg: Optional[dict], base_tier: Optional[dict],
                    *, mode: str, allow_draft: bool = False) -> dict:
    warnings: list[dict] = []
    blockers: list[dict] = []
    model_cfg = load_model_config(ns.model_dir)
    b_info = derive_b_tok(model_cfg, ns.kv_cache_dtype, ns.b_tok_override)
    warnings.extend(b_info["warnings"])
    runtime = None
    if ns.runtime_log:
        runtime = parse_runtime_log(read_text_file(ns.runtime_log))
        warnings.extend(runtime["warnings"])
    hybrid = is_hybrid(model_cfg)
    max_tpc = 4096 if hybrid else 1024
    layout = resolve_layout(b_info["b_tok_bytes"], runtime, ns.tokens_per_chunk, b_info["source"],
                            max_tokens_per_chunk=max_tpc, hybrid=hybrid)
    warnings.extend(layout["warnings"])
    if ns.max_context is not None:
        max_context = _positive_int(ns.max_context, "--max-context")
    else:
        mc = model_max_context(model_cfg)
        if mc is None:
            max_context = 131072
            _warn(warnings, "MAX_CONTEXT_ASSUMED", "max_context", "assuming 131072 tokens")
        else:
            max_context = mc
    if ns.target_context is not None:
        target_context = _positive_int(ns.target_context, "--target-context")
    else:
        target_context = min(32768, max_context)
    if target_context > max_context:
        _warn(warnings, "TARGET_CONTEXT_CLIPPED", "target_context", f"clipped {target_context} -> {max_context}")
        target_context = max_context
    tp_size = ns.tp_size if ns.tp_size is not None else ((runtime or {}).get("tp_size") or 1)
    tp_size = _positive_int(tp_size, "tp_size")
    mla_single_copy = bool(runtime.get("mla_single_copy")) if ns.mla_single_copy is None and runtime else bool(ns.mla_single_copy)
    calibration = parse_calibration_file(ns.calibration) if ns.calibration else None
    fit: Optional[dict] = None
    if ns.prefill_cost:
        fit = parse_prefill_cost_arg(ns.prefill_cost)
        warnings.extend(fit["warnings"])
    elif calibration is not None and calibration.get("samples") is not None:
        fit = fit_prefill_cost(calibration, ns.allow_low_samples)
        warnings.extend(fit["warnings"])
    if fit is None:
        if mode == "generate" and allow_draft:
            fit = {"a": 0.0, "b": 0.0, "r2": None, "n_samples": 0, "n_lengths": 0,
                   "source": "draft", "warnings": [], "low_samples": False}
        else:
            blockers.append({"code": "PREFILL_COST_MISSING", "field": "read_policy.prefill_cost",
                             "message": "provide --calibration with T0.7 samples or --prefill-cost A,B"})
    link, fleet = resolve_topology(base_tier, ns.link_bytes_per_s, ns.fleet_size, warnings)
    benchmark_reset = False
    extra = (base_cfg or {}).get("kv_connector_extra_config")
    if isinstance(extra, dict) and base_tier is not None:
        if extra.get("offload_prompt_only") is True:
            wp = base_tier.get("write_policy")
            if isinstance(wp, dict) and wp.get("session_decode_blocks") is True:
                _warn(warnings, "SESSION_DECODE_CONFLICT", "write_policy.session_decode_blocks",
                      "session_decode_blocks=true conflicts with offload_prompt_only=true")
    if base_tier is not None and _benchmark_signature(base_tier):
        benchmark_reset = True
        _warn(warnings, "BENCHMARK_VALUES_RESET", "breaker/read_policy",
              "benchmark-only values detected in base; resetting to production-derived values")
    policy, cost, policy_warnings = derive_policy(
        layout, fit, calibration=calibration, base_tier=base_tier, ns=ns, max_context=max_context,
        target_context=target_context, link=link, fleet=fleet, benchmark_reset=benchmark_reset,
        tp_size=tp_size, mla_single_copy=mla_single_copy,
    )
    warnings.extend(policy_warnings)
    if fit is None:
        status = "assumed"
    elif fit.get("source") == "draft":
        status = "draft"
    elif any(w["code"] in ASSUMED_CODES for w in warnings):
        status = "assumed"
    else:
        status = "ok"
    fp_extras = _fp_extras_from_ns(ns)
    full_hashes: Optional[dict] = None
    if ns.model_fp:
        if not re.fullmatch(r"[0-9a-fA-F]{16}", ns.model_fp):
            raise ConfigureError("--model-fp must be 16 hex characters")
        if ns.model_fp.lower() in PLACEHOLDER_FPS:
            raise ConfigureError("--model-fp must not be a placeholder value")
        model_fp = ns.model_fp
        fp_source = "cli"
        _warn(warnings, "FP_UNVERIFIED", "namespace.model_fp",
              "explicit --model-fp is not verified against the weights on disk")
    else:
        if not has_weight_evidence(ns.model_dir):
            raise ConfigureError("model directory has no safetensors/index evidence; pass --model-fp explicitly")
        try:
            model_fp, full_hashes = _compute_model_fp(ns, ns.model_dir, fp_extras)
        except (fingerprint.FingerprintError, OSError) as exc:
            raise ConfigureError(str(exc)) from exc
        fp_source = "computed"
    report = {
        "schema_version": 1,
        "status": status,
        "model": {"arch": b_info["arch"], "b_tok_bytes": layout["b_tok_bytes"],
                  "source": layout["b_tok_source"], "fields_used": b_info["fields_used"],
                  "kv_dtype": ns.kv_cache_dtype, "tp_size": tp_size, "mla_single_copy": mla_single_copy},
        "fingerprint": {"value": model_fp, "source": fp_source, "extras": fp_extras,
                        **({"full_hash": full_hashes} if full_hashes is not None else {})},
        "layout": {"tokens_per_chunk": layout["tokens_per_chunk"], "block_size": layout["block_size"],
                   "row_bytes": layout["row_bytes"], "target_range": [LAYOUT_ROW_LOW, LAYOUT_ROW_HIGH],
                   "source": layout["tpc_source"], "runtime_checked": layout["runtime_checked"]},
        "fit": fit if fit is not None else {"a": None, "b": None, "r2": None, "n_samples": 0,
                                            "n_lengths": 0, "source": "missing"},
        "cost": cost,
        "policy": policy,
        "warnings": warnings,
        "blockers": blockers,
        "validation": {"lint_errors": [], "structural_only": False, "errors": []},
        "model_max_context": max_context,
        "target_context": target_context,
    }
    return {"report": report, "layout": layout, "fit": fit, "fingerprint": model_fp,
            "extras": fp_extras, "blockers": blockers}


def apply_plan_to_config(cfg: dict, tier: dict, result: dict) -> dict:
    out = copy.deepcopy(cfg)
    out_tier = _find_tier(out)
    extra = out["kv_connector_extra_config"]
    extra["block_size"] = result["layout"]["block_size"]
    ns_obj = out_tier.setdefault("namespace", {})
    ns_obj["model_fp"] = result["fingerprint"]
    if "extras" in result:
        features_obj = out_tier.setdefault("features", {})
        if isinstance(features_obj, dict):
            features_obj["fp_extras"] = dict(result["extras"])
    rp = out_tier.setdefault("read_policy", {})
    fit = result["fit"]
    policy = result["report"]["policy"]
    rp["mode"] = policy["mode"]
    rp["gamma"] = policy["gamma"]
    rp["min_load_tokens"] = policy["min_load_tokens"]
    rp["deadline_beta"] = policy["deadline_beta"]
    if policy["deadline_floor_ms"] is not None:
        rp["deadline_floor_ms"] = policy["deadline_floor_ms"]
    if policy["deadline_cap_ms"] is not None:
        rp["deadline_cap_ms"] = policy["deadline_cap_ms"]
    rp["ttft_budget_s"] = policy["ttft_budget_s"]
    rp["t_fixed_s"] = policy["t_fixed_s"]
    rp["h2d_bytes_per_s_per_gpu"] = policy["h2d_bytes_per_s_per_gpu"]
    rp["prefill_cost"] = {"a_s_per_tok": fit["a"], "b_s_per_tok2": fit["b"]}
    wp = out_tier.setdefault("write_policy", {})
    wp["min_store_prompt_tokens"] = policy["min_store_prompt_tokens"]
    wp["static_rate_bytes_s"] = policy["static_rate_bytes_s"]
    wp["max_pending_bytes"] = policy["max_pending_bytes"]
    wp.setdefault("allow_unclaimed_writes", False)
    io = out_tier.setdefault("io", {})
    io["max_inflight_puts"] = policy["max_inflight_puts"]
    if _benchmark_signature(tier):
        br = out_tier.setdefault("breaker", {})
        br["p99_s"] = 2.0
    return out


def _credential_state(tier: dict) -> tuple[bool, Optional[dict]]:
    cred_file = tier.get("credentials_file")
    if cred_file is None:
        if os.environ.get("AWS_ACCESS_KEY_ID") and os.environ.get("AWS_SECRET_ACCESS_KEY"):
            return True, None
        return False, {"code": "CREDENTIALS_ENV_MISSING", "field": "credentials_file",
                       "message": "AWS_ACCESS_KEY_ID/SECRET_ACCESS_KEY not set on this host"}
    if os.path.exists(cred_file):
        return True, None
    return False, {"code": "CREDENTIALS_UNVERIFIED", "field": "credentials_file",
                   "message": "credentials_file not present on this host; run lint on the target host"}


def validate_config_for_tool(cfg: dict, tier: Optional[dict] = None) -> dict:
    errors: list[dict] = []
    warnings: list[dict] = []
    if tier is None:
        try:
            tier = _find_tier(cfg)
        except ConfigureError as exc:
            return {"errors": [{"code": "E_BASE_TIER", "field": "secondary_tiers", "message": str(exc)}],
                    "warnings": [], "structural_only": False}
    full, cred_warn = _credential_state(tier)
    if cred_warn is not None:
        warnings.append(cred_warn)
    if full:
        lint_errors = lint_config(cfg)
    else:
        lint_errors = lint_config(cfg, require_credentials_file=False, check_credentials_file=False)
    for err in lint_errors:
        errors.append({"code": "E_LINT", "field": "config", "message": err})
    extra = cfg.get("kv_connector_extra_config")
    if cfg.get("kv_connector") != "OffloadingConnector":
        errors.append({"code": "E_CONNECTOR", "field": "kv_connector", "message": "must be OffloadingConnector"})
    if cfg.get("kv_role") != "kv_both":
        errors.append({"code": "E_KV_ROLE", "field": "kv_role", "message": "must be kv_both"})
    if not isinstance(extra, dict) or extra.get("spec_name") != "TieringOffloadingSpec":
        errors.append({"code": "E_SPEC_NAME", "field": "kv_connector_extra_config.spec_name",
                       "message": "must be TieringOffloadingSpec"})
    eps = tier.get("endpoints", [])
    if isinstance(eps, list):
        for i, ep in enumerate(eps):
            if isinstance(ep, str) and ep.startswith("https://"):
                errors.append({"code": "E_HTTP_SCHEME", "field": f"endpoints[{i}]",
                               "message": "minimal HTTP client only supports http://"})
    ns_obj = tier.get("namespace")
    if isinstance(ns_obj, dict):
        fp_val = ns_obj.get("model_fp")
        if (isinstance(fp_val, str) and (fp_val.lower() in PLACEHOLDER_FPS
                                         or fp_val.startswith("REPLACE_WITH"))):
            errors.append({"code": "E_PLACEHOLDER_MODEL_FP", "field": "namespace.model_fp",
                           "message": "placeholder model_fp must be replaced"})
    for key in RUNTIME_KEYS:
        if key in tier:
            errors.append({"code": "E_RUNTIME_KEY", "field": key,
                           "message": "runtime-injected key must not appear in config JSON"})
    return {"errors": errors, "warnings": warnings, "structural_only": not full, "lint_errors": lint_errors}


# ---------------------------------------------------------------------------
# Reporting / CLI
# ---------------------------------------------------------------------------
def format_bytes(n: Optional[int]) -> str:
    if n is None:
        return "n/a"
    return f"{n} bytes ({n / MIB:.2f} MiB)"


def render_human(report: dict) -> str:
    lines = [f"status: {report['status']}"]
    m = report["model"]
    lines.append(f"model: arch={m['arch']} b_tok={m['b_tok_bytes']} source={m['source']} "
                 f"tp_size={m['tp_size']} mla={m['mla_single_copy']}")
    fp = report["fingerprint"]
    lines.append(f"fingerprint: {fp['value']} ({fp['source']})")
    lay = report["layout"]
    lines.append(f"layout: tokens_per_chunk={lay['tokens_per_chunk']} block_size={lay['block_size']} "
                 f"row_bytes={lay['row_bytes']} ({format_bytes(lay['row_bytes'])}) "
                 f"source={lay['source']} runtime_checked={lay['runtime_checked']}")
    fit = report["fit"]
    if fit.get("a") is None:
        lines.append("fit: missing (T0.7 prefill_cost not calibrated)")
    else:
        lines.append(f"fit: a={fit['a']:.6g} b={fit['b']:.6g} R2={fit['r2']} source={fit['source']}")
    cost = report["cost"]
    lines.append(f"cost: B_share={cost['b_share']:.3g} B/s tp_eff={cost['tp_eff']} recommendation={cost['recommendation']}")
    for p in cost["points"]:
        lines.append(f"  L={p['L']} chunks={p['chunks']} bytes={p['bytes']} T_rec={p['t_rec_s']} "
                     f"ETA={p['eta_s']} B*_faster={p['b_star_faster']} B*_admit={p['b_star_admit']} "
                     f"ttft={p['ttft_viable']} budget={p['budget_viable']}")
    pol = report["policy"]
    lines.append(f"policy: mode={pol['mode']} min_load={pol['min_load_tokens']} "
                 f"min_store={pol['min_store_prompt_tokens']} deadline={pol['deadline_floor_ms']}.."
                 f"{pol['deadline_cap_ms']}ms h2d={pol['h2d_bytes_per_s_per_gpu']} "
                 f"static_write={pol['static_rate_bytes_s']} max_puts={pol['max_inflight_puts']}")
    for w in report.get("warnings", []):
        lines.append(f"warning [{w['code']}] {w.get('field', '')}: {w.get('message', '')}")
    for b in report.get("blockers", []):
        lines.append(f"blocker [{b['code']}] {b.get('field', '')}: {b.get('message', '')}")
    for e in report.get("validation", {}).get("errors", []):
        lines.append(f"error [{e['code']}] {e.get('field', '')}: {e.get('message', '')}")
    return "\n".join(lines) + "\n"


def _write_report(report_path: Optional[str], report: dict) -> None:
    if not report_path:
        return
    text = json.dumps(report, indent=2, ensure_ascii=False, allow_nan=False) + "\n"
    if report_path == "-":
        sys.stdout.write(text)
    else:
        atomic_write_text(report_path, text)


def _check_output_paths(out: str, report: Optional[str],
                        kvcat_out: Optional[str] = None) -> None:
    targets = [("--out", out), ("--report", report), ("--kvcat-out", kvcat_out)]
    stdout_targets = [flag for flag, path in targets if path == "-"]
    if len(stdout_targets) > 1:
        raise ConfigureError(f"{' and '.join(stdout_targets)} cannot both be '-'")
    files = [(flag, path) for flag, path in targets if path and path != "-"]
    for i, (flag_a, path_a) in enumerate(files):
        for flag_b, path_b in files[i + 1:]:
            if os.path.abspath(path_a) == os.path.abspath(path_b):
                raise ConfigureError(f"{flag_a} and {flag_b} must be different files")


def cmd_plan(ns: argparse.Namespace) -> int:
    cfg_copy = None
    tier_copy = None
    if ns.base:
        base_cfg, base_tier = load_base_template(ns.base)
        cfg_copy = copy.deepcopy(base_cfg)
        tier_copy = _find_tier(cfg_copy)
        _apply_infra_overrides(cfg_copy, tier_copy, ns)
    result = build_plan_core(ns, cfg_copy, tier_copy, mode="plan", allow_draft=False)
    report = result["report"]
    if ns.json:
        print(json.dumps(report, indent=2, ensure_ascii=False, allow_nan=False))
    else:
        print(render_human(report), end="")
    return 0


def cmd_generate(ns: argparse.Namespace) -> int:
    _check_output_paths(ns.out, ns.report, getattr(ns, "kvcat_out", None))
    base_cfg, _ = load_base_template(ns.base)
    cfg_copy = copy.deepcopy(base_cfg)
    tier_copy = _find_tier(cfg_copy)
    _apply_infra_overrides(cfg_copy, tier_copy, ns)
    result = build_plan_core(ns, cfg_copy, tier_copy, mode="generate", allow_draft=ns.allow_draft)
    report = result["report"]
    if result["blockers"]:
        _write_report(ns.report, report)
        sys.stderr.write(render_human(report))
        return 1
    out_cfg = apply_plan_to_config(cfg_copy, tier_copy, result)
    kvcat_text, kvcat_warnings = _plan_kvcat_update(ns, result, out_cfg)
    report["warnings"].extend(kvcat_warnings)
    validation = validate_config_for_tool(out_cfg)
    report["validation"] = {"lint_errors": validation["lint_errors"],
                            "structural_only": validation["structural_only"],
                            "errors": validation["errors"]}
    report["warnings"].extend(validation["warnings"])
    if validation["errors"]:
        report["status"] = "invalid"
        _write_report(ns.report, report)
        sys.stderr.write(render_human(report))
        return 1
    text = json.dumps(out_cfg, indent=2, ensure_ascii=False, allow_nan=False) + "\n"
    kvcat_out = getattr(ns, "kvcat_out", None)
    if ns.out != "-" and os.path.exists(ns.out) and not ns.force:
        raise ConfigureError(f"output exists (use --force): {ns.out}")
    if (kvcat_text is not None and kvcat_out and kvcat_out != "-"
            and os.path.exists(kvcat_out) and not ns.force):
        raise ConfigureError(f"output exists (use --force): {kvcat_out}")
    if ns.out == "-":
        sys.stdout.write(text)
    else:
        atomic_write_text(ns.out, text)
    if kvcat_text is not None and kvcat_out:
        if kvcat_out == "-":
            sys.stdout.write(kvcat_text)
        else:
            atomic_write_text(kvcat_out, kvcat_text)
    sys.stderr.write(render_human(report))
    _write_report(ns.report, report)
    return 3 if report["status"] == "draft" else 0


def _compare_cost_coeffs(a1: float, b1: float, a2: float, b2: float) -> bool:
    return math.isclose(a1, a2, rel_tol=1e-3, abs_tol=1e-15) and math.isclose(b1, b2, rel_tol=1e-3, abs_tol=1e-15)


def cmd_check(ns: argparse.Namespace) -> int:
    cfg = load_json_file(ns.config)
    try:
        tier = _find_tier(cfg)
    except ConfigureError as exc:
        report = {"schema_version": 1, "status": "invalid",
                  "errors": [{"code": "E_BASE_TIER", "field": "secondary_tiers", "message": str(exc)}],
                  "warnings": [], "summary": "invalid config"}
        print(json.dumps(report, indent=2) if ns.json else f"invalid: {exc}")
        return 1
    warnings: list[dict] = []
    errors: list[dict] = []
    model_cfg = load_model_config(ns.model_dir)
    b_info = derive_b_tok(model_cfg, ns.kv_cache_dtype, ns.b_tok_override)
    warnings.extend(b_info["warnings"])
    runtime = parse_runtime_log(read_text_file(ns.runtime_log)) if ns.runtime_log else None
    if runtime:
        warnings.extend(runtime["warnings"])
    extra = cfg.get("kv_connector_extra_config")
    extra = extra if isinstance(extra, dict) else {}
    existing_block = extra.get("block_size")
    cli_tpc = existing_block if isinstance(existing_block, int) and not isinstance(existing_block, bool) and existing_block > 0 else None
    hybrid = is_hybrid(model_cfg)
    max_tpc = 4096 if hybrid else 1024
    layout = resolve_layout(b_info["b_tok_bytes"], runtime, cli_tpc, b_info["source"],
                            max_tokens_per_chunk=max_tpc, hybrid=hybrid)
    warnings.extend(layout["warnings"])
    chosen, _, _ = choose_block_size(layout["b_tok_bytes"], max_tpc,
                                     runtime.get("gpu_block_size") if runtime else None)
    if cli_tpc is not None and cli_tpc != chosen:
        _warn(warnings, "BLOCK_SIZE_DIFFERS", "kv_connector_extra_config.block_size",
              f"configured block_size={cli_tpc}, recommended={chosen}")
    stored_extras = _stored_fp_extras(tier)
    cli_extras = _fp_extras_from_ns(ns)
    fp_extras = stored_extras if stored_extras is not None else cli_extras
    if stored_extras is not None and cli_extras != stored_extras:
        _warn(warnings, "FP_EXTRAS_FROM_CONFIG", "features.fp_extras",
              "using fp_extras stored in config; CLI fp options differ")
    full_hashes = None
    if ns.model_fp:
        if not re.fullmatch(r"[0-9a-fA-F]{16}", ns.model_fp):
            raise ConfigureError("--model-fp must be 16 hex characters")
        if ns.model_fp.lower() in PLACEHOLDER_FPS:
            raise ConfigureError("--model-fp must not be a placeholder value")
        expected_fp = ns.model_fp
        _warn(warnings, "FP_UNVERIFIED", "namespace.model_fp",
              "explicit --model-fp is not verified against the weights on disk")
    else:
        if not has_weight_evidence(ns.model_dir):
            raise ConfigureError("model directory has no safetensors/index evidence; pass --model-fp explicitly")
        try:
            expected_fp, full_hashes = _compute_model_fp(ns, ns.model_dir, fp_extras)
        except (fingerprint.FingerprintError, OSError) as exc:
            raise ConfigureError(str(exc)) from exc
    ns_obj = tier.get("namespace")
    actual_fp = ns_obj.get("model_fp") if isinstance(ns_obj, dict) else None
    if actual_fp != expected_fp:
        errors.append({"code": "E_MODEL_FP_MISMATCH", "field": "namespace.model_fp",
                       "message": f"config model_fp={actual_fp!r}, expected {expected_fp}"})
    if ns.base:
        _, base_tier = load_base_template(ns.base)
        if base_tier.get("bucket") != tier.get("bucket"):
            _warn(warnings, "BASE_BUCKET_DIFFERS", "bucket", "base template bucket differs from config")
    validation = validate_config_for_tool(cfg, tier)
    errors.extend(validation["errors"])
    warnings.extend(validation["warnings"])
    if _benchmark_signature(tier):
        _warn(warnings, "BENCHMARK_VALUES_PRESENT", "breaker/read_policy",
              "benchmark-only values present in config")
    calibration = parse_calibration_file(ns.calibration) if ns.calibration else None
    fit = None
    if calibration and calibration.get("samples") is not None:
        fit = fit_prefill_cost(calibration, ns.allow_low_samples)
        warnings.extend(fit["warnings"])
    if not errors:
        parsed = TierConfig.parse(tier, require_credentials_file=False, check_credentials_file=False)
        rp = parsed.read_policy
        io = parsed.io
        pc = rp.prefill_cost
        existing_a = pc.a_s_per_tok
        existing_b = pc.b_s_per_tok2
        cost_fit = None
        if fit is not None:
            if not _compare_cost_coeffs(existing_a, existing_b, fit["a"], fit["b"]):
                errors.append({"code": "E_PREFILL_COST_MISMATCH", "field": "read_policy.prefill_cost",
                               "message": f"config a,b=({existing_a},{existing_b}) vs calibrated ({fit['a']},{fit['b']})"})
            cost_fit = fit
        elif existing_a != 0.0 or existing_b != 0.0:
            cost_fit = {"a": existing_a, "b": existing_b}
        if cost_fit is not None:
            tp_size = ns.tp_size if ns.tp_size is not None else ((runtime or {}).get("tp_size") or 1)
            tp_size = _positive_int(tp_size, "tp_size")
            mla = bool(runtime.get("mla_single_copy")) if ns.mla_single_copy is None and runtime else bool(ns.mla_single_copy)
            max_ctx = ns.max_context if ns.max_context is not None else (model_max_context(model_cfg) or 131072)
            max_ctx = _positive_int(max_ctx, "max_context")
            target = ns.target_context if ns.target_context is not None else min(32768, max_ctx)
            target = _positive_int(target, "target_context")
            if target > max_ctx:
                _warn(warnings, "TARGET_CONTEXT_CLIPPED", "target_context", f"clipped {target} -> {max_ctx}")
                target = max_ctx
            cost = compute_cost_plan(layout, cost_fit, gamma=rp.gamma, ttft_budget_s=rp.ttft_budget_s,
                                     h2d=float(rp.h2d_bytes_per_s_per_gpu), t_fixed_s=rp.t_fixed_s,
                                     link_bytes_per_s=io.link_bytes_per_s, fleet_size=io.fleet_size,
                                     max_context=max_ctx, target_context=target, tp_size=tp_size,
                                     mla_single_copy=mla)
            target_point = cost["target"]
            if target_point.get("b_star_admit") is not None and cost["b_share"] < target_point["b_star_admit"]:
                _warn(warnings, "B_STAR_INFEASIBLE", "read_policy",
                      "B_share is below B*_admit at target context; TTFT benefit not expected")
    if ns.fleet:
        fleet_cfgs = [cfg] + [load_json_file(p) for p in ns.fleet]
        for err in check_fleet(fleet_cfgs):
            errors.append({"code": "E_FLEET", "field": "fleet", "message": err})
    report = {"schema_version": 1, "status": "ok" if not errors else "invalid",
              "model": {"arch": b_info["arch"], "b_tok_bytes": layout["b_tok_bytes"], "source": layout["b_tok_source"]},
              "fingerprint": {"actual": actual_fp, "expected": expected_fp,
                              "extras": fp_extras,
                              **({"full_hash": full_hashes}
                                 if full_hashes is not None else {})},
              "layout": layout, "warnings": warnings, "errors": errors, "fit": fit,
              "summary": f"{len(errors)} error(s), {len(warnings)} warning(s)"}
    if ns.json:
        print(json.dumps(report, indent=2, ensure_ascii=False, allow_nan=False))
    else:
        print(f"status: {report['status']} ({report['summary']})")
        for e in errors:
            print(f"error [{e['code']}] {e.get('field', '')}: {e.get('message', '')}")
        for w in warnings:
            print(f"warning [{w['code']}] {w.get('field', '')}: {w.get('message', '')}")
    return 1 if errors else 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="kvs3-configure")
    sub = parser.add_subparsers(dest="command", required=True)

    def add_model(p: argparse.ArgumentParser) -> None:
        p.add_argument("--model-dir", required=True)
        p.add_argument("--revision", required=True)
        p.add_argument("--quant", required=True)
        p.add_argument("--attn-backend", default="FLASH_ATTN")
        p.add_argument("--hf-overrides", default="{}")
        p.add_argument("--full-hash", action="store_true")
        p.add_argument("--kv-cache-dtype", choices=["auto", "fp8", "int8"], default="auto")
        p.add_argument("--tp-size", type=int, default=None)
        p.add_argument("--mla-single-copy", action="store_true", default=None)
        p.add_argument("--runtime-log", default=None)
        p.add_argument("--calibration", default=None)
        p.add_argument("--model-fp", default=None)
        p.add_argument("--tokens-per-chunk", type=int, default=None)

    def add_planning(p: argparse.ArgumentParser, base_required: bool) -> None:
        p.add_argument("--base", required=base_required, default=None)
        p.add_argument("--b-tok-override", type=int, default=None)
        p.add_argument("--prefill-cost", default=None)
        p.add_argument("--h2d-bytes-per-s", type=float, default=None)
        p.add_argument("--write-rate-bytes-s", type=float, default=None)
        p.add_argument("--link-bytes-per-s", type=int, default=None)
        p.add_argument("--fleet-size", type=int, default=None)
        p.add_argument("--target-context", type=int, default=None)
        p.add_argument("--max-context", type=int, default=None)
        p.add_argument("--read-mode", choices=["auto", "ttft", "throughput"], default="auto")
        p.add_argument("--min-load-tokens", type=int, default=None)
        p.add_argument("--min-store-prompt-tokens", type=int, default=None)
        p.add_argument("--ttft-budget-s", type=float, default=None)
        p.add_argument("--gamma", type=float, default=None)
        p.add_argument("--allow-low-samples", action="store_true")

    p_plan = sub.add_parser("plan")
    add_model(p_plan)
    add_planning(p_plan, base_required=False)
    p_plan.add_argument("--bucket", default=None)
    p_plan.add_argument("--endpoint", action="append", default=None)
    p_plan.add_argument("--catalog-url", default=None)
    p_plan.add_argument("--catalog-token-file", default=None)
    p_plan.add_argument("--catalog-meta-bucket", default=None)
    p_plan.add_argument("--weights-version-file", default=None)
    p_plan.add_argument("--allow-unclaimed-writes", action="store_true", default=None)
    p_plan.add_argument("--credentials-file", default=None)
    p_plan.add_argument("--cpu-list", default=None)
    p_plan.add_argument("--json", action="store_true")

    p_gen = sub.add_parser("generate")
    add_model(p_gen)
    add_planning(p_gen, base_required=True)
    p_gen.add_argument("--bucket", default=None)
    p_gen.add_argument("--endpoint", action="append", default=None)
    p_gen.add_argument("--catalog-url", default=None)
    p_gen.add_argument("--catalog-token-file", default=None)
    p_gen.add_argument("--catalog-meta-bucket", default=None)
    p_gen.add_argument("--weights-version-file", default=None)
    p_gen.add_argument("--allow-unclaimed-writes", action="store_true", default=None)
    p_gen.add_argument("--credentials-file", default=None)
    p_gen.add_argument("--cpu-list", default=None)
    p_gen.add_argument("--out", required=True)
    p_gen.add_argument("--report", default=None)
    p_gen.add_argument("--force", action="store_true")
    p_gen.add_argument("--allow-draft", action="store_true")
    p_gen.add_argument("--kvcat-base", default=None)
    p_gen.add_argument("--kvcat-out", default=None)

    p_chk = sub.add_parser("check")
    add_model(p_chk)
    p_chk.add_argument("--config", required=True)
    p_chk.add_argument("--base", default=None)
    p_chk.add_argument("--fleet", nargs="*", default=[])
    p_chk.add_argument("--b-tok-override", type=int, default=None)
    p_chk.add_argument("--target-context", type=int, default=None)
    p_chk.add_argument("--max-context", type=int, default=None)
    p_chk.add_argument("--allow-low-samples", action="store_true")
    p_chk.add_argument("--json", action="store_true")
    return parser


def main(argv: Optional[list[str]] = None) -> int:
    parser = build_parser()
    ns = parser.parse_args(argv)
    try:
        if ns.command == "plan":
            return cmd_plan(ns)
        if ns.command == "generate":
            return cmd_generate(ns)
        return cmd_check(ns)
    except ConfigureError as exc:
        print(f"configure: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
