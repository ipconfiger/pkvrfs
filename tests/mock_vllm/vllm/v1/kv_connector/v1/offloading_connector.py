from __future__ import annotations


class OffloadingConnector:
    def __init__(self, *args, **kwargs):
        self.args = args
        self.kwargs = kwargs

    def may_load_async(self, request) -> bool:
        return False
