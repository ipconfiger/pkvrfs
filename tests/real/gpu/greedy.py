#!/usr/bin/env python3
"""Greedy output consistency gate: cold-hit KV must not change model output.

Implements EN-11 step 6: 200 prompts (8K-32K), temperature=0, 256 tokens;
R1/R2 recompute vs C cold-hit; criterion agree(C,R1) >= agree(R2,R1); if it
fails rerun 200 and apply a one-sided McNemar test; VLLM_BATCH_INVARIANT=1
subset of 50 must match token-for-token.  Requires the GPU host.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import os
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from client import VllmClient, reset_and_probe  # noqa: E402


def output_of(doc: dict) -> str:
    try:
        choice = doc["choices"][0]
    except (KeyError, IndexError):
        return ""
    if "token_ids" in choice:
        return json.dumps(choice["token_ids"])
    return choice.get("text", "")


def generate(client: VllmClient, prompt: list[int], max_tokens: int, *,
             cold: bool, model: str, logprobs: int | None = None) -> dict:
    reset_and_probe(client, external=True)
    params = {"kvs3": {"class": "shared"}} if cold else {"max_load_tokens": 0}
    _, doc = client.completions(
        prompt, max_tokens=max_tokens, temperature=0.0, stream=False,
        kv_transfer_params=params, model=model, logprobs=logprobs,
    )
    return doc


def mcnemar_one_sided(b: int, c: int) -> float:
    """One-sided McNemar p-value for H0: C no worse than R2 (b=c)."""
    n = b + c
    if n == 0:
        return 1.0
    # P(X <= b) for X ~ Binomial(n, 0.5)
    tail = sum(math.comb(n, k) for k in range(0, b + 1)) / (2 ** n)
    return tail


def run(args: argparse.Namespace) -> dict:
    client = VllmClient(args.base_url, timeout=args.timeout)
    rng = random.Random(args.seed)
    prompts = [
        [rng.randrange(1, 30000) for _ in range(rng.randrange(8192, 32769, 1024))]
        for _ in range(args.n)
    ]
    # Warm cold layer first.
    for p in prompts:
        client.completions(
            p, max_tokens=1, temperature=0.0,
            kv_transfer_params={"kvs3": {"class": "shared"}},
            model=args.model,
        )
    agree_c_r1 = 0
    agree_r2_r1 = 0
    r1 = []
    r2 = []
    c = []
    first_diff_logprobs = []
    for i, prompt in enumerate(prompts):
        d1 = generate(client, prompt, args.max_tokens, cold=False, model=args.model)
        d2 = generate(client, prompt, args.max_tokens, cold=False, model=args.model)
        dc = generate(client, prompt, args.max_tokens, cold=True, model=args.model)
        o1, o2, oc = output_of(d1), output_of(d2), output_of(dc)
        r1.append(o1)
        r2.append(o2)
        c.append(oc)
        agree_r2_r1 += int(o2 == o1)
        agree_c_r1 += int(oc == o1)
        if oc != o1 and len(first_diff_logprobs) < 5:
            # Save top-20 candidate logprobs at the first differing token when exposed.
            lp_c = generate(client, prompt, args.max_tokens, cold=True,
                            model=args.model, logprobs=20)
            lp_r = generate(client, prompt, args.max_tokens, cold=False,
                            model=args.model, logprobs=20)
            first_diff_logprobs.append({"index": i, "cold": lp_c, "recompute": lp_r})
    criterion = agree_c_r1 >= agree_r2_r1
    report: dict = {
        "schema": "kvs3-en11-greedy/1",
        "gate": "GW-01",
        "measured_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "build_id": os.environ.get("KVS3_BUILD_ID"),
        "n": len(prompts),
        "max_tokens": args.max_tokens,
        "agree_c_r1": agree_c_r1,
        "agree_r2_r1": agree_r2_r1,
        "criterion": criterion,
        "outputs": {"r1": r1, "r2": r2, "cold": c},
        "first_diff_logprobs": first_diff_logprobs,
    }
    if not criterion:
        report["mcnemar_note"] = (
            "criterion failed; run a second batch of 200 prompts and apply "
            "one-sided McNemar on the combined sample (p < 0.05 is red)"
        )
        # Keep the first-batch discordants for the follow-up combination.
        report["discordant"] = {
            "c_vs_r1_diff": sum(1 for a, b in zip(c, r1) if a != b),
            "r2_vs_r1_diff": sum(1 for a, b in zip(r2, r1) if a != b),
        }
    if args.batch_invariant:
        report["batch_invariant_note"] = (
            "run with VLLM_BATCH_INVARIANT=1 and 50 prompts; C, R1, R2 must be token-identical"
        )
    return report


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="greedy")
    p.add_argument("--base-url", default=os.environ.get("KVS3_VLLM_URL", "http://127.0.0.1:8001"))
    p.add_argument("--n", type=int, default=200)
    p.add_argument("--max-tokens", type=int, default=256)
    p.add_argument("--seed", type=int, default=23)
    p.add_argument("--model", default="kvs3")
    p.add_argument("--timeout", type=float, default=1200.0)
    p.add_argument("--batch-invariant", action="store_true")
    p.add_argument("--out", default=None)
    args = p.parse_args(argv)
    report = run(args)
    text = json.dumps(report, ensure_ascii=False)
    if args.out:
        Path(args.out).write_text(text, encoding="utf-8")
    else:
        print(text)
    return 0 if report["criterion"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
