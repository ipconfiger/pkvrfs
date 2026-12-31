"""EN-10 GP-09 hot icount comparison logic (synth inputs; hot binary not built here)."""
from __future__ import annotations

import datetime as dt
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ci"))
import hot_icount  # noqa: E402


def _fake_bin(path, body):
    import stat
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def test_c230_hot_icount_run_invokes_real_hot_and_callgrind(tmp_path):
    import json
    import os
    import subprocess

    valgrind = _fake_bin(tmp_path / "valgrind", '''#!/usr/bin/env bash
set -euo pipefail
out=""
cmd=()
while [ $# -gt 0 ]; do
  case "$1" in
    --tool=*) shift ;;
    --callgrind-out-file=*) out="${1#*=}"; shift ;;
    *) cmd+=("$1"); shift ;;
  esac
done
if [ "${cmd[0]:-}" = "--version" ]; then echo "valgrind-3.22.0"; exit 0; fi
n="${cmd[2]}"
printf 'events: Ir\\ntotals: %s\\n' "$((n * 100))" > "$out"
exec "${cmd[@]}"
''')
    def fake_hot(name, factor):
        return _fake_bin(tmp_path / name, f'''#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "--list" ]; then echo '["key_id"]'; exit 0; fi
n="$2"
printf '{{"schema":"kvs3-hot/1","case":"%s","n":%s,"allocs":%s,"alloc_bytes":%s,"checksum":"0000000000000000"}}\\n' "$1" "$n" "$((n * {factor}))" "$((n * 16))"
''')
    base = fake_hot("hot-base", 1)
    cur = fake_hot("hot-cur", 1)
    env = {**os.environ, "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}"}
    out = tmp_path / "gp09.json"
    rc = subprocess.run([sys.executable, str(ROOT / "ci" / "hot_icount.py"),
                         "--run", "--hot-bin", str(cur),
                         "--baseline-hot-bin", str(base),
                         "--cases", "key_id", "--n", "2",
                         "--out", str(out)],
                        env=env, capture_output=True, text=True)
    assert rc.returncode == 0, rc.stderr
    doc = json.loads(out.read_text(encoding="utf-8"))
    assert doc["key_id"]["current"]["instructions"] == 200
    assert doc["key_id"]["current"]["instructions_2n"] == 400
    # Regression (3 allocs/op vs 1 alloc/op) fails.
    worse = fake_hot("hot-worse", 3)
    rc = subprocess.run([sys.executable, str(ROOT / "ci" / "hot_icount.py"),
                         "--run", "--hot-bin", str(worse),
                         "--baseline-hot-bin", str(base),
                         "--cases", "key_id", "--n", "2",
                         "--out", str(tmp_path / "gp09-bad.json")],
                        env=env, capture_output=True, text=True)
    assert rc.returncode == 1 and "allocations" in rc.stderr
    # Missing hot binary fails closed with explicit error.
    rc = subprocess.run([sys.executable, str(ROOT / "ci" / "hot_icount.py"),
                         "--run", "--hot-bin", str(tmp_path / "missing-hot")],
                        env=env, capture_output=True, text=True)
    assert rc.returncode == 78 and "hot binary missing" in rc.stderr


def test_hot_icount_per_op_math_and_thresholds(tmp_path):
    assert hot_icount.parse_callgrind_totals("events: Ir\ntotals: 12345\n") == 12345
    assert hot_icount.per_op(1000, 3000, 1000) == 2.0
    base = {"n": 1000, "instructions": 1000, "instructions_2n": 3000,
            "allocs": 100, "allocs_2n": 300}
    reg_inst = {"n": 1000, "instructions": 1000, "instructions_2n": 3040,
                "allocs": 100, "allocs_2n": 300}
    errs, _ = hot_icount.compare("key_id", base, reg_inst, {}, dt.date(2026, 12, 29))
    assert errs and "instructions" in errs[0]
    reg_alloc = {"n": 1000, "instructions": 1000, "instructions_2n": 3000,
                 "allocs": 100, "allocs_2n": 3105}
    errs, _ = hot_icount.compare("key_id", base, reg_alloc, {}, dt.date(2026, 12, 29))
    assert errs and "allocations" in errs[0]
    exempt = {"key_id": {"reason": "known", "owner": "x", "expires": "2027-01-31"}}
    errs, note = hot_icount.compare("key_id", base, reg_inst, exempt, dt.date(2026, 12, 29))
    assert errs == [] and "exempt" in note
    p = tmp_path / "ex.toml"
    p.write_text('[[exempt]]\ncase="a"\nreason="r"\nowner="o"\nexpires="2020-01-01"\n', encoding="utf-8")
    _, exp_errors = hot_icount.load_exemptions(p, dt.date(2026, 12, 29))
    assert any("expired" in e for e in exp_errors)
    # Current empty exemptions file is valid.
    ex, errors = hot_icount.load_exemptions(ROOT / "ci" / "icount-exempt.toml", dt.date(2026, 12, 29))
    assert ex == {} and errors == []
