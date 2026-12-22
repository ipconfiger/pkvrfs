#!/usr/bin/env bash
# Set MTU/queues/IRQ affinity for the 100 GbE storage NIC.
# Usage: irq.sh <nic> [numa_node]
#
# IRQ affinity is enumerated from /sys/class/net/$NIC/device/msi_irqs and each
# interrupt is assigned a CPU from the target NUMA node's cpulist (round-robin),
# never the NUMA node number itself.
#
# NOTE: irqbalance will overwrite these affinities. If irqbalance is running,
# either disable it before running this script (systemctl disable --now irqbalance)
# or configure irqbalance to exclude this NIC; otherwise re-run after irqbalance
# refreshes.
set -euo pipefail
NIC="${1:?usage: irq.sh <nic> [numa_node]}"
NUMA="${2:-0}"
case "$NUMA" in
  ''|*[!0-9]*)
    echo "numa_node must be a non-negative integer: $NUMA" >&2
    exit 1
    ;;
esac

SYS_NIC="/sys/class/net/$NIC"
if [ ! -d "$SYS_NIC" ]; then
  echo "NIC $NIC not found under /sys/class/net" >&2
  exit 1
fi
MSI_DIR="$SYS_NIC/device/msi_irqs"
if [ ! -d "$MSI_DIR" ]; then
  echo "no MSI IRQ directory for $NIC at $MSI_DIR" >&2
  exit 1
fi
NODE_CPULIST_FILE="/sys/devices/system/node/node${NUMA}/cpulist"
if [ ! -r "$NODE_CPULIST_FILE" ]; then
  echo "NUMA node $NUMA cpulist not readable at $NODE_CPULIST_FILE" >&2
  exit 1
fi
CPULIST="$(cat "$NODE_CPULIST_FILE")"
if ! printf '%s\n' "$CPULIST" | grep -Eq '^[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*$'; then
  echo "invalid cpulist for NUMA node $NUMA: '$CPULIST'" >&2
  exit 1
fi

# Expand e.g. "0-3,8,10-11" into one CPU id per line.
mapfile -t CPUS < <(
  IFS=',' read -ra parts <<< "$CPULIST"
  for part in "${parts[@]}"; do
    if [[ "$part" == *-* ]]; then
      a="${part%-*}"
      b="${part#*-}"
      if [ "$a" -gt "$b" ]; then
        echo "invalid CPU range in cpulist: $part" >&2
        exit 1
      fi
      for ((i = a; i <= b; i++)); do
        echo "$i"
      done
    else
      echo "$part"
    fi
  done
)
if [ "${#CPUS[@]}" -eq 0 ]; then
  echo "NUMA node $NUMA cpulist produced no CPUs: '$CPULIST'" >&2
  exit 1
fi

echo "configuring $NIC (NUMA $NUMA, CPUs $CPULIST)"
ip link set dev "$NIC" mtu 9000
ethtool -G "$NIC" rx 8192 tx 8192
ethtool -L "$NIC" combined 32

count=0
for irq_entry in "$MSI_DIR"/*; do
  [ -e "$irq_entry" ] || continue
  irq="${irq_entry##*/}"
  affinity="/proc/irq/$irq/smp_affinity_list"
  if [ ! -w "$affinity" ]; then
    echo "cannot write IRQ affinity for $NIC irq $irq at $affinity" >&2
    exit 1
  fi
  cpu="${CPUS[$((count % ${#CPUS[@]}))]}"
  if ! printf '%s\n' "$cpu" > "$affinity"; then
    echo "failed to assign $NIC irq $irq to CPU $cpu" >&2
    exit 1
  fi
  count=$((count + 1))
done
if [ "$count" -eq 0 ]; then
  echo "no MSI IRQs found for $NIC under $MSI_DIR" >&2
  exit 1
fi

if command -v cpupower >/dev/null 2>&1; then
  if ! cpupower frequency-set -g performance >/dev/null; then
    echo "WARN: cpupower frequency-set failed (continuing)" >&2
  fi
fi
if command -v systemctl >/dev/null 2>&1; then
  if ! systemctl enable --now chronyd >/dev/null 2>&1; then
    echo "WARN: systemctl enable --now chronyd failed (continuing)" >&2
  fi
fi
echo "tuned $NIC: MTU 9000, rx/tx 8192, 32 combined queues, $count IRQs on NUMA $NUMA CPUs $CPULIST"
