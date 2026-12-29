#!/usr/bin/env python3
"""Real TTFT cold-hit vs recompute gate (EN-11).

Run on kvs3-gpu with a test vLLM instance started with
VLLM_SERVER_DEV_MODE=1 and trust_client_hints=all.  Produces a JSON report
containing per-length median/p90 ratios, fraction above 1.05, and
load_outcome_total snapshots.  Real measurements require the GPU host; this
script refuses to invent results.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import os
import random
import statistics
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from client import VllmClient, reset_and_probe  # noqa: E402


def make_prompt(rng: random.Random, length: int) -> list[int]:
    return [rng.randrange(1, 30000) for _ in range(length)]


def parse_metric_snapshot(text: str) -> dict[str, str]:
    out = {}
    for line in text.splitlines():
        if line.startswith("#") or not line.strip():
            continue
        for key in ("load_outcome_total", "load_truncated_total", "load_stopped_total"):
            if key in line:
                parts = line.rsplit(" ", 1)
                if len(parts) == 2:
                    out[line.split("{")[0].split(" ")[0]] = parts[1]
    return out


def pct(values: list[float], p: float) -> float:
    if not values:
        return float("nan")
    xs = sorted(values)
    idx = min(len(xs) - 1, max(0, int(math.ceil(p * len(xs))) - 1))
    return xs[idx]


def measure_one(client: VllmClient, prompt: list[int], *, cold: bool,
                model: str) -> float:
    reset_and_probe(client, external=True)
    params = {"kvs3": {"class": "shared"}} if cold else {"max_load_tokens": 0}
    ttft, _ = client.completions(
        prompt, max_tokens=1, temperature=0.0, stream=True,
        kv_transfer_params=params, model=model,
    )
    return ttft


def run(args: argparse.Namespace) -> dict:
    client = VllmClient(args.base_url, timeout=args.timeout)
    rng = random.Random(args.seed)
    report: dict = {
        "schema": "kvs3-en11-ttft/1",
        "gate": "GW-01",
        "measured_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "build_id": os.environ.get("KVS3_BUILD_ID"),
        "base_url": args.base_url,
        "model": args.model,
        "lengths": args.lengths,
        "n": args.n,
        "results": {},
        "notes": [
            "Cold-hit vs recompute ratio; real GPU run. Check proof/claims.toml",
            "for KPI-06 targets (8K 0.85, 32K 0.60, 128K 0.35).",
        ],
    }
    metrics_before = parse_metric_snapshot(client.metrics_text())
    for length in args.lengths:
        prompts = [make_prompt(rng, length) for _ in range(args.n)]
        # First occurrence writes the cold layer.
        for p in prompts:
            client.completions(
                p, max_tokens=1, temperature=0.0, stream=False,
                kv_transfer_params={"kvs3": {"class": "shared"}},
                model=args.model,
            )
        time.sleep(args.wait_seconds)
        ratios: list[float] = []
        cold_ttfts: list[float] = []
        rec_ttfts: list[float] = []
        for i, prompt in enumerate(prompts):
            order = ("cold", "rec", "rec", "cold") if i % 2 == 0 else ("rec", "cold", "cold", "rec")
            pairs: dict[str, list[float]] = {"cold": [], "rec": []}
            for side in order:
                pairs[side].append(
                    measure_one(client, prompt, cold=(side == "cold"), model=args.model)
                )
            c = statistics.fmean(pairs["cold"])
            r = statistics.fmean(pairs["rec"])
            cold_ttfts.append(c)
            rec_ttfts.append(r)
            if r > 0:
                ratios.append(c / r)
        report["results"][str(length)] = {
            "median_ratio": statistics.median(ratios) if ratios else None,
            "p90_ratio": pct(ratios, 0.90),
            "fraction_over_1.05": (
                sum(1 for x in ratios if x > 1.05) / len(ratios) if ratios else None
            ),
            "cold_ttft_median_s": statistics.median(cold_ttfts) if cold_ttfts else None,
            "recompute_ttft_median_s": statistics.median(rec_ttfts) if rec_ttfts else None,
            "ratios": ratios,
        }
    report["metrics_before"] = metrics_before
    report["metrics_after"] = parse_metric_snapshot(client.metrics_text())
    return report


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="ttft_ab")
    p.add_argument("--base-url", default=os.environ.get("KVS3_VLLM_URL", "http://127.0.0.1:8001"))
    p.add_argument("--kvcat", default=os.environ.get("KVS3_KVCAT_URL", ""))
    p.add_argument("--kvcat-ns", default="")
    p.add_argument("--lengths", default="8192,32768,131072")
    p.add_argument("--n", type=int, default=20)
    p.add_argument("--seed", type=int, default=11)
    p.add_argument("--model", default="kvs3")
    p.add_argument("--timeout", type=float, default=600.0)
    p.add_argument("--wait-seconds", type=float, default=2.0)
    p.add_argument("--out", default=None)
    args = p.parse_args(argv)
    args.lengths = [int(x) for x in args.lengths.split(",") if x.strip()]
    report = run(args)
    text = json.dumps(report, indent=2)
    if args.out:
        Path(args.out).write_text(text, encoding="utf-8")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
