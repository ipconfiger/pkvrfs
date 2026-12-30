#!/usr/bin/env bash
# Initialize least-privilege RustFS IAM policies/users for kvs3.
# Idempotent: policies are updated on every run; existing key files are reused
# unless --rotate is given. Secrets are never printed or placed on command lines.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
POLICY_DIR="${KVS3_IAM_DIR:-$SCRIPT_DIR/../iam}"
ENDPOINT="${RUSTFS_ENDPOINT:-http://10.10.0.10:9000}"
ENDPOINT="${ENDPOINT%/}"
META_BUCKET="${KVS3_META_BUCKET:-kvcat-meta}"
DATA_BUCKETS="${KVS3_BUCKETS:-kv-tier1 kv-baseline kv-llama31-8b kv-llama31-70b kv-qwen3-32b kv-dsv3}"
TEMP_BUCKET="${KVS3_TEMP_BUCKET:-}"
TEMP_BUCKETS="${KVS3_TEMP_BUCKETS:-}"
INSTANCE_USER="${KVS3_INSTANCE_USER:-kvs3-instance}"
KVCAT_USER="${KVS3_KVCAT_USER:-kvs3-kvcat}"
INSTANCE_POLICY_NAME="${KVS3_INSTANCE_POLICY_NAME:-kvs3-instance-policy}"
KVCAT_POLICY_NAME="${KVS3_KVCAT_POLICY_NAME:-kvs3-kvcat-policy}"

INSTANCE_CREDS_FILE="${KVS3_INSTANCE_CREDS_FILE:-/etc/kvs3/creds.json}"
KVCAT_ENV_FILE="${KVS3_KVCAT_ENV_FILE:-/etc/kvs3/kvcat.env}"
CREDS_DIR_SET="${KVS3_CREDS_DIR:-}"

ROTATE=0
MIGRATE_EPOCH=0

fail() {
  echo "iam-init: $*" >&2
  exit 78
}

usage() {
  cat <<'EOF'
Usage: iam-init.sh [--rotate] [--migrate-epoch] [--policy-dir DIR] [--creds-dir DIR] [--help]

Creates/updates the two least-privilege accounts (instance and kvcat) in RustFS.
Environment:
  RUSTFS_ENDPOINT (default http://10.10.0.10:9000)
  RUSTFS_ADMIN_AK / RUSTFS_ADMIN_SK (or readable /etc/rustfs/credentials files)
  KVS3_BUCKETS (data buckets; whitespace separated)
  KVS3_TEMP_BUCKET / KVS3_TEMP_BUCKETS (optional temp buckets included in kv-* templating)
  KVS3_META_BUCKET (default kvcat-meta)
  KVS3_INSTANCE_CREDS_FILE (default /etc/kvs3/creds.json, mode 0600)
  KVS3_KVCAT_ENV_FILE (default /etc/kvs3/kvcat.env, mode 0600)
  KVS3_CREDS_DIR (optional directory overriding both credential file paths)
  KVS3_IAM_OUT_DIR (rendered policy directory; default <creds dir>/iam)
  KVS3_IAM_DIR (policy template directory; default ../iam next to this script)
Options:
  --rotate         replace existing account keys: validate new keys (200), write creds, then disable old users
  --migrate-epoch  temporarily allow kvcat GetObject on legacy _epoch.json
  --policy-dir DIR use policy templates from DIR (e.g. deploy/iam/archive)
  --creds-dir DIR  write creds.json and kvcat.env under DIR
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --rotate) ROTATE=1; shift ;;
    --migrate-epoch) MIGRATE_EPOCH=1; shift ;;
    --policy-dir)
      [ "$#" -ge 2 ] || fail "--policy-dir requires a directory"
      POLICY_DIR="$2"; shift 2 ;;
    --policy-dir=*) POLICY_DIR="${1#*=}"; shift ;;
    --creds-dir)
      [ "$#" -ge 2 ] || fail "--creds-dir requires a directory"
      CREDS_DIR_SET="$2"; shift 2 ;;
    --creds-dir=*) CREDS_DIR_SET="${1#*=}"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) fail "unknown option $1 (try --help)" ;;
  esac
done

if [ -n "$CREDS_DIR_SET" ]; then
  INSTANCE_CREDS_FILE="$CREDS_DIR_SET/creds.json"
  KVCAT_ENV_FILE="$CREDS_DIR_SET/kvcat.env"
fi

for f in "$INSTANCE_CREDS_FILE" "$KVCAT_ENV_FILE"; do
  mkdir -p "$(dirname "$f")"
done

# Root admin credentials: prefer environment, fall back to the root credential files.
if [ -z "${RUSTFS_ADMIN_AK:-}" ] && [ -r /etc/rustfs/credentials/access-key ]; then
  RUSTFS_ADMIN_AK="$(tr -d '\r\n' < /etc/rustfs/credentials/access-key)"
fi
if [ -z "${RUSTFS_ADMIN_SK:-}" ] && [ -r /etc/rustfs/credentials/secret-key ]; then
  RUSTFS_ADMIN_SK="$(tr -d '\r\n' < /etc/rustfs/credentials/secret-key)"
fi
[ -n "${RUSTFS_ADMIN_AK:-}" ] && [ -n "${RUSTFS_ADMIN_SK:-}" ] || fail "set RUSTFS_ADMIN_AK/RUSTFS_ADMIN_SK (or readable /etc/rustfs/credentials files)"
ADMIN_AK="$RUSTFS_ADMIN_AK"
ADMIN_SK="$RUSTFS_ADMIN_SK"

command -v python3 >/dev/null 2>&1 || fail "python3 is required for JSON policy handling and key generation"

# Probe first: public default credentials must already be rejected with 403.
CHECK_CRED="${KVS3_CHECK_CREDENTIALS:-}"
if [ -z "$CHECK_CRED" ]; then
  if [ -x "$SCRIPT_DIR/check-credentials.sh" ]; then
    CHECK_CRED="$SCRIPT_DIR/check-credentials.sh"
  elif [ -x /usr/local/lib/kvs3/check-credentials.sh ]; then
    CHECK_CRED=/usr/local/lib/kvs3/check-credentials.sh
  else
    fail "check-credentials.sh not found (set KVS3_CHECK_CREDENTIALS)"
  fi
fi
"$CHECK_CRED" probe "$ENDPOINT"

if [ -n "$TEMP_BUCKETS" ]; then
  TEMP_BUCKET="$TEMP_BUCKET $TEMP_BUCKETS"
fi
BUCKET_LIST="$DATA_BUCKETS $TEMP_BUCKET"
for b in $BUCKET_LIST; do
  case "$b" in
    ''|*[!A-Za-z0-9._-]*) fail "invalid bucket name: $b" ;;
  esac
done
[ -n "${BUCKET_LIST// /}" ] || fail "KVS3_BUCKETS is empty"
case "$META_BUCKET" in
  ''|*[!A-Za-z0-9._-]*) fail "invalid meta bucket name: $META_BUCKET" ;;
esac
for n in "$INSTANCE_USER" "$KVCAT_USER" "$INSTANCE_POLICY_NAME" "$KVCAT_POLICY_NAME"; do
  case "$n" in
    ''|*[!A-Za-z0-9._-]*) fail "invalid IAM name: $n" ;;
  esac
done

resolve_policy_file() {
  local base_name="$1" found=""
  if [ -f "$POLICY_DIR/$base_name" ]; then
    echo "$POLICY_DIR/$base_name"
    return 0
  fi
  found="$(find "$POLICY_DIR" -maxdepth 1 -type f -name "${base_name%.json}-*.json" | sort | head -1 || true)"
  [ -n "$found" ] || fail "policy template not found: $POLICY_DIR/$base_name"
  echo "$found"
}

INSTANCE_TEMPLATE="$(resolve_policy_file instance-policy.json)"
KVCAT_TEMPLATE="$(resolve_policy_file kvcat-policy.json)"

IAM_OUT_DIR="${KVS3_IAM_OUT_DIR:-$(dirname "$INSTANCE_CREDS_FILE")/iam}"
mkdir -p "$IAM_OUT_DIR"
INSTANCE_POLICY_FILE="$IAM_OUT_DIR/instance-policy.json"
KVCAT_POLICY_FILE="$IAM_OUT_DIR/kvcat-policy.json"

render_policy() {
  local src="$1" dst="$2" migrate="$3"
  KVS3_RENDER_BUCKETS="$BUCKET_LIST" KVS3_RENDER_META="$META_BUCKET" KVS3_RENDER_MIGRATE="$migrate" \
    python3 - "$src" "$dst" <<'PY'
import json
import os
import sys

src, dst = sys.argv[1], sys.argv[2]
buckets = list(dict.fromkeys(os.environ["KVS3_RENDER_BUCKETS"].split()))
meta = os.environ["KVS3_RENDER_META"]
migrate = os.environ["KVS3_RENDER_MIGRATE"] == "1"

with open(src, "r", encoding="utf-8") as fh:
    policy = json.load(fh)

def expand_resources(resources):
    out = []
    seen = set()
    for res in resources if isinstance(resources, list) else [resources]:
        if not isinstance(res, str):
            continue
        parts = res.split("kv-*")
        if len(parts) == 1:
            variants = [res]
        else:
            variants = [""]
            for part in parts[:-1]:
                variants = [v + part + b for v in variants for b in buckets]
            variants = [v + parts[-1] for v in variants]
        for v in variants:
            if v.startswith("arn:aws:s3:::kvcat-meta"):
                v = "arn:aws:s3:::" + meta + v[len("arn:aws:s3:::kvcat-meta"):]
            if v not in seen:
                seen.add(v)
                out.append(v)
    return out

for stmt in policy.get("Statement", []):
    if "Resource" in stmt:
        stmt["Resource"] = expand_resources(stmt["Resource"])

if migrate:
    policy.setdefault("Statement", []).append({
        "Sid": "EpochLegacy",
        "Effect": "Allow",
        "Action": ["s3:GetObject"],
        "Resource": [f"arn:aws:s3:::{meta}/_epoch.json"],
    })

with open(dst, "w", encoding="utf-8") as fh:
    json.dump(policy, fh, indent=2)
    fh.write("\n")
PY
  chmod 0600 "$dst"
}

render_policy "$INSTANCE_TEMPLATE" "$INSTANCE_POLICY_FILE" 0
render_policy "$KVCAT_TEMPLATE" "$KVCAT_POLICY_FILE" "$MIGRATE_EPOCH"

TMP_DIR="$(umask 077 && mktemp -d)"
TMP_OUT="$(umask 077 && mktemp)"
trap 'rm -rf "$TMP_DIR"; rm -f "$TMP_OUT"' EXIT

read_creds_json() {
  [ -f "$1" ] || return 0
  python3 - "$1" <<'PY' 2>/dev/null || true
import json, sys
try:
    with open(sys.argv[1], "r", encoding="utf-8") as fh:
        d = json.load(fh)
    ak = d.get("access_key_id", "")
    sk = d.get("secret_access_key", "")
    if isinstance(ak, str) and isinstance(sk, str) and ak and sk:
        print(ak)
        print(sk)
except Exception:
    pass
PY
}

read_creds_env() {
  [ -f "$1" ] || return 0
  python3 - "$1" <<'PY' 2>/dev/null || true
import sys
ak = sk = ""
try:
    with open(sys.argv[1], "r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line.startswith("AWS_ACCESS_KEY_ID="):
                ak = line.split("=", 1)[1].strip().strip('"').strip("'")
            elif line.startswith("AWS_SECRET_ACCESS_KEY="):
                sk = line.split("=", 1)[1].strip().strip('"').strip("'")
except Exception:
    pass
if ak and sk:
    print(ak)
    print(sk)
PY
}

gen_hex() {
  python3 -c 'import secrets, sys; print(secrets.token_hex(int(sys.argv[1])))' "$1"
}

write_instance_creds() {
  local dst="$1" ak="$2" sk="$3" dir tmp
  dir="$(dirname "$dst")"
  mkdir -p "$dir"
  tmp="$(umask 077 && mktemp "$dir/.creds.XXXXXX")"
  printf '{"access_key_id":"%s","secret_access_key":"%s","session_token":null}\n' "$ak" "$sk" > "$tmp"
  chmod 0600 "$tmp"
  mv -f "$tmp" "$dst"
  chmod 0600 "$dst"
}

write_kvcat_env() {
  local dst="$1" ak="$2" sk="$3" dir tmp
  dir="$(dirname "$dst")"
  mkdir -p "$dir"
  tmp="$(umask 077 && mktemp "$dir/.kvcat-env.XXXXXX")"
  printf 'AWS_ACCESS_KEY_ID=%s\nAWS_SECRET_ACCESS_KEY=%s\n' "$ak" "$sk" > "$tmp"
  chmod 0600 "$tmp"
  mv -f "$tmp" "$dst"
  chmod 0600 "$dst"
}

INSTANCE_AK=""
INSTANCE_SK=""
KVCAT_AK=""
KVCAT_SK=""
OLD_INSTANCE_AK=""
OLD_INSTANCE_SK=""
OLD_KVCAT_AK=""
OLD_KVCAT_SK=""

# Always read the previous keys so --rotate can disable the old users after the
# new credentials are proven valid.
mapfile -t existing < <(read_creds_json "$INSTANCE_CREDS_FILE")
if [ "${#existing[@]}" -ge 2 ]; then
  OLD_INSTANCE_AK="${existing[0]}"
  OLD_INSTANCE_SK="${existing[1]}"
fi
mapfile -t existing_env < <(read_creds_env "$KVCAT_ENV_FILE")
if [ "${#existing_env[@]}" -ge 2 ]; then
  OLD_KVCAT_AK="${existing_env[0]}"
  OLD_KVCAT_SK="${existing_env[1]}"
fi

if [ "$ROTATE" = "0" ]; then
  INSTANCE_AK="$OLD_INSTANCE_AK"; INSTANCE_SK="$OLD_INSTANCE_SK"
  KVCAT_AK="$OLD_KVCAT_AK"; KVCAT_SK="$OLD_KVCAT_SK"
fi

if [ -z "$INSTANCE_AK" ] || [ -z "$INSTANCE_SK" ]; then
  INSTANCE_AK="kvs3inst$(gen_hex 4)"
  INSTANCE_SK="$(gen_hex 32)"
fi
if [ -z "$KVCAT_AK" ] || [ -z "$KVCAT_SK" ]; then
  KVCAT_AK="kvs3kvcat$(gen_hex 4)"
  KVCAT_SK="$(gen_hex 32)"
fi
if [ "$ROTATE" = "1" ]; then
  while [ "$INSTANCE_AK" = "$OLD_INSTANCE_AK" ]; do INSTANCE_AK="kvs3inst$(gen_hex 4)"; done
  while [ "$KVCAT_AK" = "$OLD_KVCAT_AK" ]; do KVCAT_AK="kvs3kvcat$(gen_hex 4)"; done
fi
# Credential files are written only after the new users are validated so a
# failed rotation never replaces working keys with unusable ones.

request_admin() {
  local method="$1" path="$2" body_file="${3:-}"
  local args=(-sS -o "$TMP_OUT" -w '%{http_code}' -K - --aws-sigv4 "aws:amz:us-east-1:s3" -X "$method")
  if [ -n "$body_file" ]; then
    args+=(-H 'content-type: application/json' --data-binary "@$body_file")
  fi
  printf 'user = "%s:%s"\n' "$ADMIN_AK" "$ADMIN_SK" | curl "${args[@]}" "$ENDPOINT$path"
}

print_manual_steps() {
  local creds_note
  if [ "$ROTATE" = "0" ]; then
    write_instance_creds "$INSTANCE_CREDS_FILE" "$INSTANCE_AK" "$INSTANCE_SK"
    write_kvcat_env "$KVCAT_ENV_FILE" "$KVCAT_AK" "$KVCAT_SK"
    creds_note="凭据文件已按 0600 写入（$INSTANCE_CREDS_FILE, $KVCAT_ENV_FILE），脚本不会回显密钥内容。"
  else
    creds_note="--rotate 未写入新凭据文件：现有凭据文件保持不变（旧密钥仍有效）；请先手工创建新用户并验证后再更新文件并禁用旧用户。"
  fi
  cat >&2 <<EOF
iam-init: RustFS admin API 返回 404，无法自动创建策略/用户。等价的手工步骤：
  1. 用管理员 curl（-K - 从标准输入读 user，勿把密钥放命令行）分别提交策略：
     PUT $ENDPOINT/rustfs/admin/v3/add-canned-policy?name=$INSTANCE_POLICY_NAME
         请求体: $INSTANCE_POLICY_FILE
     PUT $ENDPOINT/rustfs/admin/v3/add-canned-policy?name=$KVCAT_POLICY_NAME
         请求体: $KVCAT_POLICY_FILE
  2. 从 $INSTANCE_CREDS_FILE 读取密钥前提条件下创建用户 $INSTANCE_USER (body 需含 "status":"enabled")：
     PUT $ENDPOINT/rustfs/admin/v3/add-user?accessKey=<instance-access-key>
  3. 同样从 $KVCAT_ENV_FILE 读取密钥创建用户 $KVCAT_USER (body 需含 "status":"enabled")：
     PUT $ENDPOINT/rustfs/admin/v3/add-user?accessKey=<kvcat-access-key>
  4. 绑定策略：
     PUT $ENDPOINT/rustfs/admin/v3/set-user-or-group-policy?policyName=$INSTANCE_POLICY_NAME&userOrGroup=$INSTANCE_USER&isGroup=false
     PUT $ENDPOINT/rustfs/admin/v3/set-user-or-group-policy?policyName=$KVCAT_POLICY_NAME&userOrGroup=$KVCAT_USER&isGroup=false
  $creds_note
EOF
}

admin_expect() {
  local method="$1" path="$2" body_file="$3" desc="$4" code
  code="$(request_admin "$method" "$path" "$body_file")" || code=000
  case "$code" in
    200|201|204) return 0 ;;
    404|405|501)
      echo "iam-init: admin API $desc 不可用（HTTP $code）" >&2
      print_manual_steps
      exit 78
      ;;
    *)
      echo "iam-init: admin request $method $path failed: HTTP $code $(head -c 400 "$TMP_OUT" 2>/dev/null || true)" >&2
      return 1
      ;;
  esac
}

create_policy() {
  local name="$1" file="$2"
  admin_expect PUT "/rustfs/admin/v3/add-canned-policy?name=$name" "$file" "add-canned-policy($name)"
}

add_user() {
  local user="$1" secret="$2"
  local body="$TMP_DIR/add-user-$user.json" rc=0
  ( umask 077; printf '{"secretKey":"%s","status":"enabled"}\n' "$secret" > "$body" )
  chmod 0600 "$body"
  admin_expect PUT "/rustfs/admin/v3/add-user?accessKey=$user" "$body" "add-user($user)" || rc=$?
  ( umask 077; : > "$body" ) || true
  rm -f "$body"
  return "$rc"
}

set_user_policy() {
  local user="$1" policy_name="$2"
  admin_expect PUT "/rustfs/admin/v3/set-user-or-group-policy?policyName=$policy_name&userOrGroup=$user&isGroup=false" "" "set-user-or-group-policy($user)"
}

list_bucket_code() {
  local ak="$1" sk="$2" bucket="$3" code
  code="$(printf 'user = "%s:%s"\n' "$ak" "$sk" |
          curl -sS -o "$TMP_OUT" -w '%{http_code}' -K - \
            --aws-sigv4 "aws:amz:us-east-1:s3" \
            "$ENDPOINT/$bucket?list-type=2&max-keys=0" 2>/dev/null)" || code=000
  printf '%s' "$code"
}

validate_user_creds() {
  local label="$1" ak="$2" sk="$3" bucket="$4" code
  code="$(list_bucket_code "$ak" "$sk" "$bucket")" || code=000
  if [ "$code" != "200" ]; then
    echo "iam-init: 新凭据 $label 验证失败（HTTP $code），保留旧凭据文件与旧用户不变" >&2
    return 1
  fi
}

disable_old_key() {
  local label="$1" old_user="$2" old_sk="$3" new_user="$4" bucket="$5" code
  [ -n "$old_user" ] || return 0
  [ "$old_user" != "$new_user" ] || return 0
  code="$(request_admin GET "/rustfs/admin/v3/user-info?accessKey=$old_user")" || code=000
  case "$code" in
    200) ;;
    404)
      echo "iam-init: 旧 $label 用户 $old_user 已不存在，无需禁用" >&2
      return 0
      ;;
    *)
      echo "iam-init: 无法查询旧 $label 用户 $old_user: HTTP $code $(head -c 400 "$TMP_OUT" 2>/dev/null || true)" >&2
      return 1
      ;;
  esac
  code="$(request_admin PUT "/rustfs/admin/v3/set-user-status?accessKey=$old_user&status=disabled" "")" || code=000
  case "$code" in
    200|201|204) ;;
    *)
      echo "iam-init: 禁用旧 $label 用户 $old_user 失败: HTTP $code $(head -c 400 "$TMP_OUT" 2>/dev/null || true)" >&2
      return 1
      ;;
  esac
  if [ -n "$old_sk" ]; then
    code="$(list_bucket_code "$old_user" "$old_sk" "$bucket")" || code=000
    if [ "$code" = "200" ]; then
      echo "iam-init: 旧 $label 凭据 $old_user 禁用后仍可访问（HTTP 200）" >&2
      return 1
    fi
  fi
}

create_policy "$INSTANCE_POLICY_NAME" "$INSTANCE_POLICY_FILE"
create_policy "$KVCAT_POLICY_NAME" "$KVCAT_POLICY_FILE"
# RustFS keys users by their accessKey; the generated access keys are the
# identities used by add-user and set-user-or-group-policy.
add_user "$INSTANCE_AK" "$INSTANCE_SK"
add_user "$KVCAT_AK" "$KVCAT_SK"
set_user_policy "$INSTANCE_AK" "$INSTANCE_POLICY_NAME"
set_user_policy "$KVCAT_AK" "$KVCAT_POLICY_NAME"

FIRST_DATA_BUCKET=""
for b in $BUCKET_LIST; do FIRST_DATA_BUCKET="$b"; break; done
# Validate both new keys with an authenticated 200 before disabling old keys.
validate_user_creds instance "$INSTANCE_AK" "$INSTANCE_SK" "$FIRST_DATA_BUCKET"
validate_user_creds kvcat "$KVCAT_AK" "$KVCAT_SK" "$META_BUCKET"

write_instance_creds "$INSTANCE_CREDS_FILE" "$INSTANCE_AK" "$INSTANCE_SK"
write_kvcat_env "$KVCAT_ENV_FILE" "$KVCAT_AK" "$KVCAT_SK"

if [ "$ROTATE" = "1" ]; then
  rotate_failed=0
  disable_old_key instance "$OLD_INSTANCE_AK" "$OLD_INSTANCE_SK" "$INSTANCE_AK" "$FIRST_DATA_BUCKET" || rotate_failed=1
  disable_old_key kvcat "$OLD_KVCAT_AK" "$OLD_KVCAT_SK" "$KVCAT_AK" "$META_BUCKET" || rotate_failed=1
  [ "$rotate_failed" = "0" ] || { echo "iam-init: --rotate 未能禁用全部旧用户；新凭据已写入并可用" >&2; exit 1; }
fi

echo "iam initialized: policies=$INSTANCE_POLICY_NAME,$KVCAT_POLICY_NAME users=$INSTANCE_AK,$KVCAT_AK creds=$INSTANCE_CREDS_FILE,$KVCAT_ENV_FILE policy_out=$IAM_OUT_DIR"
if [ "$MIGRATE_EPOCH" = "1" ]; then
  echo "WARN: --migrate-epoch 已临时允许 kvcat 读取旧 _epoch.json；迁移完成后重新运行不带该选项以撤销" >&2
fi