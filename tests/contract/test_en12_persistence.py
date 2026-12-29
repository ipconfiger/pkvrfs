"""EN-12 mocks3 per-object persistence files + fixture recorder fail-closed."""
from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
from support.harness import MockS3  # noqa: E402
from support.s3_raw import Creds, RawS3  # noqa: E402

CREDS = Creds("kvs3tier1", "kvs3tier1secret")


def test_en12_persistent_per_object_layout_and_restart(tmp_path):
    data = tmp_path / "data"
    s = MockS3(data_dir=str(data))
    try:
        raw = RawS3(s.url)
        assert raw.request("PUT", "/b/kv/a", creds=CREDS, body=b"one")[0] == 200
        assert raw.request("PUT", "/b/kv/b", creds=CREDS, body=b"two")[0] == 200
        odir = data / "objects"
        files = [p for p in odir.glob("*.json") if not p.name.startswith(".")]
        assert len(files) == 2, files
        assert (odir / ".meta.json").is_file()
    finally:
        s.stop()
    # Restart loads per-object files.
    s2 = MockS3(data_dir=str(data))
    try:
        raw2 = RawS3(s2.url)
        st, _, body = raw2.request("GET", "/b/kv/a", creds=CREDS)
        assert st == 200 and body == b"one"
        # Delete removes the corresponding object file.
        assert raw2.request("DELETE", "/b/kv/a", creds=CREDS)[0] == 204
        assert raw2.request("PUT", "/b/kv/b", creds=CREDS, body=b"two2")[0] == 200
        files = [p for p in (data / "objects").glob("*.json") if not p.name.startswith(".")]
        assert len(files) == 1, files
    finally:
        s2.stop()


def test_en12_record_fixtures_requires_real_endpoint(tmp_path):
    res = subprocess.run(
        [sys.executable, str(ROOT / "tests" / "mocks3" / "record_fixtures.py"),
         "--out", str(tmp_path)],
        capture_output=True, text=True,
    )
    assert res.returncode == 78 and "not run" in res.stderr
    src = (ROOT / "tests" / "mocks3" / "record_fixtures.py").read_text(encoding="utf-8")
    assert "RequestId" in src and "--endpoint" in src
