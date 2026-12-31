"""kvs3-fingerprint: deterministic content-based model fingerprint (v2)."""
from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import struct
import sys
from typing import Any, Optional

SAMPLE = 4096
MERGE_GAP = 64 << 10
MAX_READ = 1 << 20
HEADER_LIMIT = 100_000_000
FP_EXTRAS_KEYS = {"quant": str, "hf_overrides": dict, "attn_backend": str}


class FingerprintError(ValueError):
    """Raised when model files cannot be fingerprinted."""


def canonical_json(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def _validate_extras(extras: Any) -> dict:
    if extras is None:
        return {}
    if not isinstance(extras, dict):
        raise FingerprintError(f"fp_extras: expected object (got {extras!r})")
    out: dict[str, Any] = {}
    for key, value in extras.items():
        if key not in FP_EXTRAS_KEYS:
            raise FingerprintError(f"fp_extras.{key}: unknown key")
        expected = FP_EXTRAS_KEYS[key]
        if not isinstance(value, expected):
            raise FingerprintError(
                f"fp_extras.{key}: expected {expected.__name__} (got {value!r})"
            )
        out[key] = value if not isinstance(value, dict) else json.loads(json.dumps(value))
    return out


def _file_sha(path: str) -> bytes:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(MAX_READ), b""):
            h.update(chunk)
    return h.digest()


def _header(fd: int, size: int, label: str) -> tuple[int, bytes, list[tuple[int, int, str]]]:
    raw_len = os.pread(fd, 8, 0)
    if len(raw_len) != 8:
        raise FingerprintError(f"{label}: truncated safetensors header length")
    n = int.from_bytes(raw_len, "little")
    if not 2 <= n <= min(HEADER_LIMIT, size - 8):
        raise FingerprintError(f"{label}: invalid safetensors header length {n}")
    raw = os.pread(fd, n, 8)
    if len(raw) != n:
        raise FingerprintError(f"{label}: truncated safetensors header")
    try:
        parsed = json.loads(raw)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise FingerprintError(f"{label}: invalid safetensors header JSON: {exc}") from exc
    if not isinstance(parsed, dict):
        raise FingerprintError(f"{label}: invalid safetensors header object")
    tensors: list[tuple[int, int, str]] = []
    data_len = size - 8 - n
    for name, t in parsed.items():
        if name == "__metadata__":
            continue
        if not isinstance(t, dict) or "data_offsets" not in t:
            raise FingerprintError(f"{label}: tensor {name!r} missing data_offsets")
        offs = t["data_offsets"]
        if (not isinstance(offs, list) or len(offs) != 2
                or any(isinstance(x, bool) or not isinstance(x, int) for x in offs)):
            raise FingerprintError(f"{label}: tensor {name!r} invalid data_offsets")
        b, e = offs
        if not 0 <= b <= e <= data_len:
            raise FingerprintError(f"{label}: tensor {name!r} out of range")
        tensors.append((b, e, str(name)))
    return n, raw, sorted(tensors, key=lambda x: (x[0], x[2]))


def _tensor_segments(tlen: int) -> list[tuple[int, int]]:
    if tlen <= 3 * SAMPLE:
        return [(0, tlen)]
    m = (tlen - SAMPLE) // 2
    return [(0, SAMPLE), (m, SAMPLE), (tlen - SAMPLE, SAMPLE)]


def _tensor_samples(fd: int, data_start: int, tensors: list[tuple[int, int, str]]) -> list[bytes]:
    # Collect sample segments and merge nearby reads (<=64 KiB gap, <=1 MiB each).
    segs: list[tuple[int, int, int, int, bool]] = []  # abs_off, len, tensor_idx, order, is_tail
    for idx, (b, e, _name) in enumerate(tensors):
        tlen = e - b
        positions = _tensor_segments(tlen)
        # Mark tail to preserve order; for short tensors all data is one segment.
        for order, (rel, length) in enumerate(positions):
            segs.append((data_start + b + rel, length, idx, order, False))
    if not segs:
        return [hashlib.sha256(b"").digest() for _ in tensors]
    segs.sort(key=lambda x: (x[0], x[1]))
    runs: list[list[tuple[int, int, int, int]]] = []
    run_start = segs[0][0]
    run_end = segs[0][0] + segs[0][1]
    run_items = [(segs[0][2], segs[0][3], segs[0][0], segs[0][1])]
    for off, length, idx, order, _ in segs[1:]:
        end = off + length
        if off - run_end <= MERGE_GAP and max(run_end, end) - run_start <= MAX_READ:
            run_items.append((idx, order, off, length))
            run_end = max(run_end, end)
        else:
            runs.append(run_items)
            run_start, run_end = off, end
            run_items = [(idx, order, off, length)]
    runs.append(run_items)

    parts: list[list[tuple[int, bytes]]] = [[] for _ in tensors]
    for items in runs:
        off0 = min(x[2] for x in items)
        end0 = max(x[2] + x[3] for x in items)
        buf = os.pread(fd, end0 - off0, off0)
        for idx, order, off, length in items:
            sl = buf[off - off0: off - off0 + length]
            parts[idx].append((order, sl))
    out: list[bytes] = []
    for idx in range(len(tensors)):
        ordered = sorted(parts[idx], key=lambda x: x[0])
        h = hashlib.sha256()
        for _order, data in ordered:
            h.update(data)
        out.append(h.digest())
    return out


def _window_digest(fd: int, size: int) -> bytes:
    """Digest of 64 equally spaced 64 KiB windows (fallback formats)."""
    window = 64 << 10
    count = 64
    h = hashlib.sha256()
    if size <= window:
        if size:
            h.update(os.pread(fd, size, 0))
        return h.digest()
    span = size - window
    for i in range(count):
        off = (i * span) // (count - 1)
        h.update(os.pread(fd, window, off))
    return h.digest()


def _shard_record(path: str, name: str, full_hashes: Optional[dict]) -> bytes:
    size = os.path.getsize(path)
    fd = os.open(path, os.O_RDONLY)
    try:
        if full_hashes is not None:
            h = hashlib.sha256()
            with open(path, "rb") as fh:
                for chunk in iter(lambda: fh.read(MAX_READ), b""):
                    h.update(chunk)
            full_hashes[name] = h.hexdigest()
        n, raw, tensors = _header(fd, size, name)
        samples = _tensor_samples(fd, 8 + n, tensors)
        name_b = name.encode("utf-8")
        if len(name_b) > 0xFFFF:
            raise FingerprintError(f"{name}: shard name too long")
        out = bytearray()
        out += struct.pack("<H", len(name_b)) + name_b
        out += struct.pack("<Q", size)
        out += struct.pack("<Q", n)
        out += hashlib.sha256(raw).digest()
        out += struct.pack("<I", len(tensors))
        for (b, e, tname), sample in zip(tensors, samples):
            tnb = tname.encode("utf-8")
            if len(tnb) > 0xFFFF:
                raise FingerprintError(f"{name}: tensor name too long")
            out += struct.pack("<H", len(tnb)) + tnb
            out += struct.pack("<Q", b) + struct.pack("<Q", e)
            out += sample
        return bytes(out)
    finally:
        os.close(fd)


def _fallback_record(path: str, name: str, full_hashes: Optional[dict]) -> bytes:
    size = os.path.getsize(path)
    fd = os.open(path, os.O_RDONLY)
    try:
        if full_hashes is not None:
            h = hashlib.sha256()
            with open(path, "rb") as fh:
                for chunk in iter(lambda: fh.read(MAX_READ), b""):
                    h.update(chunk)
            full_hashes[name] = h.hexdigest()
        name_b = name.encode("utf-8")
        if len(name_b) > 0xFFFF:
            raise FingerprintError(f"{name}: shard name too long")
        out = bytearray()
        out += struct.pack("<H", len(name_b)) + name_b
        out += struct.pack("<Q", size)
        out += _window_digest(fd, size)
        out += struct.pack("<I", 0xFFFFFFFF)
        return bytes(out)
    finally:
        os.close(fd)


def _content_digest(model_dir: str, workers: int = 16,
                    full_hashes: Optional[dict] = None) -> bytes:
    if not os.path.isdir(model_dir):
        raise FingerprintError(f"{model_dir}: model directory not found")
    try:
        entries = sorted(os.listdir(model_dir), key=lambda x: x.encode("utf-8"))
    except OSError as exc:
        raise FingerprintError(f"{model_dir}: cannot list model directory: {exc}") from exc
    safetensors = [e for e in entries if e.endswith(".safetensors")
                   and os.path.isfile(os.path.join(model_dir, e))]
    index_path = os.path.join(model_dir, "model.safetensors.index.json")
    index_digest = hashlib.sha256(b"").digest()
    if os.path.isfile(index_path):
        try:
            index_digest = _file_sha(index_path)
            with open(index_path, "r", encoding="utf-8") as fh:
                idx = json.load(fh)
        except (OSError, json.JSONDecodeError) as exc:
            raise FingerprintError(f"{index_path}: invalid index JSON: {exc}") from exc
        weight_map = idx.get("weight_map") if isinstance(idx, dict) else None
        if isinstance(weight_map, dict):
            for shard in sorted({str(v) for v in weight_map.values()}):
                if not os.path.isfile(os.path.join(model_dir, shard)):
                    raise FingerprintError(
                        f"{index_path}: missing shard {shard!r} referenced by index"
                    )
    config_path = os.path.join(model_dir, "config.json")
    try:
        config_digest = _file_sha(config_path) if os.path.isfile(config_path) else bytes(32)
    except OSError as exc:
        raise FingerprintError(f"{config_path}: {exc}") from exc

    fallback = False
    shards = safetensors
    if not shards:
        shards = [e for e in entries
                  if e.endswith((".bin", ".pt", ".gguf"))
                  and os.path.isfile(os.path.join(model_dir, e))]
        fallback = bool(shards)

    def build(name: str) -> bytes:
        path = os.path.join(model_dir, name)
        try:
            if fallback:
                return _fallback_record(path, name, full_hashes)
            return _shard_record(path, name, full_hashes)
        except FingerprintError:
            raise
        except OSError as exc:
            raise FingerprintError(f"{path}: {exc}") from exc

    if shards:
        max_workers = max(1, min(int(workers or 1), len(shards)))
        if max_workers == 1:
            records = [build(name) for name in shards]
        else:
            with concurrent.futures.ThreadPoolExecutor(max_workers=max_workers) as pool:
                records = list(pool.map(build, shards))
    else:
        records = []

    h = hashlib.sha256()
    h.update(b"kvs3-weights-fp\0v2\0")
    h.update(config_digest)
    h.update(index_digest)
    h.update(struct.pack("<I", len(shards)))
    for rec in records:
        h.update(rec)
    return h.digest()


def content_digest(model_dir: str, workers: int = 16) -> bytes:
    return _content_digest(model_dir, workers)


def model_fp(content: bytes, extras: dict) -> str:
    extras = _validate_extras(extras)
    h = hashlib.sha256()
    h.update(b"kvs3-model-fp\0v2\0")
    h.update(content)
    h.update(hashlib.sha256(canonical_json(extras).encode("utf-8")).digest())
    return h.hexdigest()[:16]


def fingerprint_report(model_dir: str, extras: Optional[dict] = None, *,
                       workers: int = 16, full_hash: bool = False) -> dict:
    extras = _validate_extras(extras or {})
    full: Optional[dict] = {} if full_hash else None
    content = _content_digest(model_dir, workers=workers, full_hashes=full)
    out = {
        "model_fp": model_fp(content, extras),
        "content": content.hex(),
        "fp_extras": extras,
    }
    if full is not None:
        out["full_hash"] = full
    return out


def _legacy_extras(quant: Optional[str], hf_overrides: Any,
                   attn_backend: Optional[str]) -> dict:
    extras: dict[str, Any] = {}
    if quant is not None:
        extras["quant"] = quant
    if hf_overrides is not None:
        if isinstance(hf_overrides, str):
            try:
                parsed = json.loads(hf_overrides)
            except json.JSONDecodeError as exc:
                raise FingerprintError(f"hf_overrides: invalid JSON: {exc}") from exc
        else:
            parsed = hf_overrides
        if not isinstance(parsed, dict):
            raise FingerprintError("hf_overrides: expected JSON object")
        extras["hf_overrides"] = parsed
    if attn_backend is not None:
        extras["attn_backend"] = attn_backend
    return extras


def compute_fingerprint(model_dir: str, revision: Optional[str] = None,
                        quant: Optional[str] = None, hf_overrides: Any = None,
                        attn_backend: Optional[str] = None,
                        full_hash: bool = False, *, extras: Optional[dict] = None,
                        workers: int = 16) -> str:
    """Backward-compatible helper; revision is accepted but no longer used.

    full_hash still returns only model_fp; callers that need the per-shard
    hashes must use fingerprint_report(). The flag is honoured here so the
    computation is not silently skipped.
    """
    del revision  # revision metadata is not part of the content fingerprint
    if extras is None:
        extras = _legacy_extras(quant, hf_overrides, attn_backend)
    report = fingerprint_report(model_dir, extras, workers=workers, full_hash=full_hash)
    return report["model_fp"]


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="kvs3-fingerprint")
    parser.add_argument("--model", required=True)
    parser.add_argument("--revision", default=None,
                        help="deprecated and ignored; fingerprint is content-based")
    parser.add_argument("--quant", default=None)
    parser.add_argument("--hf-overrides", default=None)
    parser.add_argument("--attn-backend", default=None)
    parser.add_argument("--extras", default=None,
                        help="JSON object with quant, hf_overrides, attn_backend")
    parser.add_argument("--full-hash", action="store_true")
    parser.add_argument("--workers", type=int, default=16)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    if args.revision is not None:
        print("kvs3-fingerprint: warning: --revision is deprecated and ignored",
              file=sys.stderr)
    try:
        extras: dict[str, Any] = {}
        if args.extras is not None:
            try:
                parsed = json.loads(args.extras)
            except json.JSONDecodeError as exc:
                raise FingerprintError(f"--extras: invalid JSON: {exc}") from exc
            if not isinstance(parsed, dict):
                raise FingerprintError("--extras: expected JSON object")
            extras.update(parsed)
        legacy = _legacy_extras(args.quant, args.hf_overrides, args.attn_backend)
        extras.update(legacy)
        if args.workers < 1:
            raise FingerprintError("--workers must be >= 1")
        report = fingerprint_report(
            args.model, extras, workers=args.workers, full_hash=args.full_hash
        )
    except (FingerprintError, OSError, ValueError) as exc:
        print(f"kvs3-fingerprint: {exc}", file=sys.stderr)
        return 2
    if args.json:
        print(json.dumps(report, sort_keys=True, ensure_ascii=False, allow_nan=False))
    else:
        print(report["model_fp"])
        if args.full_hash:
            for name in sorted(report.get("full_hash", {})):
                print(f"{report['full_hash'][name]}  {name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
