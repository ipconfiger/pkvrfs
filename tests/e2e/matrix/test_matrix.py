"""EN-21 e2e matrix runner consuming deploy/e2e/matrix/cases.json.

PR subset (13 cases) runs by default against mocks3 and covers both HTTP and
the NIXL RDMA stub path (engine dlopen of libnixl_capi.so + mocks3 rdma_sim).
Set KVS3_E2E_MATRIX_FULL=1 to run the full covering array; rustfs cases skip
explicitly unless KVS3_E2E_RUSTFS_ENDPOINT is configured, and N-1 version cases
skip because this runner only has HEAD artifacts.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
CASES_PATH = ROOT / "deploy" / "e2e" / "matrix" / "cases.json"


def _cases() -> list[dict]:
    doc = json.loads(CASES_PATH.read_text(encoding="utf-8"))
    key = "full" if os.environ.get("KVS3_E2E_MATRIX_FULL", "").strip() in ("1", "true") else "pr_subset"
    return doc[key]


def _case_id(case: dict) -> str:
    return "-".join(
        f"{k}={case[k]}"
        for k in ("backend", "transport", "class", "durability", "mac", "groups",
                  "row_bytes", "version", "restart")
    )


@pytest.mark.parametrize("case", _cases(), ids=_case_id)
def test_e2e_matrix_case(case, tmp_path):
    if case["backend"] != "mocks3":
        pytest.skip(
            "rustfs matrix backend requires a deployed RustFS endpoint and "
            "least-privilege accounts (not configured in this runner)"
        )
    if case["version"] != "N/N":
        pytest.skip(
            f"version={case['version']} requires N-1 release artifacts; "
            "the PR runner has HEAD artifacts only"
        )
    from support.nixl_stub import ensure_stub_built

    env = os.environ.copy()
    env["PYTHONPATH"] = os.pathsep.join(
        [str(ROOT), str(ROOT / "tests"), str(ROOT / "tests" / "mock_vllm"),
         env.get("PYTHONPATH", "")]
    )
    if case["transport"] == "rdma-stub":
        lib = ensure_stub_built()
        env["LD_LIBRARY_PATH"] = (
            str(lib.parent) + (os.pathsep + env["LD_LIBRARY_PATH"]
                               if env.get("LD_LIBRARY_PATH") else "")
        )
        # Engine dlopen also resolves via the linker cache; make sure a stale
        # real libnixl is not selected ahead of the stub directory.
        result = subprocess.run(
            [sys.executable, "-m", "tests.e2e.matrix.worker",
             "--case-json", json.dumps(case), "--out-dir", str(tmp_path)],
            cwd=str(ROOT), env=env, capture_output=True, text=True, timeout=180,
        )
        assert result.returncode == 0, (
            f"matrix case failed rc={result.returncode}\nstdout:\n{result.stdout}\n"
            f"stderr:\n{result.stderr}"
        )
        payload = json.loads(result.stdout.strip().splitlines()[-1])
        assert payload["ok"] is True, payload
        # The engine must have dlopened the stub through the FFI path and
        # paired register/deregister calls.
        log = lib.parent / "nixl_stub_calls.log"
        assert log.is_file(), f"stub call log not created at {log}"
        text = log.read_text(encoding="utf-8")
        assert "create_configured_agent" in text
        assert "register_mem" in text
        assert "deregister_mem" in text
    else:
        result = subprocess.run(
            [sys.executable, "-m", "tests.e2e.matrix.worker",
             "--case-json", json.dumps(case), "--out-dir", str(tmp_path)],
            cwd=str(ROOT), env=env, capture_output=True, text=True, timeout=180,
        )
        assert result.returncode == 0, (
            f"matrix case failed rc={result.returncode}\nstdout:\n{result.stdout}\n"
            f"stderr:\n{result.stderr}"
        )
        payload = json.loads(result.stdout.strip().splitlines()[-1])
        assert payload["ok"] is True, payload
        assert payload["readback_ok"] is True
        assert payload["restart_readback_ok"] is True
        assert payload["delete_converged"] is True
