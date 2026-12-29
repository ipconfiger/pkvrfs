"""Packed key FFI helpers (ZC-7) with per-key fallback for older native builds."""
from __future__ import annotations

from typing import Any


def encode_keys(keys: list[bytes]) -> tuple[bytes, list[int]]:
    if not keys:
        return b"", [0]
    blob = b"".join(bytes(k) for k in keys)
    offsets = [0]
    total = 0
    for k in keys:
        total += len(k)
        offsets.append(total)
    return blob, offsets


def offsets_bytes(offsets: list[int]) -> bytes:
    import struct
    return struct.pack("<" + "I" * len(offsets), *[int(x) for x in offsets])


def decode_offsets(offsets: Any) -> list[int]:
    if isinstance(offsets, (bytes, bytearray, memoryview)):
        import array
        raw = bytes(offsets)
        return list(array.array("I", raw))
    return [int(x) for x in offsets]


def encode_keys_bytes(keys: list[bytes]) -> tuple[bytes, bytes]:
    blob, offsets = encode_keys(keys)
    return blob, offsets_bytes(offsets)


def _has_packed(engine: Any, name: str) -> bool:
    return hasattr(engine, name)


def _flags(engine: Any, keys: list[bytes], packed_name: str, fallback_name: str) -> list[bool]:
    if not keys:
        return []
    if _has_packed(engine, packed_name):
        blob, offsets = encode_keys(keys)
        raw = getattr(engine, packed_name)(blob, offsets)
        return [bool(x) for x in bytes(raw)]
    fn = getattr(engine, fallback_name)
    return [bool(fn(k)) for k in keys]


def present_flags(engine: Any, keys: list[bytes]) -> list[bool]:
    return _flags(engine, keys, "present_flags_packed", "maybe_present")


def maybe_present_for_write(engine: Any, keys: list[bytes]) -> list[bool]:
    return _flags(engine, keys, "maybe_present_for_write_packed", "maybe_present_for_write")


def is_absent(engine: Any, keys: list[bytes]) -> list[bool]:
    return _flags(engine, keys, "is_absent_packed", "is_absent")


def contiguous_present_blob(engine: Any, blob: bytes, offsets: list[int], start: int) -> int:
    if _has_packed(engine, "contiguous_present_packed"):
        return int(engine.contiguous_present_packed(blob, offsets, int(start)))
    keys = [blob[offsets[i]:offsets[i + 1]] for i in range(len(offsets) - 1)]
    return int(engine.contiguous_present(keys, int(start)))


def contiguous_present(engine: Any, keys: list[bytes], start: int) -> int:
    blob, offsets = encode_keys(keys)
    return contiguous_present_blob(engine, blob, offsets, start)


def mark_absent(engine: Any, keys: list[bytes]) -> None:
    if not keys:
        return
    if _has_packed(engine, "mark_absent_packed"):
        blob, offsets = encode_keys(keys)
        engine.mark_absent_packed(blob, offsets)
        return
    engine.mark_absent(list(keys))


def note_frontier(engine: Any, keys: list[bytes], req_tag: str) -> None:
    if not keys:
        return
    if _has_packed(engine, "note_frontier_packed"):
        blob, offsets = encode_keys(keys)
        engine.note_frontier_packed(blob, offsets, req_tag)
        return
    engine.note_frontier(list(keys), req_tag)
