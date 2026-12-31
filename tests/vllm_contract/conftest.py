"""Isolated real vLLM 0.35.0 contract suite configuration."""
from __future__ import annotations

import json
import os
import sys
import time
import urllib.request
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import pytest

ROOT = Path(__file__).resolve().parents[2]
_HERE = Path(__file__).resolve().parent
for _p in (ROOT, ROOT / "tests", _HERE):
    s = str(_p)
    if s not in sys.path:
        sys.path.insert(0, s)

pytest_plugins = ["support.redlist"]


def _reject_mock_vllm_early() -> None:
    # Fail before collecting tests if the mock directory was put on sys.path.
    import vllm
    assert vllm.__file__ is not None
    assert "mock_vllm" not in str(vllm.__file__), \
        f"mock_vllm was imported instead of real vLLM: {vllm.__file__}"


_reject_mock_vllm_early()

# Explicit static import so ci/vllm_symbols.py --check-used / --write-used
# records the dynamically-imported real stats class (C260).
from vllm.distributed.kv_transfer.kv_connector.v1.offloading.metrics import (  # noqa: E402,F401
    OffloadingConnectorStats as _RealOffloadingConnectorStats,
)

import driver as drv  # noqa: E402


def pytest_addoption(parser):
    group = parser.getgroup("vllm contract")
    group.addoption("--engine", action="store", default="both",
                    choices=("fake", "native", "both"),
                    help="engine backend(s) to exercise")
    group.addoption("--row", action="store", type=int, default=4096,
                    help="default primary row size in bytes")
    group.addoption("--rows", action="store", type=int, default=64,
                    help="default number of primary rows")
    group.addoption("--tpc", action="store", type=int, default=64,
                    help="default tokens per chunk/block")


def _selected_engines(config) -> list[str]:
    opt = config.getoption("engine")
    if opt == "both":
        return ["fake", "native"]
    return [opt]


def pytest_generate_tests(metafunc):
    if "engine_kind" in metafunc.fixturenames:
        engines = _selected_engines(metafunc.config)
        metafunc.parametrize("engine_kind", engines)


@pytest.fixture(scope="session", autouse=True)
def real_vllm():
    import vllm
    from vllm.v1.kv_offload.tiering.base import SecondaryTierManager
    from vllm.v1.core.kv_cache_utils import init_none_hash
    from vllm.utils.hashing import sha256_cbor
    from kvs3.vllm_tier import RustFSKVTier
    assert vllm.__file__ is not None
    assert "mock_vllm" not in str(vllm.__file__)
    assert vllm.__version__.split("+")[0] == "0.35.0"
    assert SecondaryTierManager in RustFSKVTier.__mro__
    init_none_hash(sha256_cbor)


@pytest.fixture(scope="session")
def contract_opts(request):
    return SimpleNamespace(
        row=int(request.config.getoption("row")),
        rows=int(request.config.getoption("rows")),
        tpc=int(request.config.getoption("tpc")),
    )


@pytest.fixture(scope="session")
def native_services(tmp_path_factory):
    from support.harness import KVCat, MockS3, write_creds
    base = tmp_path_factory.mktemp("vllm-contract-services")
    s3 = MockS3()
    kv = None
    try:
        kv = KVCat(s3.url, bucket="kv-tier1", config_dir=str(base))
        creds = write_creds(str(base / "creds.json"))
        yield SimpleNamespace(
            s3=s3, kv=kv, creds=creds, endpoint=s3.url,
            catalog_url=kv.url, token_file=kv.token_file,
            data_auth=kv.data_headers, admin_auth=kv.admin_headers,
        )
    finally:
        if kv is not None:
            kv.stop()
        s3.stop()


def _write_fake_creds(base: Path) -> str:
    p = base / "creds.json"
    p.write_text(json.dumps({
        "access_key_id": "kvs3tier1",
        "secret_access_key": "kvs3tier1secret",
        "session_token": None,
    }))
    os.chmod(p, 0o600)
    return str(p)


class ContractEnvironment:
    def __init__(self, engine_kind: str, opts: SimpleNamespace, tmp_path: Path,
                 services=None):
        self.engine_kind = engine_kind
        self.opts = opts
        self.tmp_path = tmp_path
        self.services = services
        self.backend = drv.FakeBackend()
        self.drivers: list[drv.ManagerDriver] = []
        self._seq = 0
        self._key_counter = 0
        self._key_prefix = os.urandom(24)
        import hashlib
        self.model_fp = hashlib.sha256(
            b"vllm-contract-ns" + os.urandom(24)).hexdigest()[:16]
        if engine_kind == "native":
            assert services is not None, "native services fixture is required"
            self.creds = services.creds
            self.endpoint = services.endpoint
            self.catalog_url = services.catalog_url
            self.token_file = services.token_file
        else:
            self.creds = _write_fake_creds(tmp_path)
            self.endpoint = "http://127.0.0.1:1"
            self.catalog_url = "http://127.0.0.1:1"
            self.token_file = None
        self._import_tier_mod()

    @staticmethod
    def _import_tier_mod():
        import kvs3.vllm_tier as vllm_tier_mod
        return vllm_tier_mod

    def make_keys(self, n: int) -> list[bytes]:
        import hashlib
        out = []
        for _ in range(n):
            self._key_counter += 1
            digest = hashlib.sha256(
                self._key_prefix + self._key_counter.to_bytes(8, "big")
            ).digest()
            out.append(digest + (0).to_bytes(4, "big"))
        return out

    def make_driver(self, *, instance_id: str | None = None,
                    row: int | None = None, rows: int | None = None,
                    tpc: int | None = None,
                    access_mode: str = "readwrite",
                    failure_threshold: int | None = None,
                    overrides: dict | None = None,
                    wait_ready: bool = True,
                    engine_wrap=None,
                    bad_services: bool = False) -> drv.ManagerDriver:
        self._seq += 1
        row = int(self.opts.row if row is None else row)
        rows = int(self.opts.rows if rows is None else rows)
        tpc = int(self.opts.tpc if tpc is None else tpc)
        instance_id = instance_id or f"contract-inst-{self._seq}"
        endpoint = "http://127.0.0.1:1" if bad_services else self.endpoint
        catalog_url = "http://127.0.0.1:1" if bad_services else self.catalog_url
        merged_overrides = drv.deep_merge(
            {"namespace": {"model_fp": self.model_fp}}, overrides)
        tier_cfg = drv.make_tier_cfg(
            self.creds, endpoint, catalog_url,
            token_file=self.token_file,
            instance_id=instance_id,
            access_mode=access_mode,
            failure_threshold=failure_threshold,
            overrides=merged_overrides,
        )
        tier_mod = self._import_tier_mod()
        real_engine_cls = tier_mod._native.Engine
        created: list[object] = []

        def factory(cfg_json, ns_json, row_bytes):
            if self.engine_kind == "fake":
                eng = drv.ContractFakeEngine(
                    cfg_json, ns_json, row_bytes, backend=self.backend)
            else:
                eng = real_engine_cls(cfg_json, ns_json, row_bytes)
            if engine_wrap is not None:
                eng = engine_wrap(eng)
            created.append(eng)
            return eng

        with ExitStack() as stack:
            stack.enter_context(mock.patch.object(tier_mod._native, "Engine", factory))
            d = drv.ManagerDriver(
                tier_cfg, row=row, rows=rows, tpc=tpc,
                engine_id=f"{instance_id}-engine")
        self.drivers.append(d)
        if wait_ready:
            assert d.wait_ready(), f"tier not ready: {d.tier.get_stats()!r}"
        return d

    def close_driver(self, d: drv.ManagerDriver) -> None:
        d.close()
        try:
            self.drivers.remove(d)
        except ValueError:
            pass

    def close_all(self) -> None:
        errors = []
        for d in list(reversed(self.drivers)):
            try:
                d.close()
            except BaseException as exc:  # noqa: BLE001
                errors.append(exc)
        self.drivers.clear()
        if errors:
            raise errors[0]

    def new_request(self, d: drv.ManagerDriver, rid: str, keys: list[bytes],
                    *, cls: str = "shared", prompt_tokens: int | None = None,
                    extra_params: dict | None = None):
        params = {"kvs3": {"class": cls}}
        if extra_params:
            params.update(extra_params)
        npt = prompt_tokens if prompt_tokens is not None else max(256, len(keys) * d.tpc * 2)
        return d.new_request(rid, keys, npt, params)

    def fill_for(self, key: bytes, row: int):
        tag = b"KV" + key[:10]
        unit = tag + b"|contract|"
        return lambda k: (unit * (row // len(unit) + 1))[:row]

    def lookup(self, d: drv.ManagerDriver, keys: list[bytes], *,
               expected: int | None = None, timeout: float = 10.0,
               rid_prefix: str = "lookup"):
        deadline = time.time() + timeout
        last = None
        ctx = None
        attempt = 0
        while time.time() < deadline:
            rid = f"{rid_prefix}-{attempt}-{time.time_ns()}"
            ctx = self.new_request(d, rid, keys)
            last = d.prefix(ctx, keys)
            if expected is None or last == expected:
                return last, ctx
            # A real vLLM lookup that hits the secondary tier starts an
            # asynchronous promotion and returns HIT_PENDING (None from the
            # maximal-prefix scanner) until the primary tier job finishes.
            try:
                d.run_until_idle(timeout=2.0)
            except Exception:
                pass
            attempt += 1
            time.sleep(0.05)
        return last, ctx

    def store_wait(self, d: drv.ManagerDriver, ctx, keys: list[bytes],
                   row: int | None = None):
        row = int(d.row if row is None else row)
        fill = {k: self.fill_for(k, row) for k in keys}
        before = len(d.observed_results)
        out = d.store(ctx, keys, lambda k: fill[k](k))
        d.run_until_idle()
        new_results = d.observed_results[before:]
        if (self.engine_kind == "native"
                and any(r.success and getattr(r, "transfer_bytes", 0) > 0
                        for r in new_results)):
            self.wait_published(d, keys)
        return out

    def wait_published(self, d: drv.ManagerDriver, keys: list[bytes],
                       timeout: float = 8.0) -> None:
        if self.engine_kind != "native":
            return
        ns = d.tier.ns_id
        for k in keys:
            self.wait_kvcat_claim_status(ns, k, "exists", timeout=timeout)

    def kid(self, key: bytes) -> str:
        group = int.from_bytes(key[-4:], "big")
        return f"{key[:-4].hex()}-g{group}"

    def object_key(self, ns_id: str, key: bytes) -> str:
        hx = key[:-4].hex()
        group = int.from_bytes(key[-4:], "big")
        return f"kv/{ns_id}/{hx[:2]}/{hx[2:4]}/{hx}-g{group}.kv"

    def _post_kvcat(self, path: str, body: dict, headers: dict, timeout: float = 5.0):
        data = json.dumps(body).encode()
        h = {"Content-Type": "application/json", **headers}
        req = urllib.request.Request(
            self.services.catalog_url + path, data=data, headers=h, method="POST")
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode()
            return resp.status, (json.loads(raw) if raw else {})

    def claim_tentative(self, d: drv.ManagerDriver, keys: list[bytes],
                        owner: str = "other-instance"):
        if self.engine_kind == "fake":
            self.backend.tentative.update(keys)
            return None
        ns = d.tier.ns_id
        return self._post_kvcat(
            f"/v1/ns/{ns}/claim",
            {"owner": owner, "ttl_s": 120, "keys": [self.kid(k) for k in keys]},
            self.services.data_auth,
        )

    def claim_busy(self, d: drv.ManagerDriver, keys: list[bytes],
                   owner: str = "other-instance"):
        if self.engine_kind == "fake":
            for k in keys:
                self.backend.put_skip[k] = "busy"
                self.backend.tentative.add(k)
            return None
        return self.claim_tentative(d, keys, owner=owner)

    def wait_kvcat_claim_status(self, ns_id: str, key: bytes, expected: str,
                               timeout: float = 8.0) -> None:
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            status, body = self._post_kvcat(
                f"/v1/ns/{ns_id}/claim",
                {"owner": "contract-status-probe", "ttl_s": 1,
                 "keys": [self.kid(key)]},
                self.services.data_auth,
            )
            last = body.get("results", [None])[0]
            if last == expected:
                return
            time.sleep(0.05)
        raise AssertionError(
            f"kvcat claim status for key did not become {expected!r}: {last!r}")

    def mark_tombstoned(self, d: drv.ManagerDriver, keys: list[bytes]):
        if self.engine_kind == "fake":
            for k in keys:
                self.backend.present.discard(k)
                self.backend.absent.add(k)
                self.backend.put_skip[k] = "tombstoned"
            return
        ns = d.tier.ns_id
        for k in keys:
            self.wait_kvcat_claim_status(ns, k, "exists")
        status, _ = self._post_kvcat(
            f"/v1/admin/ns/{ns}/retire", {}, self.services.admin_auth)
        assert status == 200
        for k in keys:
            self.wait_kvcat_claim_status(ns, k, "tombstoned")

    def drain_budget(self, d: drv.ManagerDriver) -> None:
        """Consume the write token bucket while keeping write_ready() true.

        The engine denies a job when tokens - job_bytes < -write_overdraft while
        write_ready() requires tokens > -write_overdraft.  Leave ~1 KiB above
        the overdraft floor so a 4 KiB job reaches the engine budget rejection
        path (FAIL_SKIPPED) instead of being dropped at Python L0.
        """
        eng = d.tier._eng
        if self.engine_kind == "fake":
            for shift in range(32, 10, -1):
                chunk = 1 << shift
                for _ in range(16):
                    if not eng.try_take_write_bytes(chunk):
                        break
            return
        stats = eng.stats() or {}
        tokens = float(stats.get("write_tokens", 4 * 1024 ** 3))
        cap = max(float(4 * 1024 ** 3), tokens)
        target = -cap + 1024.0
        delta = int(tokens - target)
        if delta > 0 and eng.try_take_write_bytes(delta):
            return
        for shift in range(32, 10, -1):
            chunk = 1 << shift
            for _ in range(16):
                if not eng.try_take_write_bytes(chunk):
                    break

    def wait_local_present(self, d: drv.ManagerDriver, keys: list[bytes],
                           timeout: float = 10.0) -> None:
        """Wait until the tier's engine reports all keys present locally."""
        eng = d.tier._eng
        fn = getattr(eng, "maybe_present", None)
        if fn is None:
            return
        deadline = time.time() + timeout
        pending = list(keys)
        while time.time() < deadline and pending:
            pending = [k for k in pending if not fn(k)]
            if pending:
                time.sleep(0.05)
        if pending:
            raise AssertionError(f"keys not locally present in time: {len(pending)}")

    def wait_probe_flag(self, d: drv.ManagerDriver, key: bytes, bit: int,
                        timeout: float = 8.0) -> None:
        deadline = time.time() + timeout
        while time.time() < deadline:
            probe = getattr(d.tier._eng, "lookup_probe", None)
            if probe is not None and (int(probe(key)) & bit):
                return
            time.sleep(0.05)
        probe = getattr(d.tier._eng, "lookup_probe", None)
        val = int(probe(key)) if probe is not None else None
        raise AssertionError(f"lookup_probe flag {bit} not set for {key!r}: {val}")


@pytest.fixture
def env(request, engine_kind, contract_opts, tmp_path):
    services = request.getfixturevalue("native_services") if engine_kind == "native" else None
    e = ContractEnvironment(engine_kind, contract_opts, tmp_path, services=services)
    try:
        yield e
    finally:
        e.close_all()


@pytest.fixture
def row_bytes(contract_opts):
    return int(contract_opts.row)
