"""kvs3: S3 cold KV tier for vLLM.

RDMA GET and safe multipart RDMA PUT are implemented; the default transport is
rdma.mode=http (HTTP S3/kvcat clients).  Switch to rdma.mode=http|get|rdma (or
the KVS3_TRANSPORT_MODE environment variable); RDMA paths fall back to HTTP
automatically.  PUT never uses a direct RDMA PutObject.  Multi-tenant
deployments must enable the optional body MAC check (mac_key_file /
KVS3_MAC_KEY) and deploy the signed gateway plugin (see kvs3.gateway).
"""

__version__ = "0.1.0"
