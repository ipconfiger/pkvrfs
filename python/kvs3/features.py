"""Tier-side feature container: specs, parsing, dependency evaluation, markdown."""
from __future__ import annotations

import argparse
import difflib
import json
import re
from dataclasses import dataclass
from typing import Any

from .errors import ConfigError


@dataclass(frozen=True)
class Note:
    kind: str  # unknown | clamped
    path: str
    detail: str


@dataclass(frozen=True)
class FeatureSpec:
    name: str
    kind: str                  # bool | enum | int | str | str_list | object
    default: Any
    choices: tuple[str, ...] = ()
    lo: int = 0
    hi: int = 0
    consumer: str = "tier"     # tier | engine | both

    def coerce(self, raw: Any, notes: list[Note]) -> Any:
        path = f"features.{self.name}"
        if self.kind == "bool":
            if not isinstance(raw, bool):
                raise ConfigError(f"{path}: expected bool (got {raw!r})")
            return raw
        if self.kind == "enum":
            if not isinstance(raw, str):
                raise ConfigError(f"{path}: expected string (got {raw!r})")
            if raw not in self.choices:
                notes.append(Note("clamped", path, f"{raw!r} not supported here, using {self.default!r}"))
                return self.default
            return raw
        if self.kind == "int":
            if isinstance(raw, bool) or not isinstance(raw, int):
                raise ConfigError(f"{path}: expected int (got {raw!r})")
            v = min(self.hi, max(self.lo, raw))
            if v != raw:
                notes.append(Note("clamped", path, f"{raw} -> {v}"))
            return v
        if self.kind == "str":
            if not isinstance(raw, str):
                raise ConfigError(f"{path}: expected string (got {raw!r})")
            return raw
        if self.kind == "str_list":
            if not isinstance(raw, list) or any(not isinstance(x, str) for x in raw):
                raise ConfigError(f"{path}: expected list of strings (got {raw!r})")
            return list(raw)
        if self.kind == "object":
            if not isinstance(raw, dict):
                raise ConfigError(f"{path}: expected object (got {raw!r})")
            if self.name == "fp_extras":
                return _coerce_fp_extras(raw, notes)
            return dict(raw)
        raise ConfigError(f"{path}: unsupported feature kind {self.kind!r}")


_FP_EXTRAS_KEYS = {
    "quant": str,
    "hf_overrides": dict,
    "attn_backend": str,
}


def _coerce_fp_extras(raw: dict, notes: list[Note]) -> dict:
    out: dict[str, Any] = {}
    for key, value in raw.items():
        if key not in _FP_EXTRAS_KEYS:
            raise ConfigError(f"features.fp_extras.{key}: unknown key")
        expected = _FP_EXTRAS_KEYS[key]
        if not isinstance(value, expected):
            raise ConfigError(
                f"features.fp_extras.{key}: expected {expected.__name__} (got {value!r})"
            )
        if isinstance(value, dict):
            out[key] = json.loads(json.dumps(value))
        else:
            out[key] = value
    return out


# Registry per design/tier-policy.md §2.3 (R5.0 defaults).
REGISTRY: dict[str, FeatureSpec] = {
    s.name: s
    for s in (
        FeatureSpec("segment_v1_unsafe", "bool", False),
        FeatureSpec("rdma_unsafe", "bool", False),
        FeatureSpec("prefetch_unsafe", "bool", False),
        FeatureSpec("fenced_unversioned_unsafe", "bool", False),
        FeatureSpec("weights_dir", "str", ""),
        FeatureSpec("fp_extras", "object", {}),
        FeatureSpec("fp_verify", "enum", "on", choices=("off", "on", "strict")),
        FeatureSpec("read_exec", "enum", "v1", choices=("v1", "v2"), consumer="both"),
        FeatureSpec("read_stop", "bool", False, consumer="both"),
        FeatureSpec("admission_bw", "enum", "v1", choices=("v1", "v2"), consumer="both"),
        FeatureSpec("endpoint_health", "enum", "observe", choices=("off", "observe", "on"), consumer="engine"),
        FeatureSpec("get_retries", "int", 0, lo=0, hi=3, consumer="engine"),
        FeatureSpec("tentative_wait_ms", "int", 300, lo=0, hi=2000),
        FeatureSpec("rcv_lowat", "bool", False, consumer="engine"),
        FeatureSpec("prefault", "bool", False, consumer="engine"),
        FeatureSpec("cpu_auto_numa", "bool", False, consumer="engine"),
        FeatureSpec("write_partial_grant", "bool", False, consumer="both"),
        FeatureSpec("hot_ready", "bool", False, consumer="engine"),
        FeatureSpec("catalog_urls", "str_list", [], consumer="engine"),
        FeatureSpec("control_tls", "enum", "off", choices=("off", "on"), consumer="engine"),
        FeatureSpec("control_tls_ca", "str", "", consumer="engine"),
        FeatureSpec("log_level", "enum", "info", choices=("debug", "info", "warn", "error"), consumer="both"),
        FeatureSpec("seg2_read", "bool", False, consumer="engine"),
        FeatureSpec("seg2_write", "bool", False, consumer="engine"),
        FeatureSpec("rdma", "enum", "off", choices=("off", "on"), consumer="engine"),
        FeatureSpec("rdma_capi_path", "str", "", consumer="engine"),
        FeatureSpec("rdma_server_timeout_s", "int", 10, lo=1, hi=60, consumer="engine"),
        FeatureSpec("mac_v2", "enum", "off", choices=("off", "write", "require"), consumer="engine"),
        FeatureSpec("mac_key_prev_file", "str", "", consumer="engine"),
    )
}


class Features:
    """Immutable feature value container with attribute and mapping access."""

    __slots__ = ("_vals",)

    def __init__(self, vals: dict[str, Any]):
        object.__setattr__(self, "_vals", dict(vals))

    def __getattr__(self, name: str) -> Any:
        vals = object.__getattribute__(self, "_vals")
        if name in vals:
            return vals[name]
        raise AttributeError(name)

    def __getitem__(self, name: str) -> Any:
        return self._vals[name]

    def __contains__(self, name: object) -> bool:
        return name in self._vals

    def get(self, name: str, default: Any = None) -> Any:
        return self._vals.get(name, default)

    def __setattr__(self, name: str, value: Any) -> None:
        raise AttributeError("Features is immutable")

    def as_dict(self) -> dict[str, Any]:
        return dict(self._vals)

    def engine_values(self) -> dict[str, Any]:
        return {
            name: self._vals[name]
            for name, spec in REGISTRY.items()
            if spec.consumer in ("engine", "both")
        }

    def __repr__(self) -> str:
        return f"Features({self._vals!r})"

    def __eq__(self, other: object) -> bool:
        return isinstance(other, Features) and self._vals == other._vals


def parse_features(raw: Any, notes: list[Note]) -> Features:
    if raw is None:
        raw = {}
    if not isinstance(raw, dict):
        raise ConfigError(f"features: expected object (got {raw!r})")
    vals = {n: (json.loads(json.dumps(s.default)) if isinstance(s.default, (list, dict)) else s.default)
            for n, s in REGISTRY.items()}
    for k, v in raw.items():
        if k == "prefetch_unsafe":
            notes.append(Note(
                "unknown", f"features.{k}",
                "scratch prefetch was removed (DP-17); ignored",
            ))
            continue
        spec = REGISTRY.get(k)
        if spec is None:
            near = difflib.get_close_matches(str(k), REGISTRY, n=1)
            notes.append(Note(
                "unknown",
                f"features.{k}",
                f"did you mean {near[0]}?" if near else "ignored",
            ))
            continue
        vals[k] = spec.coerce(v, notes)
    urls = vals.get("catalog_urls") or []
    if len(urls) > 8:
        raise ConfigError("features.catalog_urls: at most 8 URLs are allowed")
    if len(set(urls)) != len(urls):
        raise ConfigError("features.catalog_urls: URLs must be distinct")
    cat_re = re.compile(r"^https?://[^/\s]+:\d+$")
    for i, url in enumerate(urls):
        if not cat_re.match(url):
            raise ConfigError(f"features.catalog_urls[{i}]: must look like http:// or https:// host:port")
    return Features(vals)


def evaluate_dependencies(
    features: Features,
    notes: list[Note],
    *,
    rdma_mode: str = "http",
    segment_max_chunks: int = 0,
    has_mac_key: bool = False,
) -> Features:
    """Resolve cross-feature dependencies, recording clamped notes on downgrade."""
    vals = features.as_dict()

    def clamp(name: str, value: Any, detail: str) -> None:
        old = vals[name]
        if old != value:
            vals[name] = value
            notes.append(Note("clamped", f"features.{name}", detail or f"{old!r} -> {value!r}"))

    if vals["read_exec"] == "v2" and (rdma_mode != "http" or segment_max_chunks >= 2):
        why = []
        if rdma_mode != "http":
            why.append(f"rdma.mode={rdma_mode}")
        if segment_max_chunks >= 2:
            why.append(f"io.segment_max_chunks={segment_max_chunks}")
        clamp("read_exec", "v1", f"'v2' -> 'v1' ({', '.join(why)})")
    if vals["read_stop"] and vals["read_exec"] != "v2":
        clamp("read_stop", False, "true -> false (read_exec=v1)")
    if vals["admission_bw"] == "v2" and (vals["read_exec"] != "v2" or not vals["read_stop"]):
        why_bw = "read_exec=v1" if vals["read_exec"] != "v2" else "read_stop=false"
        clamp("admission_bw", "v1", f"'v2' -> 'v1' ({why_bw})")
    if vals["seg2_read"] and vals["read_exec"] != "v2":
        clamp("seg2_read", False, "true -> false (read_exec=v1)")
    if vals["seg2_write"] and not vals["seg2_read"]:
        clamp("seg2_write", False, "true -> false (seg2_read=false)")
    if vals["rdma"] == "on" and vals["read_exec"] != "v2":
        clamp("rdma", "off", "'on' -> 'off' (read_exec=v1)")
    if vals["mac_v2"] != "off" and not has_mac_key:
        raise ConfigError("features.mac_v2: write/require requires mac_key_file or KVS3_MAC_KEY")
    return Features(vals)


def _fmt_default(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True)


def markdown() -> str:
    lines = [
        "| 键 | 类型 | 默认值 | 取值 | 消费方 |",
        "|---|---|---|---|---|",
    ]
    for name, spec in REGISTRY.items():
        if spec.choices:
            val = "、".join(f"`{c}`" for c in spec.choices)
        elif spec.kind == "int":
            val = f"{spec.lo}–{spec.hi}"
        elif spec.kind == "str_list":
            val = "[string]"
        elif spec.kind == "object":
            val = "object"
        elif spec.kind == "str":
            val = "string"
        else:
            val = ""
        lines.append(
            f"| `{name}` | {spec.kind} | `{_fmt_default(spec.default)}` | {val} | {spec.consumer} |"
        )
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="python -m kvs3.features")
    parser.add_argument("--markdown", action="store_true", help="print feature table as markdown")
    args = parser.parse_args(argv)
    if args.markdown:
        print(markdown(), end="")
        return 0
    parser.print_help()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
