"""Shared configuration error type (avoids config/features import cycle)."""
from __future__ import annotations


class ConfigError(ValueError):
    """Raised when TierConfig validation fails."""
