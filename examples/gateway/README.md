# kvs3 gateway example (SE-05)

**Example only — not production ready.** It shows how to authenticate tenants,
strip client-supplied cache/tier fields, inject a tenant `cache_salt` and
rid-bound v2 signed `kvs3` hint, and forward to a vLLM upstream.

Tenant isolation depends entirely on this gateway injecting `cache_salt`. vLLM
must only listen on an address reachable by the gateway. Use
`tenants.example.toml` as a starting point and pass `--tenants`.

Run: `python -m examples.gateway.server --tenants tenants.example.toml --upstream http://127.0.0.1:8001`
