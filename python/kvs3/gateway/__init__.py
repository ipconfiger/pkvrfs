"""Gateway plugin: cache_salt injection, request classification, session affinity."""
from .plugin import TENANT_KEY, rewrite, choose_instance
from .classify import PrefixRegistry, classify

__all__ = ["TENANT_KEY", "rewrite", "choose_instance", "PrefixRegistry", "classify"]
