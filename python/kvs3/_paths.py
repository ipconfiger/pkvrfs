"""Repository resource lookup shared by offline tools.

The wheel installs only the kvs3 package, while schema/keyspace assets stay in
the repository checkout.  CI tests the installed wheel from the repository
root, so resolve resources by walking both the module location and the current
working directory instead of relying on a fixed parents[] depth.
"""
from __future__ import annotations

import os
from pathlib import Path


def find_repo_root(marker: str = "schema/config.json") -> Path:
    """Return the first root containing *marker*, or the source-tree guess."""
    candidates: list[Path] = []
    env_root = os.environ.get("KVS3_REPO_ROOT") or os.environ.get("KVS3_ROOT")
    if env_root:
        candidates.append(Path(env_root).expanduser().resolve())
    here = Path(__file__).resolve()
    candidates.extend(here.parents)
    cwd = Path.cwd().resolve()
    candidates.extend([cwd, *cwd.parents])
    seen: set[Path] = set()
    for root in candidates:
        if root in seen:
            continue
        seen.add(root)
        if (root / marker).is_file():
            return root
    return here.parents[2]
