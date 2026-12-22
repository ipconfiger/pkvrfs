#!/usr/bin/env bash
# G0 benchmark command templates (see dev-docs/kvs3-dev-plan.md §8.2).
set -euo pipefail
STOR="${STOR:-10.10.0.10}"
OUT="${OUT:-benches/results/$(date +%Y%m%d)}"
mkdir -p "$OUT"
iperf3 -c "$STOR" -P 8 -t 60 -Z | tee "$OUT/iperf3.txt"
fio --name=r --filename=/dev/nvme0n1 --rw=read --bs=1m --iodepth=32 --ioengine=io_uring --direct=1 --runtime=60 --time_based | tee "$OUT/fio.txt"
warp get  --host "$STOR:9000" --bucket bench --obj.size 20MiB --objects 4000 --concurrent 16 --duration 3m --warp-client "gpu0{1...4}" | tee "$OUT/warp-get.txt"
warp put  --host "$STOR:9000" --bucket bench --obj.size 20MiB --concurrent 8 --duration 3m --warp-client "gpu0{1...4}" | tee "$OUT/warp-put.txt"
warp mixed --host "$STOR:9000" --bucket bench --obj.size 20MiB --get-distrib 70 --put-distrib 30 --concurrent 24 | tee "$OUT/warp-mixed.txt"
echo "raw results in $OUT"
