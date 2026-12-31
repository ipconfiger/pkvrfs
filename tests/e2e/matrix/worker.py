"""CLI worker entrypoint: python -m tests.e2e.matrix.worker --case-json ..."""
from __future__ import annotations

from tests.e2e.matrix.scenario import main

if __name__ == "__main__":
    raise SystemExit(main())
