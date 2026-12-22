"""kvs3-warmup: send a low-priority prefetch warm-up request."""
from __future__ import annotations

import argparse
import json
import sys
import urllib.request
from typing import Optional


def build_warmup_body(prompt: str, model: str, tenant: Optional[str] = None,
                      priority: int = 100) -> dict:
    return {
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": 1,
        "priority": priority,
        "kv_transfer_params": {
            "max_offload_tokens": 0,
            "kvs3": {"class": "prefetch", "tenant": tenant, "persist": False},
        },
    }


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="kvs3-warmup")
    parser.add_argument("--url", required=True)
    parser.add_argument("--model", required=True)
    parser.add_argument("--prompt", required=True)
    parser.add_argument("--tenant", default=None)
    parser.add_argument("--api-key", default=None)
    parser.add_argument("--priority", type=int, default=100)
    args = parser.parse_args(argv)
    body = json.dumps(build_warmup_body(args.prompt, args.model, args.tenant, args.priority)).encode("utf-8")
    headers = {"Content-Type": "application/json"}
    if args.api_key:
        headers["Authorization"] = f"Bearer {args.api_key}"
    req = urllib.request.Request(args.url, data=body, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            print(resp.status)
            return 0
    except OSError as exc:
        print(f"warmup failed: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
