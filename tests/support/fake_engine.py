"""Fake engine implementations shared by mock and contract test suites.

This module must not import vLLM so it can be imported by the isolated
tests/vllm_contract rootdir as well as the normal test suite.
"""
from __future__ import annotations

import struct
from types import SimpleNamespace


def decode_offsets(offsets):
    if isinstance(offsets, (bytes, bytearray, memoryview)):
        raw = bytes(offsets)
        n = len(raw) // 4
        return list(struct.unpack("<" + "I" * n, raw)) if n else []
    return list(offsets)


class FakeEngine:
    def __init__(self, cfg=None, ns=None, row_bytes=0):
        self.cfg = cfg
        self.ns = ns
        self.row_bytes = row_bytes
        self.ready = True
        self.write_ready_ok = True
        self.present = set()
        self.pending = set()
        self.pending_jobs = {}
        self.absent = set()
        self.stats_data = {"breaker_state": 0, "fenced": 0}
        self.frontier_counts = {}
        self.frontiers = []
        self.contiguous_map = {}
        self.inflight_read = 0
        self.b_share = 1e9
        self.inflight_write = 0
        self.write_tokens_ok = True
        self.gets = []
        self.puts = []
        self.polled = []
        self.released = []
        self.drained = []
        self.awaited = 0
        self.fenced = False
        self.closed = 0
        self.nonehash_checked = []
        self.started = []
        self.taken_absent = []
        self.blocks = {}
        self.probe_runs = None
        self.probe_q = 0
        self.probe_bw = None
        self.probe_flags = 1
        self.admission_calls = []
        self.tentative_rows = 0
        self.tentative_eta_ms = -1
        self.tentative_calls = []
        self.runs = []

    def set_block(self, reason, on):
        self.blocks[reason] = bool(on)

    def start(self, addr, rows, region_len=None):
        self.started.append((addr, rows, region_len))

    def read_ready(self):
        return self.ready

    def write_ready_fn(self):
        return self.write_ready_ok

    # Real tier uses engine.write_ready() as a method; allow callable attribute style:
    def __getattr__(self, name):
        if name == "maybe_present":
            return lambda key: key in self.present
        if name == "maybe_present_for_write":
            return lambda key: key in self.present or key in self.pending
        if name == "is_absent":
            return lambda key: key in self.absent
        if name == "contiguous_present":
            def f(keys, start):
                n = 0
                for k in keys[start:]:
                    if self.contiguous_map.get(k, k in self.present):
                        n += 1
                    else:
                        break
                return n
            return f
        if name == "inflight_read_bytes":
            return lambda: self.inflight_read
        if name == "b_share_bytes_per_s":
            return lambda: self.b_share
        if name == "inflight_write_bytes":
            return lambda: self.inflight_write
        if name == "try_take_write_bytes":
            def f(n):
                if not self.write_tokens_ok:
                    return False
                return True
            return f
        if name == "note_frontier":
            return lambda keys, tag: self.frontiers.append((list(keys), tag))
        if name == "frontier_count":
            return lambda key: self.frontier_counts.get(key, 0)
        if name == "mark_absent":
            return lambda keys: self.taken_absent.extend(keys) or self.absent.update(keys)
        if name == "admission_probe":
            def probe(blob, offsets, start):
                keys = unpack_keys(blob, offsets)
                self.admission_calls.append((keys, start))
                n = len(keys)
                if start >= n:
                    return (0, 0, 0.0, self.probe_flags)
                if self.probe_runs is not None:
                    run = int(self.probe_runs)
                    q = int(self.probe_q)
                    bw = self.b_share if self.probe_bw is None else float(self.probe_bw)
                    return (max(0, min(run, n - start)), q, bw, int(self.probe_flags))
                run = 0
                for k in keys[start:]:
                    if self.contiguous_map.get(k, k in self.present):
                        run += 1
                    else:
                        break
                q = int(self.inflight_read)
                bw = self.b_share if self.probe_bw is None else float(self.probe_bw)
                return (run, q, bw, int(self.probe_flags))
            return probe
        if name == "tentative_probe":
            def tprobe(blob, offsets, start):
                keys = unpack_keys(blob, offsets)
                self.tentative_calls.append((keys, start))
                n = len(keys) - start
                rows = min(int(self.tentative_rows), max(0, n))
                return (max(0, rows), int(self.tentative_eta_ms))
            return tprobe
        if name == "fence_drain":
            def fdrain():
                self.fenced = True
                return self.fence_drain_no
            return fdrain
        raise AttributeError(name)

    def write_ready(self):
        return self.write_ready_ok

    def verify_nonehash(self, nh):
        self.nonehash_checked.append(nh)

    def submit_get(self, job_id, slots, keys, pos, parents, prio, deadline):
        self.gets.append(SimpleNamespace(job_id=job_id, slots=list(slots), keys=list(keys), pos=list(pos),
                                         parents=list(parents), prio=prio, deadline=deadline))

    def submit_put(self, job_id, slots, keys, meta):
        self.puts.append(SimpleNamespace(job_id=job_id, slots=list(slots), keys=list(keys), meta=meta))
        self.pending.update(keys)
        self.pending_jobs[job_id] = list(keys)

    def poll(self):
        out, self.polled = self.polled, []
        for c in out:
            for key in self.pending_jobs.pop(getattr(c, "job_id", None), []):
                self.pending.discard(key)
        return out

    def released_tokens(self):
        out, self.released = self.released, []
        return out

    fence_drain_no = 0

    def drain(self, cancel_queued=True):
        self.drain_args = (cancel_queued,)
        self.drained.append(cancel_queued)

    def await_releases(self):
        self.awaited += 1

    def fence(self):
        self.fenced = True

    def stats(self):
        return dict(self.stats_data)

    def close(self):
        self.closed += 1


def unpack_keys(blob: bytes, offsets) -> list[bytes]:
    vals = decode_offsets(offsets)
    return [blob[vals[i]:vals[i + 1]] for i in range(len(vals) - 1)]


class FakePackedEngine(FakeEngine):
    """FakeEngine exposing the packed FFI API for ZC-7 packed-path tests."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.packed_calls = []

    def present_flags_packed(self, blob, offsets):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("present", keys))
        return bytes(1 if k in self.present else 0 for k in keys)

    def maybe_present_for_write_packed(self, blob, offsets):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("present_write", keys))
        return bytes(1 if (k in self.present or k in self.pending) else 0 for k in keys)

    def is_absent_packed(self, blob, offsets):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("absent", keys))
        return bytes(1 if k in self.absent else 0 for k in keys)

    def contiguous_present_packed(self, blob, offsets, start):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("contiguous", keys, start))
        n = 0
        for k in keys[start:]:
            if self.contiguous_map.get(k, k in self.present):
                n += 1
            else:
                break
        return n

    def mark_absent_packed(self, blob, offsets):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("mark_absent", keys))
        self.taken_absent.extend(keys)
        self.absent.update(keys)

    def note_frontier_packed(self, blob, offsets, req_tag):
        keys = unpack_keys(blob, offsets)
        self.packed_calls.append(("note_frontier", keys, req_tag))
        self.frontiers.append((list(keys), req_tag))


class FakeTypedEngine(FakeEngine):
    """FakeEngine exposing the typed PUT metadata FFI."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.puts_typed = []

    def submit_put_typed(self, job_id, slots, keys, pos, parents, cls):
        self.puts_typed.append(SimpleNamespace(
            job_id=job_id, slots=list(slots), keys=list(keys), pos=list(pos),
            parents=list(parents), cls=cls))
        self.pending.update(keys)
        self.pending_jobs[job_id] = list(keys)


class FakePackedGetEngine(FakeEngine):
    """FakeEngine exposing the packed GET FFI (arena blobs + offsets)."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.packed_gets = []

    def submit_get_packed(self, job_id, slots, keys_blob, keys_offsets, pos,
                          parents_blob, parents_offsets, prio, deadline):
        keys = unpack_keys(keys_blob, keys_offsets)
        parents = unpack_keys(parents_blob, parents_offsets)
        self.packed_gets.append(SimpleNamespace(
            job_id=job_id, slots=list(slots), keys=keys, keys_blob=keys_blob,
            key_offsets=list(keys_offsets), pos=list(pos), parents=parents,
            parents_blob=parents_blob, parent_offsets=list(parents_offsets),
            prio=prio, deadline=deadline))


class FakeRunEngine(FakeEngine):
    """FakeEngine exposing the DP-16 contiguous run FFI."""

    def submit_get_run(self, job_id, slots_blob, keys_blob, stride, first_idx,
                       parent0, prio, deadline):
        n_slots = len(slots_blob) // 4
        slots = list(struct.unpack("<" + "i" * n_slots, bytes(slots_blob))) if n_slots else []
        n_keys = len(keys_blob) // stride if stride else 0
        keys = [bytes(keys_blob[i * stride:(i + 1) * stride]) for i in range(n_keys)]
        positions = [(int(first_idx) + i + 1) * 4 for i in range(n_keys)]
        parents = [bytes(parent0)] + keys[:-1] if n_keys else []
        self.runs.append(SimpleNamespace(
            op="get", job_id=job_id, slots=slots, keys=keys, pos=positions,
            parents=parents, first_idx=first_idx, parent0=bytes(parent0),
            prio=prio, deadline=deadline))
        self.gets.append(SimpleNamespace(
            job_id=job_id, slots=slots, keys=keys, pos=positions,
            parents=parents, prio=prio, deadline=deadline))

    def submit_put_run(self, job_id, slots_blob, keys_blob, stride, first_idx,
                       parent0, cls):
        n_slots = len(slots_blob) // 4
        slots = list(struct.unpack("<" + "i" * n_slots, bytes(slots_blob))) if n_slots else []
        n_keys = len(keys_blob) // stride if stride else 0
        keys = [bytes(keys_blob[i * stride:(i + 1) * stride]) for i in range(n_keys)]
        positions = [(int(first_idx) + i + 1) * 4 for i in range(n_keys)]
        parents = [bytes(parent0)] + keys[:-1] if n_keys else []
        self.runs.append(SimpleNamespace(
            op="put", job_id=job_id, slots=slots, keys=keys, pos=positions,
            parents=parents, first_idx=first_idx, parent0=bytes(parent0), cls=cls))
        import json as _json
        meta = _json.dumps([
            {"key": k.hex(), "pos": p, "parent": "-", "class": cls}
            for k, p in zip(keys, positions)
        ])
        self.puts.append(SimpleNamespace(
            job_id=job_id, slots=slots, keys=keys, meta=meta))
        self.pending.update(keys)
        self.pending_jobs[job_id] = list(keys)

