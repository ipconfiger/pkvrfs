"""kvs3 unified CLI dispatcher (EN-13).

Maintains only a registry of subcommand -> module entrypoint; modules are
imported lazily so light commands (logs/describe/issue_token/doctor --help)
do not load unrelated tools or the native extension.
"""
from __future__ import annotations

import importlib
import sys
from typing import Optional

# command -> (module, callable name, argv prefix)
REGISTRY: dict[str, tuple[str, str, tuple[str, ...]]] = {
    "doctor": ("kvs3.tools.doctor", "main", ()),
    "logs": ("kvs3.tools.logs", "main", ()),
    "describe": ("kvs3.tools.describe", "main", ()),
    "issue-token": ("kvs3.tools.issue_token", "main", ()),
    "issue_token": ("kvs3.tools.issue_token", "main", ()),
    "configure": ("kvs3.tools.configure", "main", ()),
    "plan": ("kvs3.tools.configure", "main", ("plan",)),
    "generate": ("kvs3.tools.configure", "main", ("generate",)),
    "check": ("kvs3.tools.configure", "main", ("check",)),
    "lint": ("kvs3.tools.lint", "main", ()),
    "fingerprint": ("kvs3.tools.fingerprint", "main", ()),
    "warmup": ("kvs3.tools.warmup", "main", ()),
    "smoke-keyname": ("kvs3.tools.smoke_keyname", "main", ()),
    "probe": ("kvs3.tools.probe", "main", ()),
    "drain": ("kvs3.tools.serve", "main", ("drain",)),
    "serve": ("kvs3.tools.serve", "main", ()),
    "gen-config": ("kvs3.tools.gen_config", "main", ()),
    "weights-version": ("kvs3.tools.weights_version", "main", ()),
}


def _usage() -> str:
    lines = ["usage: kvs3 <command> [args...]", "", "Commands:"]
    for name in sorted(REGISTRY):
        module = REGISTRY[name][0]
        lines.append(f"  {name:16} -> {module}")
    return "\n".join(lines) + "\n"


def dispatch(command: str, args: list[str]) -> int:
    module_name, attr, prefix = REGISTRY[command]
    module = importlib.import_module(module_name)
    entry = getattr(module, attr)
    try:
        rc = entry([*prefix, *args])
    except SystemExit as exc:
        code = exc.code
        if code is None:
            return 0
        if isinstance(code, int):
            return code
        return 1
    return int(rc or 0)


def main(argv: Optional[list[str]] = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args[0] in ("-h", "--help", "help"):
        sys.stdout.write(_usage())
        return 0
    command, rest = args[0], args[1:]
    if command not in REGISTRY:
        print(f"kvs3: unknown command {command!r}", file=sys.stderr)
        sys.stderr.write(_usage())
        return 2
    try:
        return dispatch(command, rest)
    except (ImportError, AttributeError) as exc:
        print(f"kvs3 {command}: unavailable: {exc}", file=sys.stderr)
        return 70


if __name__ == "__main__":
    raise SystemExit(main())
