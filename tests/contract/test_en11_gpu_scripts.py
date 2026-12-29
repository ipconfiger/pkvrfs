"""EN-11 synthetic fit accuracy and GPU script contract checks."""
from __future__ import annotations

import importlib.util
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("fit_prefill", ROOT / "tests" / "real" / "gpu" / "fit_prefill.py")
fit = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(fit)


def test_en11_5_quadratic_fit_recovers_a_and_b_within_one_percent():
    lengths = [2048, 4096, 8192, 16384, 32768, 65536, 131072]
    a, b, c = 4.5e-5, 2.5e-11, 0.02
    ys = fit.synth(lengths, a, b, c)
    fc, fa, fb, r2 = fit.fit_quadratic([float(x) for x in lengths], ys)
    assert abs(fa - a) / a <= 0.01
    assert abs(fb - b) / b <= 0.01
    assert abs(fc - c) <= 1e-6
    assert r2 > 0.999


def test_en11_5_h2d_linear_fit():
    import random
    bw = 20e9
    xs = [1e9, 2e9, 4e9, 8e9]
    rng = random.Random(3)
    ys = [0.003 + x / bw for x in xs]
    c, slope = fit.fit_linear(xs, ys)
    assert abs(1.0 / slope - bw) / bw <= 0.01
    assert abs(c - 0.003) <= 1e-4
    # R2 style residual minimal
    assert max(abs((c + slope * x) - y) for x, y in zip(xs, ys)) < 1e-6


def test_weekly_gpu_workflow_and_scripts_exist():
    wf = ROOT / ".github" / "workflows" / "weekly-gpu.yml"
    assert wf.is_file()
    text = wf.read_text(encoding="utf-8")
    assert "GW-01" in text and "KVS3_GPU_READY" in text
    for name in ("client.py", "ttft_ab.py", "fit_prefill.py", "greedy.py"):
        assert (ROOT / "tests" / "real" / "gpu" / name).is_file(), name
