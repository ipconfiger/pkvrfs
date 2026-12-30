# kvs3 vLLM Kubernetes reference (EN-28)

`statefulset.yaml` is a reference StatefulSet for R5.3+ images:

- engine id comes from the Pod name (`KVS3_ENGINE_ID`);
- `/dev/shm` is an `emptyDir` memory volume; the shared-offload sweep in
  `kvs3 serve` removes stale mappings owned by the same engine id on restart;
- probes use the reserved exit codes: `0` true, `10` confirmed false, anything
  else undecidable (the liveness command converts non-10 to success);
- `preStop` runs `kvs3 drain --port 8000 --timeout 60`;
  `terminationGracePeriodSeconds: 240` matches the drain + SIGTERM + stop budget;
- container runs as UID 2000 group 0 with all capabilities dropped except
  `SYS_NICE` (NUMA policy syscalls), no privilege escalation;
- credentials Secret defaultMode 0440 is only supported by R5.3+ images.

Not run: this manifest was not applied to a cluster in this change.
