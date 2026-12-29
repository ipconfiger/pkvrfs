# EN-33 conditional feature placeholders

- `fleet-r5.5.toml`: CH-18 mixed fleet (8 instances across seg2/RDMA/MAC v2,
  including an R5.4 instance 8 started after the first segment).
- `tamper_cases.toml`: 22 tamper cases (7 segment index, 6 segment content,
  6 MAC v2, 4 RDMA).
- Rollout/rollback matrix: `deploy/conditional-matrix.toml`.
- Records: `proof/conditional/<feature>/ROLL.json` (none exists; all features
  default off and status is `not-run`).

Real CH-18/tamper execution requires the chaos/tamper runners and engine-level
injection (unowned crates/tests); these placeholder fixtures and contract tests
only validate the matrix and case coverage.
