# Upgrade / rollback matrix (EN-31)

Status: **not-run** (real matrix requires published N-1/N artifacts and a
dedicated cluster; no compatibility run was executed in this change).

| Case | Engine | kvcat | Flow |
|---|---|---|---|
| C-01…C-04 | N-1 / N | N-1 / N | register → write 256 rows → publish → cold hit other instance → GC → kill -9 kvcat → recover → hit |
| C-05 | N-1 + N | N | rolling upgrade both directions, cross-hit |
| C-06 | N | N-1 → N → N-1 | state round-trip + lost_fields check (allowed losses in scripts/compat) |
| C-07 | N-1 | N-1 | N config with unknown features key warns/counts (baseline uses old config) |
| C-08 | N | N-1 | unknown required feature in MANIFEST marks namespace Failed, zero writes |

## Rollback floor per release

Record the lowest release a version can roll back to in its changelog. If a
matrix cell fails, narrow the rollback floor in CHANGELOG and support matrix.

## Drills

D-1 manifest restore, D-2 export-v1 round trip, D-3 rebuild 10M objects, D-4
L2 rollback all live in `scripts/drills/` and write records to
`proof/drills/<id>-<date>.json` (schema in `proof/drills/README.md`).
Artifact sources are declared in `scripts/compat/versions.toml`; empty hashes
mean not built. Lost-field detection is `scripts/compat/lost_fields.py`.
