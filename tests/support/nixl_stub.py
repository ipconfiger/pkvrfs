"""Build/locate the kvs3-nixl-stub cdylib for EN-21 engine dlopen tests."""
from __future__ import annotations

import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def target_debug_dir() -> Path:
    bin_dir = os.environ.get("KVS3_BIN_DIR")
    if bin_dir:
        return Path(bin_dir)
    return ROOT / "target" / "debug"


def stub_library() -> Path:
    return target_debug_dir() / "libnixl_capi.so"


def ensure_stub_built(*, timeout: int = 300) -> Path:
    """Ensure libnixl_capi.so exists in the workspace target directory.

    `cargo build --workspace --bins` does not build the stub cdylib because it
    has no bin target, so build the crate explicitly when the library is
    missing or older than its source.
    """
    lib = stub_library()
    src = ROOT / "crates" / "kvs3-nixl-stub" / "src" / "lib.rs"
    cargo = ROOT / "crates" / "kvs3-nixl-stub" / "Cargo.toml"
    needs_build = not lib.is_file()
    if not needs_build:
        lib_mtime = lib.stat().st_mtime
        if max(src.stat().st_mtime, cargo.stat().st_mtime) > lib_mtime:
            needs_build = True
    if not needs_build:
        return lib
    env = os.environ.copy()
    target_dir = target_debug_dir().parent
    if target_dir.name == "target":
        env.setdefault("CARGO_TARGET_DIR", str(target_dir))
    res = subprocess.run(
        ["cargo", "build", "-p", "kvs3-nixl-stub"],
        cwd=str(ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if res.returncode != 0:
        raise RuntimeError(
            f"cargo build -p kvs3-nixl-stub failed ({res.returncode}):\n{res.stderr}"
        )
    if not lib.is_file():
        # Cargo may place the artifact under CARGO_TARGET_DIR/debug
        alt = Path(env.get("CARGO_TARGET_DIR", str(ROOT / "target"))) / "debug" / "libnixl_capi.so"
        if alt.is_file():
            return alt
        raise RuntimeError(f"built kvs3-nixl-stub but {lib} is missing")
    return lib
