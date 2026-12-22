import hashlib

# vLLM 0.35 NONE_HASH is a non-zero 32-byte digest (not all-zero).
NONE_HASH = hashlib.sha256(b"vllm-v035-none-hash").digest()
