"""Deployment tool for fenced weights version confirmations (CS-05).

Usage:
  python -m kvs3.tools.weights_version begin  --file PATH --version VER --expect N [--timeout 30]
  python -m kvs3.tools.weights_version commit --file PATH --version VER --model DIR | --in-memory [--reset-url URL]...
  python -m kvs3.tools.weights_version show   --file PATH
"""
from __future__ import annotations

import argparse
import json
import os
import secrets
import sys
import time
import urllib.request
from typing import Any, Optional


def parse_version_file(path: str) -> dict[str, Any]:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            text = fh.read().strip()
    except OSError:
        return {"state": "missing", "version": "", "raw": None}
    if not text:
        return {"state": "missing", "version": "", "raw": None}
    if text.startswith("{"):
        try:
            data = json.loads(text)
            if isinstance(data, dict):
                return data
        except ValueError:
            pass
    return {"state": "ready", "version": text}


def _atomic_write(path: str, data: dict[str, Any]) -> None:
    d = os.path.dirname(os.path.abspath(path))
    os.makedirs(d, exist_ok=True)
    tmp = path + f".tmp.{os.getpid()}"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(data, fh, sort_keys=True)
    os.replace(tmp, path)


def _read_acks(file_path: str) -> list[dict[str, Any]]:
    adir = file_path + ".ack"
    out: list[dict[str, Any]] = []
    try:
        names = sorted(os.listdir(adir))
    except OSError:
        return out
    for name in names:
        # Dotfiles and internal files such as _begin.json are not instance acks.
        if name.startswith((".", "_")):
            continue
        try:
            with open(os.path.join(adir, name), "r", encoding="utf-8") as fh:
                data = json.load(fh)
            if isinstance(data, dict):
                data["inst16"] = name
                out.append(data)
        except (OSError, ValueError):
            continue
    return out


def _post_reset(url: str, timeout: float = 5.0) -> bool:
    url_full = url
    if "reset_prefix_cache" not in url:
        sep = "&" if "?" in url else "?"
        url_full = url + sep + "reset_running_requests=true&reset_external=true"
    req = urllib.request.Request(url_full, data=b"{}", method="POST",
                                 headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            body = resp.read().decode("utf-8", errors="replace")
            if resp.status != 200:
                return False
            try:
                payload = json.loads(body)
                return bool(payload.get("success", True))
            except ValueError:
                return True
    except Exception:  # noqa: BLE001
        return False


def begin(args: argparse.Namespace) -> int:
    nonce = secrets.token_hex(8)
    payload: dict[str, Any] = {"state": "loading", "version": args.version, "nonce": nonce}
    if args.in_memory:
        payload["in_memory"] = True
    _atomic_write(args.file, payload)
    deadline = time.monotonic() + float(args.timeout)
    seen: dict[str, str] = {}
    while time.monotonic() < deadline:
        seen = {}
        for ack in _read_acks(args.file):
            if ack.get("nonce") == nonce:
                seen[str(ack.get("inst16"))] = str(ack.get("boot", ""))
        if len(seen) >= int(args.expect):
            _atomic_write(args.file + ".ack/_begin.json", {
                "nonce": nonce, "instances": seen, "ts": time.time(),
            })
            return 0
        time.sleep(0.1)
    print(f"weights_version: timeout waiting for {args.expect} acknowledgements; saw {len(seen)}",
          file=sys.stderr)
    return 1


def commit(args: argparse.Namespace) -> int:
    if bool(args.model) == bool(args.in_memory):
        print("weights_version: exactly one of --model or --in-memory is required", file=sys.stderr)
        return 2
    if args.model:
        from . import fingerprint
        try:
            fp = fingerprint.compute_fingerprint(args.model, extras={})
        except Exception as exc:  # noqa: BLE001
            print(f"weights_version: cannot fingerprint model: {exc}", file=sys.stderr)
            return 2
    else:
        fp = None
    begin_path = args.file + ".ack/_begin.json"
    try:
        with open(begin_path, "r", encoding="utf-8") as fh:
            begin_data = json.load(fh)
    except (OSError, ValueError):
        begin_data = None
    if begin_data is not None:
        recorded = begin_data.get("instances") or {}
        for ack in _read_acks(args.file):
            inst = str(ack.get("inst16"))
            if inst in recorded and str(ack.get("boot", "")) != recorded[inst]:
                print(
                    f"weights_version: instance {inst} boot changed during update; rerun begin",
                    file=sys.stderr,
                )
                return 1
    for url in args.reset_url or []:
        ok = False
        for _ in range(3):
            if _post_reset(url):
                ok = True
                break
            time.sleep(1.0)
        if not ok:
            print(f"weights_version: reset_prefix_cache failed for {url}", file=sys.stderr)
            return 1
    payload: dict[str, Any] = {"state": "ready", "version": args.version}
    if fp is not None:
        payload["model_fp"] = fp
    if args.in_memory:
        payload["in_memory"] = True
    _atomic_write(args.file, payload)
    return 0


def show(args: argparse.Namespace) -> int:
    cur = parse_version_file(args.file)
    print(json.dumps({"file": cur, "acks": _read_acks(args.file)}, indent=2, sort_keys=True))
    return 0


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="python -m kvs3.tools.weights_version")
    sub = parser.add_subparsers(dest="cmd", required=True)
    pb = sub.add_parser("begin")
    pb.add_argument("--file", required=True)
    pb.add_argument("--version", required=True)
    pb.add_argument("--expect", type=int, required=True)
    pb.add_argument("--timeout", type=float, default=30.0)
    pb.add_argument("--in-memory", action="store_true")
    pb.set_defaults(func=begin)
    pc = sub.add_parser("commit")
    pc.add_argument("--file", required=True)
    pc.add_argument("--version", required=True)
    pc.add_argument("--model", default="")
    pc.add_argument("--in-memory", action="store_true")
    pc.add_argument("--reset-url", action="append", default=[])
    pc.set_defaults(func=commit)
    ps = sub.add_parser("show")
    ps.add_argument("--file", required=True)
    ps.set_defaults(func=show)
    args = parser.parse_args(argv)
    return int(args.func(args))


if __name__ == "__main__":
    raise SystemExit(main())
