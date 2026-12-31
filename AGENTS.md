# KVS3 Agent Rules

- **Never run project code, builds, tests, or e2e on the host.** Run every cargo/pytest/CI/e2e command inside the dev container via `scripts/dev-container.sh` (see `deploy/dev/Dockerfile` and `dev-docs/事故报告-2026-12-30-OpenCode自动恢复导致会话被杀.md`).
- Examples:
  - `scripts/dev-container.sh test-rust`
  - `scripts/dev-container.sh test-python`
  - `scripts/dev-container.sh test-integration`
  - `scripts/dev-container.sh test-e2e`
  - `scripts/dev-container.sh gate`
  - `scripts/dev-container.sh exec <command...>`
- `deploy/docker/rootfs/usr/local/bin/kvs3 hold` must only sweep `/proc` when it is PID 1 inside a container PID namespace; non-PID1 runs only signal their own descendants.
