#!/usr/bin/env bash
# Migrate RustFS data ownership to the rustfs service user (SE-04).
# Stops rustfs, times one disk, refuses if extrapolated time exceeds the window,
# then runs parallel chown per disk.  Usage:
#   deploy/rustfs/migrate-owner.sh [--user rustfs] [--dry-run] [--max-seconds N] [--disks "d1 d2 ..."]
set -euo pipefail
USER_NAME="${RUSTFS_USER:-rustfs}"
DRY_RUN=0
MAX_SECONDS="${MAX_MIGRATE_SECONDS:-1800}"
DISKS=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --user) USER_NAME="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --max-seconds) MAX_SECONDS="$2"; shift 2 ;;
    --disks) DISKS="$2"; shift 2 ;;
    -h|--help) echo "usage: migrate-owner.sh [--user U] [--dry-run] [--max-seconds N] [--disks LIST]"; exit 0 ;;
    *) echo "migrate-owner: unknown argument $1" >&2; exit 2 ;;
  esac
done
if [ -z "$DISKS" ]; then
  DISKS="$(printf '/mnt/nvme%s/rustfs ' $(seq 0 19))"
fi
id "$USER_NAME" >/dev/null 2>&1 || { echo "migrate-owner: user $USER_NAME not found (install sysusers.d/kvs3.conf)" >&2; exit 78; }

restart_rustfs() {
  if systemctl start rustfs.service; then
    return 0
  fi
  echo "migrate-owner: ERROR: failed to start rustfs.service after migration; storage is stopped" >&2
  echo "migrate-owner: inspect with: systemctl status rustfs.service; journalctl -u rustfs.service -n 50" >&2
  return 1
}

if [ "$DRY_RUN" = "0" ]; then
  systemctl stop rustfs.service || true
fi
first=""
for d in $DISKS; do
  [ -d "$d" ] || continue
  first="$d"; break
done
[ -n "$first" ] || { echo "migrate-owner: no data disks found" >&2; exit 1; }
start="$(date +%s)"
if [ "$DRY_RUN" = "1" ]; then
  echo "DRY RUN: would chown -R $USER_NAME:$USER_NAME $first and other disks"
else
  chown -R "$USER_NAME:$USER_NAME" "$first"
fi
elapsed=$(( $(date +%s) - start ))
count=0
for d in $DISKS; do [ -d "$d" ] && count=$((count+1)); done
[ "$count" -gt 0 ] || count=1
estimate=$(( elapsed * count ))
echo "migrate-owner: first disk ${elapsed}s, disks=${count}, estimate=${estimate}s, budget=${MAX_SECONDS}s" >&2
if [ "$DRY_RUN" = "0" ] && [ "$estimate" -gt "$MAX_SECONDS" ]; then
  echo "migrate-owner: estimated migration exceeds maintenance window; continuing would exceed window" >&2
  echo "migrate-owner: first disk already migrated; restarting rustfs before aborting (rerun with a larger window to continue)" >&2
  restart_rustfs || true
  exit 1
fi
if [ "$DRY_RUN" = "0" ]; then
  pids=()
  for d in $DISKS; do
    [ "$d" = "$first" ] && continue
    [ -d "$d" ] || continue
    chown -R "$USER_NAME:$USER_NAME" "$d" &
    pids+=("$!")
  done
  rc=0
  for pid in "${pids[@]}"; do wait "$pid" || rc=1; done
  if [ "$rc" -ne 0 ]; then
    echo "migrate-owner: one or more chown jobs failed" >&2
    restart_rustfs || true
    exit 1
  fi
  restart_rustfs || exit 1
fi
echo "migrate-owner: done (owner=$USER_NAME)"
