"""kvs3 logs: filter structured JSON log lines by request id/event (EN-22).

Exit codes: 0 = matches found (or no filter was requested), 1 = a filter was
given but no line matched, 2 = input file error.
"""
from __future__ import annotations

import argparse
import json
import sys
from typing import Iterable, Optional, TextIO

from .. import obslog


def filter_lines(lines: Iterable[str], *, req: Optional[str] = None,
                 event: Optional[str] = None) -> Iterable[str]:
    want_req = obslog.req16(req) if req else None
    for line in lines:
        raw = line.rstrip("\n")
        if not raw:
            continue
        try:
            obj = json.loads(raw)
        except ValueError:
            continue
        if not isinstance(obj, dict):
            continue
        if want_req is not None and obj.get("req16") != want_req:
            continue
        if event is not None and obj.get("event") != event:
            continue
        yield raw


def main(argv: Optional[list[str]] = None, stdin: Optional[TextIO] = None,
         stdout: Optional[TextIO] = None) -> int:
    parser = argparse.ArgumentParser(prog="kvs3-logs")
    parser.add_argument("--req", default=None, help="vLLM request id")
    parser.add_argument("--event", default=None, help="event name")
    parser.add_argument("--file", default=None, help="input file (default stdin)")
    args = parser.parse_args(argv)
    inp = stdin if stdin is not None else sys.stdin
    out = stdout if stdout is not None else sys.stdout
    if args.file:
        try:
            inp = open(args.file, "r", encoding="utf-8")
        except OSError as exc:
            print(f"kvs3-logs: {exc}", file=sys.stderr)
            return 2
    count = 0
    try:
        for line in filter_lines(inp, req=args.req, event=args.event):
            out.write(line + "\n")
            count += 1
    finally:
        if args.file and inp is not sys.stdin:
            inp.close()
    return 0 if count or (args.req is None and args.event is None) else 1


if __name__ == "__main__":
    raise SystemExit(main())
