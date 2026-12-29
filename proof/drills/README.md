# proof/drills

Recovery/rollback drill records (EN-31, EN-32).  One JSON file per run:

```json
{
  "schema": "kvs3-drill/1",
  "id": "D-1",
  "status": "ok|dry-run|not-run",
  "seconds": 0,
  "limit_seconds": 120,
  "passed": false,
  "commands": ["..."]
}
```

Scripts live in `scripts/drills/{manifest_restore,export_v1,rebuild,rollback_l2}.sh`.
No real drill has been executed in this change; `--dry-run` produces records
marked `dry-run`. D-4's live deployment switch requires the cluster adapter and
currently records `not-run`.
