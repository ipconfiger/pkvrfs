# proof/conditional

Per-feature rollout records (EN-33): seg2, RDMA, MAC v2.  Each feature gets
`proof/conditional/<feature>/ROLL.json` only after a real rollout and a real
rollback drill on the target deployment:

- baseline before rollout;
- duration and metrics for every rollout stage;
- which trigger conditions fired;
- one real rollback with timing, post-rollback hit rate and audit result.

No rollout or rollback has been executed in this change.  Do not create
`ROLL.json` files with placeholder values; keep conclusions "保持关闭" until
EN33-1/EN33-2 evidence and the target hardware exist.
