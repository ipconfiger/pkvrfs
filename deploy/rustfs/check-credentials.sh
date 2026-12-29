#!/usr/bin/env bash
# Credential preflight for RustFS units and init scripts.
# Exit 78 means configuration error (missing/weak/default credentials or bad probe).
set -euo pipefail

fail() {
  echo "check-credentials: $*" >&2
  exit 78
}

need_curl8() {
  command -v curl >/dev/null 2>&1 || fail "curl is required"
  local ver
  ver="$(curl --version | head -1 | awk '{print $2}')"
  if ! printf '%s\n' "$ver" | awk -F. '{exit !($1 > 8 || ($1 == 8 && $2 >= 0))}'; then
    fail "curl >= 8.0.0 is required for --aws-sigv4 with s3 payload hashing (found $ver)"
  fi
}

cmd="${1:-}"
case "$cmd" in
  files)
    ak_file="${2:-}"
    sk_file="${3:-}"
    [ -n "$ak_file" ] && [ -n "$sk_file" ] || fail "usage: check-credentials.sh files <access-key-file> <secret-key-file>"
    [ -s "$ak_file" ] && [ -s "$sk_file" ] || fail "凭据文件缺失或为空"
    ak="$(tr -d '\r\n' < "$ak_file" 2>/dev/null)" || fail "凭据文件不可读"
    sk="$(tr -d '\r\n' < "$sk_file" 2>/dev/null)" || fail "凭据文件不可读"
    [ -n "$ak" ] && [ -n "$sk" ] || fail "凭据文件缺失或为空"
    for v in RUSTFS_ACCESS_KEY RUSTFS_SECRET_KEY RUSTFS_ROOT_USER RUSTFS_ROOT_PASSWORD; do
      [ -z "${!v:-}" ] || fail "$v 不得以明文环境变量提供"
    done
    for x in "$ak" "$sk"; do
      case "$x" in
        rustfsadmin|minioadmin|*REPLACE*|*CHANGEME*|*'<'*)
          fail "凭据仍是公开默认值或占位值"
          ;;
      esac
    done
    [ "${#ak}" -ge 8 ] && [ "${#sk}" -ge 32 ] || fail "访问键至少 8 字符，密钥至少 32 字符"
    ;;
  probe)
    endpoint="${2:-}"
    [ -n "$endpoint" ] || fail "usage: check-credentials.sh probe <endpoint>"
    need_curl8
    endpoint="${endpoint%/}"
    code="$(printf 'user = "rustfsadmin:rustfsadmin"\n' |
            curl -sS -o /dev/null -w '%{http_code}' -K - --aws-sigv4 aws:amz:us-east-1:s3 "$endpoint/" 2>/dev/null)" || code=000
    [ "$code" = "403" ] || fail "端点 $endpoint 对公开默认凭据返回 $code（需要 403）"
    ;;
  *)
    fail "usage: check-credentials.sh {files <ak-file> <sk-file>|probe <endpoint>}"
    ;;
esac
