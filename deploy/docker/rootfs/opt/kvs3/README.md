# kvs3 + vLLM 0.35.0 image

This directory packages the official `vllm/vllm-openai:v0.35.0` runtime with the
kvs3 Python extension, `kvcat`, `mocks3`, config templates, and thin wrappers.

## Commands inside the container (all directly usable via docker exec)

- `kvs3 configure plan ...` — read-only model/config plan
- `kvs3 configure generate ... --out /etc/kvs3/vllm-config.json` — generate vllm config
- `kvs3 serve <vllm serve args...>` — start vLLM; injects `--kv-transfer-config`,
  `--enable-prefix-caching`, `--prefix-caching-hash-algo sha256_cbor`
- `kvs3 check [args...]` — wait for `/health`, then run `configure check` with defaults
- `kvs3 configure check ... --runtime-log /var/log/kvs3/vllm.log` — transparent check
- `kvs3 lint ...` / `kvs3 version` / `kvs3 hold`

## Typical docker exec flow

```bash
docker exec kvs3-a kvs3 configure plan --model-dir /models/Qwen --revision local --quant bf16 \
  --base /etc/kvs3/site.json --prefill-cost 5e-5,5e-10 --json
docker exec kvs3-a kvs3 configure generate --base /etc/kvs3/site.json \
  --model-dir /models/Qwen --revision local --quant bf16 --prefill-cost 5e-5,5e-10 \
  --bucket kv-qwen --endpoint http://rustfs:9000 --catalog-url http://kvcat:7070 \
  --credentials-file /etc/kvs3/creds.json --fleet-size 2 \
  --out /etc/kvs3/vllm-config.json --report /etc/kvs3/generate-report.json --force
docker exec -d kvs3-a kvs3 serve --model /models/Qwen --served-model-name qwen-kvs3 \
  --host 0.0.0.0 --port 8001 --max-model-len 4096 --block-size 16 \
  --gpu-memory-utilization 0.90 --enforce-eager --trust-remote-code
docker exec kvs3-a kvs3 configure check --config /etc/kvs3/vllm-config.json \
  --model-dir /models/Qwen --revision local --quant bf16 \
  --runtime-log /var/log/kvs3/vllm.log --json
# or convenience post-start check (waits for /health + runs configure check):
docker exec kvs3-a kvs3 check --config /etc/kvs3/vllm-config.json \
  --model-dir /models/Qwen --revision local --quant bf16 --json
```
