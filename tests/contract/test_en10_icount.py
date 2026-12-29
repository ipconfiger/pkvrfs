"""EN-10 GP-09 hot icount comparison logic (synth inputs; hot binary not built here)."""
from __future__ import annotations

import datetime as dt
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ci"))
import hot_icount  # noqa: E402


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
