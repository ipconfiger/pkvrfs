"""kvs3: S3 cold KV tier for vLLM.

RDMA GET and safe multipart RDMA PUT are implemented; the default transport is
rdma.mode=http (HTTP S3/kvcat clients).  Switch to rdma.mode=http|get|rdma (or
the KVS3_TRANSPORT_MODE environment variable); RDMA paths fall back to HTTP
automatically.  PUT never uses a direct RDMA PutObject.  Multi-tenant
deployments must enable the optional body MAC check (mac_key_file /
KVS3_MAC_KEY) and deploy the signed gateway plugin (see kvs3.gateway).
"""


def _resolve_version() -> str:
    try:
        from importlib.metadata import PackageNotFoundError, version as _dist_version
        try:
            return _dist_version("kvs3")
        except PackageNotFoundError:
            pass
    except Exception:  # noqa: BLE001
        pass
    try:
        from . import _native
        value = getattr(_native, "__version__", None)
        if callable(value):
            value = value()
        if value:
            return str(value)
    except Exception:  # noqa: BLE001
        pass
    return "0+unknown"


__version__ = _resolve_version()