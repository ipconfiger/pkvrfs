#!/usr/bin/env bash
# Content assertions for the kvs3 production image (EN-17 / GN-09).
# Run inside the image: docker run --rm --entrypoint /opt/kvs3/assert_image.sh IMAGE
set -euo pipefail

BASE_PACKAGES=""
BASE_SETUID=""
EXPECT_USER=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --base-packages) BASE_PACKAGES="$2"; shift 2 ;;
    --base-setuid) BASE_SETUID="$2"; shift 2 ;;
    --expect-user) EXPECT_USER="$2"; shift 2 ;;
    -h|--help) echo "usage: assert_image.sh [--base-packages FILE] [--expect-user UID]"; exit 0 ;;
    *) echo "assert_image: unknown argument $1" >&2; exit 2 ;;
  esac
done

fail=0
err() { echo "assert_image: $*" >&2; fail=1; }

# Production image must not carry test-only tools, compilers added by builder,
# build trees, or mocks3.
for path in \
  /opt/kvs3/bin/mocks3 /usr/local/bin/mocks3 /usr/bin/mocks3 \
  /usr/bin/rustc /usr/bin/cargo /usr/local/bin/rustc /usr/local/bin/cargo /usr/local/bin/rustup \
  /opt/rust /src /opt/build-venv /root/.cargo /root/.rustup /opt/kvs3/wheel; do
  [ -e "$path" ] && err "forbidden production path present: $path"
done
for tool in rustc cargo rustup maturin; do
  if command -v "$tool" >/dev/null 2>&1; then
    err "forbidden compiler tool on PATH: $tool"
  fi
done

if [ -n "$EXPECT_USER" ]; then
  actual="$(id -u)"
  [ "$actual" = "$EXPECT_USER" ] || err "running uid $actual != expected $EXPECT_USER"
fi

if [ -n "$BASE_PACKAGES" ]; then
  [ -r "$BASE_PACKAGES" ] || err "base package list not readable: $BASE_PACKAGES"
  if command -v dpkg-query >/dev/null 2>&1 && [ -r "$BASE_PACKAGES" ]; then
    dpkg-query -W -f='${binary:Package}=${Version}\n' | sort > /tmp/kvs3-image-packages.txt
    sort "$BASE_PACKAGES" > /tmp/kvs3-base-packages.txt
    if ! diff -u /tmp/kvs3-base-packages.txt /tmp/kvs3-image-packages.txt >/tmp/kvs3-pkg-diff.txt; then
      diff -u /tmp/kvs3-base-packages.txt /tmp/kvs3-image-packages.txt >&2 || true
      err "dpkg package set differs from base image"
    fi
    rm -f /tmp/kvs3-image-packages.txt /tmp/kvs3-base-packages.txt /tmp/kvs3-pkg-diff.txt
  fi
fi

# No secret-like files anywhere except test fixture placeholders are absent.
if find /etc /opt /root /home /usr/local -xdev \
  \( -name '*.token' -o -name 'creds.json' -o -name '*.pem' -o -name '*.key' \) \
  2>/dev/null | grep -q .; then
  find /etc /opt /root /home /usr/local -xdev \
    \( -name '*.token' -o -name 'creds.json' -o -name '*.pem' -o -name '*.key' \) 2>/dev/null >&2
  err "secret-like file found in image"
fi

# Any new setuid/setgid file relative to the base image is forbidden.
if [ -n "$BASE_SETUID" ] && [ -r "$BASE_SETUID" ]; then
  find / -xdev -type f \( -perm -4000 -o -perm -2000 \) 2>/dev/null | sort > /tmp/kvs3-image-setuid.txt
  sort "$BASE_SETUID" > /tmp/kvs3-base-setuid.txt
  if ! diff -u /tmp/kvs3-base-setuid.txt /tmp/kvs3-image-setuid.txt >&2; then
    err "setuid/setgid file set differs from base image"
  fi
  rm -f /tmp/kvs3-image-setuid.txt /tmp/kvs3-base-setuid.txt
else
  setuid="$(find /opt/kvs3 /etc/kvs3 /usr/local/bin -xdev -type f \( -perm -4000 -o -perm -2000 \) 2>/dev/null | sort || true)"
  if [ -n "$setuid" ]; then
    echo "$setuid" | sed 's/^/setuid: /' >&2
    err "new setuid/setgid file present"
  fi
fi

if [ "$fail" -ne 0 ]; then
  exit 1
fi
echo "assert_image: ok"
