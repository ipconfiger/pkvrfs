# vLLM symbol snapshot and contract lane (EN-19)

`ci/vllm_symbols.py` owns two checks:

1. Static AST scan of `python/kvs3` and `tests/vllm_contract` against
   `tests/vllm_contract/symbols/used.toml` (wired into `ci.yml` lint as
   `--check-used`).
2. Runtime introspection export in a real vLLM 0.35.0 environment:

       python3 ci/vllm_symbols.py --export tests/vllm_contract/symbols/vllm-0.35.0.json
       python3 ci/vllm_symbols.py --compare \
         tests/vllm_contract/symbols/vllm-0.35.0.json /tmp/vllm-other.json

The snapshot records class/dataclass/enum/function kinds, dataclass fields and
default flags, frozen/slots flags, abstract methods, method parameter names and
default flags (annotations are deliberately not compared textually).

Status in this change: **exported** — `tests/vllm_contract/symbols/vllm-0.35.0.json`
was captured from the real vLLM 0.35.0 environment on vm-000000000006m on
2026-12-29. Nightly/main-lane refresh on the contract image remains pending.
The nightly `main-lane` advisory job in `nightly-contract.yml` runs when
`vars.KVS3_VLLM_MAIN_IMAGE` is set, exports symbols, flags `SYMBOL_DIFF` when
the 0.35.0 snapshot exists, runs the contract suite and updates one issue.
