#!/usr/bin/env python3
"""Fit prefill cost c + a*n + b*n^2 and H2D bandwidth (EN-11 step 5).

Pure stdlib least squares so it runs on the GPU host without numpy.  The
--self-test mode checks formula accuracy on synthetic data (EN11-5).
"""
from __future__ import annotations

import argparse
import json
import random
from pathlib import Path


def _solve3(a: list[list[float]], b: list[float]) -> list[float]:
    m = [row[:] + [b[i]] for i, row in enumerate(a)]
    for col in range(3):
        pivot = max(range(col, 3), key=lambda r: abs(m[r][col]))
        if abs(m[pivot][col]) < 1e-18:
            raise ValueError("singular normal equations")
        m[col], m[pivot] = m[pivot], m[col]
        pv = m[col][col]
        for j in range(col, 4):
            m[col][j] /= pv
        for r in range(3):
            if r == col:
                continue
            factor = m[r][col]
            for j in range(col, 4):
                m[r][j] -= factor * m[col][j]
    return [m[0][3], m[1][3], m[2][3]]


def fit_quadratic(xs: list[float], ys: list[float]) -> tuple[float, float, float, float]:
    """Return (c, a, b, r2) for y = c + a*x + b*x^2."""
    if len(xs) != len(ys) or len(xs) < 3:
        raise ValueError("need at least 3 samples")
    n = len(xs)
    s = [sum(x**k for x in xs) for k in range(5)]
    t = [sum(y * x**k for x, y in zip(xs, ys)) for k in range(3)]
    a_mat = [
        [n, s[1], s[2]],
        [s[1], s[2], s[3]],
        [s[2], s[3], s[4]],
    ]
    c, a, b = _solve3(a_mat, t)
    mean = sum(ys) / n
    ss_tot = sum((y - mean) ** 2 for y in ys)
    ss_res = sum((y - (c + a * x + b * x * x)) ** 2 for x, y in zip(xs, ys))
    r2 = 1.0 if ss_tot == 0 else 1.0 - ss_res / ss_tot
    return c, a, b, r2


def fit_linear(xs: list[float], ys: list[float]) -> tuple[float, float]:
    """Return (intercept, slope) for y = c + m*x."""
    if len(xs) != len(ys) or len(xs) < 2:
        raise ValueError("need at least 2 samples")
    n = float(len(xs))
    sx = sum(xs)
    sy = sum(ys)
    sxx = sum(x * x for x in xs)
    sxy = sum(x * y for x, y in zip(xs, ys))
    den = n * sxx - sx * sx
    if abs(den) < 1e-18:
        raise ValueError("degenerate x values")
    m = (n * sxy - sx * sy) / den
    c = (sy - m * sx) / n
    return c, m


def compare_with_template(fit: dict, template: dict, threshold: float = 0.15) -> list[str]:
    issues: list[str] = []
    for name, fitted in fit.items():
        if name not in template or not isinstance(template[name], (int, float)):
            continue
        tmpl = float(template[name])
        if tmpl == 0:
            continue
        dev = abs(float(fitted) - tmpl) / abs(tmpl)
        if dev > threshold:
            issues.append(f"{name}: fitted={fitted:.6g} template={tmpl:.6g} dev={dev:.1%}")
    return issues


def synth(lengths: list[int], a: float, b: float, c: float) -> list[float]:
    return [c + a * n + b * n * n for n in lengths]


def self_test() -> int:
    lengths = [2048, 4096, 8192, 16384, 32768, 65536, 131072]
    a, b, c = 3.2e-5, 1.7e-11, 0.031
    ys = synth(lengths, a, b, c)
    fc, fa, fb, r2 = fit_quadratic([float(x) for x in lengths], ys)
    assert abs(fa - a) / a <= 0.01, (fa, a)
    assert abs(fb - b) / b <= 0.01, (fb, b)
    assert abs(fc - c) <= 1e-6, (fc, c)
    assert r2 >= 0.999999, r2
    # H2D linear fit: ttft = c + bytes / bw
    bw = 18.5e9
    xs = [1e9, 2e9, 4e9, 8e9]
    ys2 = [0.002 + x / bw for x in xs]
    ic, slope = fit_linear(xs, ys2)
    fitted_bw = 1.0 / slope
    assert abs(fitted_bw - bw) / bw <= 0.01, fitted_bw
    assert abs(ic - 0.002) <= 1e-6
    # noisy synthetic still within 1%
    rng = random.Random(7)
    nosiy = [y * (1 + rng.gauss(0, 1e-5)) for y in ys]
    _, fa2, fb2, _ = fit_quadratic([float(x) for x in lengths], nosiy)
    assert abs(fa2 - a) / a <= 0.01 and abs(fb2 - b) / b <= 0.01
    print(json.dumps({"a": fa, "b": fb, "c": fc, "r2": r2, "h2d_bps": fitted_bw}))
    return 0


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="fit_prefill")
    p.add_argument("--self-test", action="store_true")
    p.add_argument("--input", help="JSON with lengths and recompute_ttft_s arrays")
    p.add_argument("--template", help="JSON with prefill_cost template values")
    p.add_argument("--out", default=None)
    args = p.parse_args(argv)
    if args.self_test:
        return self_test()
    if not args.input:
        p.error("--input or --self-test required")
    data = json.loads(Path(args.input).read_text(encoding="utf-8"))
    c, a, b, r2 = fit_quadratic([float(x) for x in data["lengths"]],
                                [float(x) for x in data["recompute_ttft_s"]])
    result = {"a_s_per_tok": a, "b_s_per_tok2": b, "c_s": c, "r2": r2}
    if args.template:
        tmpl = json.loads(Path(args.template).read_text(encoding="utf-8"))
        result["deviations"] = compare_with_template(result, tmpl)
    text = json.dumps(result, indent=2)
    if args.out:
        Path(args.out).write_text(text, encoding="utf-8")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
