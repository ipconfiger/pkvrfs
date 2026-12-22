#!/usr/bin/env bash
# Set MTU/queues/IRQ affinity for the 100 GbE storage NIC.
set -euo pipefail
NIC="${1:?usage: irq.sh <nic> [numa_node]}"
NUMA="${2:-0}"
ip link set dev "$NIC" mtu 9000
ethtool -G "$NIC" rx 8192 tx 8192
ethtool -L "$NIC" combined 32
for irq in /proc/irq/*/smp_affinity_list; do
  dir="$(dirname "$irq")"
  ls "$dir" | grep -q "$NIC" || continue
  echo "$NUMA" > "$irq" || true
done
cpupower frequency-set -g performance || true
systemctl enable --now chronyd || true
echo "tuned $NIC (NUMA $NUMA)"
