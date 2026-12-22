"""kvs3: S3 cold KV tier for vLLM.

The RDMA data path is not implemented (ST-4); all data and control traffic
uses the HTTP S3/kvcat clients.  Multi-tenant deployments must enable the
optional body MAC check (mac_key_file / KVS3_MAC_KEY) and deploy the signed
gateway plugin (see kvs3.gateway).
"""

__version__ = "0.1.0"
