//! Minimal IAM policy evaluator for mocks3 (EN-12).
//!
//! Loads the real deploy/iam/*.json policy files so mocks3 enforces the same
//! least-privilege grants as RustFS 1.1.0. Unsupported IAM syntax is rejected
//! at startup rather than silently ignored.

use std::fs;
use std::path::Path;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stmt {
    pub allow: bool,
    pub actions: Vec<String>,
    pub resources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    stmts: Vec<Stmt>,
}

fn as_vec(value: &Value, field: &str, stmt_idx: usize) -> Result<Vec<String>, String> {
    match value {
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(format!("statement {stmt_idx}: {field} 必须是字符串数组"));
                };
                out.push(s.to_string());
            }
            Ok(out)
        }
        _ => Err(format!(
            "statement {stmt_idx}: {field} 必须是字符串或字符串数组"
        )),
    }
}

fn check_unsupported(obj: &serde_json::Map<String, Value>, stmt_idx: usize) -> Result<(), String> {
    for forbidden in ["Condition", "NotAction", "NotResource", "Principal"] {
        if obj.contains_key(forbidden) {
            return Err(format!(
                "statement {stmt_idx}: 不支持的 IAM 语法 {forbidden}"
            ));
        }
    }
    Ok(())
}

impl Policy {
    pub fn parse(json: &str) -> Result<Self, String> {
        let doc: Value = serde_json::from_str(json).map_err(|e| format!("policy JSON: {e}"))?;
        let Some(root) = doc.as_object() else {
            return Err("policy 根必须是对象".to_string());
        };
        let Some(statements) = root.get("Statement") else {
            return Err("policy 缺少 Statement".to_string());
        };
        let Some(list) = statements.as_array() else {
            return Err("policy Statement 必须是数组".to_string());
        };
        let mut stmts = Vec::with_capacity(list.len());
        for (idx, stmt) in list.iter().enumerate() {
            let Some(obj) = stmt.as_object() else {
                return Err(format!("statement {idx}: 必须是对象"));
            };
            check_unsupported(obj, idx)?;
            let effect = obj
                .get("Effect")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("statement {idx}: 缺少 Effect"))?;
            let allow = match effect {
                "Allow" => true,
                "Deny" => false,
                other => return Err(format!("statement {idx}: 未知 Effect {other}")),
            };
            let actions = as_vec(
                obj.get("Action")
                    .ok_or_else(|| format!("statement {idx}: 缺少 Action"))?,
                "Action",
                idx,
            )?;
            let resources = as_vec(
                obj.get("Resource")
                    .ok_or_else(|| format!("statement {idx}: 缺少 Resource"))?,
                "Resource",
                idx,
            )?;
            if actions.is_empty() || resources.is_empty() {
                return Err(format!("statement {idx}: Action/Resource 不能为空"));
            }
            stmts.push(Stmt {
                allow,
                actions,
                resources,
            });
        }
        Ok(Self { stmts })
    }

    pub fn allows(&self, action: &str, arn: &str) -> bool {
        let hit = |s: &Stmt| {
            s.actions.iter().any(|p| wild(p, action)) && s.resources.iter().any(|p| wild(p, arn))
        };
        !self.stmts.iter().any(|s| !s.allow && hit(s))
            && self.stmts.iter().any(|s| s.allow && hit(s))
    }

    /// Full-access policy used by the legacy --access-key/--secret-key mode.
    pub fn full_access() -> Self {
        Self {
            stmts: vec![Stmt {
                allow: true,
                actions: vec!["*".to_string()],
                resources: vec!["*".to_string()],
            }],
        }
    }
}

/// IAM wildcard match: `*` matches any sequence (including `/`), `?` one byte.
/// Iterative two-pointer, O(n*m) worst case, no recursion.
pub fn wild(pattern: &str, value: &str) -> bool {
    let p = pattern.as_bytes();
    let s = value.as_bytes();
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            mark = si;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[derive(Debug, Clone)]
pub struct Account {
    pub access_key: String,
    pub secret_key: String,
    pub policy: Policy,
}

#[derive(Debug, Clone, Default)]
pub struct Auth {
    pub accounts: Vec<Account>,
    /// When true, requests must match one of `accounts` and pass policy checks.
    pub enforce: bool,
}

impl Auth {
    /// Legacy single-credential mode: same credential for everything (full access).
    pub fn legacy(access_key: &str, secret_key: &str) -> Self {
        Self {
            accounts: vec![Account {
                access_key: access_key.to_string(),
                secret_key: secret_key.to_string(),
                policy: Policy::full_access(),
            }],
            enforce: false,
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("读取 accounts {} 失败: {e}", path.display()))?;
        let doc: Value =
            serde_json::from_str(&raw).map_err(|e| format!("accounts JSON 解析失败: {e}"))?;
        let items = match &doc {
            Value::Array(a) => a.clone(),
            Value::Object(o) => {
                if let Some(Value::Array(a)) = o.get("accounts") {
                    a.clone()
                } else {
                    vec![doc.clone()]
                }
            }
            _ => return Err("accounts 文件必须是对象或数组".to_string()),
        };
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        let mut accounts = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                return Err(format!("account {idx}: 必须是对象"));
            };
            let get = |key: &str| -> Result<String, String> {
                obj.get(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .ok_or_else(|| format!("account {idx}: 缺少 {key}"))
            };
            let access_key = get("access_key")?;
            let secret_key = get("secret_key")?;
            let policy_file = get("policy_file")?;
            if accounts
                .iter()
                .any(|a: &Account| a.access_key == access_key)
            {
                return Err(format!("account {idx}: access_key 重复 {access_key}"));
            }
            let policy_path = {
                let p = Path::new(&policy_file);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base.join(p)
                }
            };
            let policy_text = fs::read_to_string(&policy_path).map_err(|e| {
                format!(
                    "account {idx}: 读取策略 {} 失败: {e}",
                    policy_path.display()
                )
            })?;
            let policy = Policy::parse(&policy_text)
                .map_err(|e| format!("account {idx} ({}): {e}", policy_path.display()))?;
            accounts.push(Account {
                access_key,
                secret_key,
                policy,
            });
        }
        if accounts.is_empty() {
            return Err("accounts 文件没有账号".to_string());
        }
        Ok(Self {
            accounts,
            enforce: true,
        })
    }

    pub fn find(&self, access_key: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.access_key == access_key)
    }

    /// Full-access bypass in legacy (non-enforced) mode.
    pub fn allows(&self, account: Option<&Account>, action: &str, arn: &str) -> bool {
        if !self.enforce {
            return true;
        }
        account
            .map(|a| a.policy.allows(action, arn))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: &str = r#"{
      "Version": "2012-10-17",
      "Statement": [
        {"Sid":"Allow","Effect":"Allow","Action":["s3:GetObject"],"Resource":["arn:aws:s3:::kv-*/kv/*"]},
        {"Sid":"DenyLease","Effect":"Deny","Action":["s3:DeleteObject"],"Resource":["arn:aws:s3:::kvcat-meta/*/LEASE"]}
      ]
    }"#;

    #[test]
    fn wildcard_semantics() {
        assert!(wild("*", "anything/with/slash"));
        assert!(wild("kv/*", "kv/a/b"));
        assert!(wild("a?c", "abc"));
        assert!(!wild("a?c", "ac"));
        assert!(wild("kv-*/kv/*", "kv-tier1/kv/ns/a"));
        assert!(wild("", ""));
        assert!(!wild("", "x"));
        assert!(wild("**a", "xxa"));
        assert!(wild("kvcat-meta/*/LEASE", "kvcat-meta/kv-tier1/LEASE"));
        assert!(!wild("kvcat-meta/*/LEASE", "kvcat-meta/kv-tier1/LEASE/x"));
    }

    #[test]
    fn allow_and_explicit_deny() {
        let p = Policy::parse(POLICY).unwrap();
        assert!(p.allows("s3:GetObject", "arn:aws:s3:::kv-tier1/kv/a"));
        assert!(!p.allows("s3:PutObject", "arn:aws:s3:::kv-tier1/kv/a"));
        let deny = Policy::parse(
            r#"{"Statement":[{"Effect":"Allow","Action":["s3:*"],"Resource":["*"]},
                             {"Effect":"Deny","Action":["s3:DeleteObject"],"Resource":["arn:aws:s3:::kvcat-meta/*/LEASE"]}]}"#,
        )
        .unwrap();
        assert!(deny.allows("s3:DeleteObject", "arn:aws:s3:::kv-tier1/kv/a"));
        assert!(!deny.allows("s3:DeleteObject", "arn:aws:s3:::kvcat-meta/kv-tier1/LEASE"));
    }

    #[test]
    fn unsupported_syntax_is_rejected_with_statement() {
        for (field, value) in [
            ("Condition", r#"{"StringEquals":{"s3:prefix":"x"}}"#),
            ("NotAction", r#""s3:PutObject""#),
            ("NotResource", r#""arn:aws:s3:::x""#),
            ("Principal", r#""*""#),
        ] {
            let json = format!(
                r#"{{"Statement":[{{"Effect":"Allow","Action":["s3:GetObject"],"Resource":["*"],"{field}":{value}}}]}}"#
            );
            let err = Policy::parse(&json).unwrap_err();
            assert!(err.contains(field), "{err}");
            assert!(err.contains("statement 0"), "{err}");
        }
        assert!(
            Policy::parse(r#"{"Statement":[{"Effect":"Maybe","Action":"x","Resource":"y"}]}"#)
                .is_err()
        );
        assert!(Policy::parse("not json").is_err());
    }

    #[test]
    fn loads_deploy_policies() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/iam");
        let inst =
            Policy::parse(&fs::read_to_string(root.join("instance-policy.json")).unwrap()).unwrap();
        let kvcat =
            Policy::parse(&fs::read_to_string(root.join("kvcat-policy.json")).unwrap()).unwrap();
        assert!(inst.allows("s3:GetObject", "arn:aws:s3:::kv-tier1/kv/ns/aa/bb/h-g0.kv"));
        assert!(!inst.allows(
            "s3:DeleteObject",
            "arn:aws:s3:::kv-tier1/kv/ns/aa/bb/h-g0.kv"
        ));
        assert!(kvcat.allows(
            "s3:DeleteObject",
            "arn:aws:s3:::kv-tier1/kv/ns/aa/bb/h-g0.kv"
        ));
        assert!(!kvcat.allows("s3:PutObject", "arn:aws:s3:::kv-tier1/kv/ns/aa/bb/h-g0.kv"));
        assert!(!kvcat.allows(
            "s3:DeleteObject",
            "arn:aws:s3:::kvcat-meta/kvcat-meta/kv-tier1/LEASE"
        ));
    }
}
