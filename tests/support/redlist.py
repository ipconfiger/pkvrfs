"""Strict-xfail hook driven by proof/red/index.toml.

Registered red assertions are marked xfail(strict=True) during collection.
An unexpected pass is therefore a test failure until the registry is updated.
"""
from __future__ import annotations

import os
import tomllib
from pathlib import Path
from typing import Any

import pytest

ROOT = Path(__file__).resolve().parents[2]


def _index_path() -> Path:
    raw = os.environ.get("KVS3_RED_INDEX")
    return Path(raw).resolve() if raw else ROOT / "proof" / "red" / "index.toml"


def load_index(path: Path | None = None) -> list[dict[str, Any]]:
    p = path or _index_path()
    if not p.is_file():
        return []
    with p.open("rb") as fh:
        doc = tomllib.load(fh)
    return [dict(x) for x in doc.get("red", [])]


def normalize_nodeid(node: str) -> str:
    """Normalize pytest node ids to the 'module::test[param]' form in the index."""
    node = node.replace("\\", "/")
    if ".py::" in node:
        head, tail = node.split(".py::", 1)
        return head.rsplit("/", 1)[-1] + "::" + tail
    if node.endswith(".py"):
        return node.rsplit("/", 1)[-1][:-3]
    if "::" in node and "/" in node.split("::", 1)[0]:
        head, tail = node.split("::", 1)
        return head.rsplit("/", 1)[-1] + "::" + tail
    return node


def entries_for_node(entries: list[dict[str, Any]], nodeid: str,
                     suite: str | None = None) -> list[dict[str, Any]]:
    want = normalize_nodeid(nodeid)
    out = []
    for e in entries:
        if normalize_nodeid(str(e.get("test", ""))) != want:
            continue
        if suite and e.get("suite") not in (suite, None):
            continue
        out.append(e)
    return out


def apply_redlist(items, entries: list[dict[str, Any]], suite: str | None = None) -> None:
    for item in items:
        matches = entries_for_node(entries, item.nodeid, suite)
        for entry in matches:
            if str(entry.get("state", "")).lower() != "red":
                continue
            rc = entry.get("rc", "red")
            fixed_by = entry.get("fixed_by", "")
            item.add_marker(pytest.mark.xfail(
                strict=True,
                reason=f"{rc} is registered red until {fixed_by}; update proof/red/index.toml when fixed",
            ))
            break


def pytest_addoption(parser):
    group = parser.getgroup("kvs3 red list")
    group.addoption(
        "--red-suite",
        action="store",
        default=None,
        help="restrict proof/red/index.toml xfail entries to this suite name",
    )


@pytest.hookimpl(trylast=True)
def pytest_collection_modifyitems(config, items):
    entries = load_index()
    if not entries:
        return
    suite = config.getoption("red_suite")
    apply_redlist(items, entries, suite)
