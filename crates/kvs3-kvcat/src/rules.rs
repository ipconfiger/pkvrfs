//! Persistent instance rules (AV-10).

use std::collections::BTreeMap;
use std::sync::Arc;

use kvs3_common::s3::{CallOpts, CondPut, ObjectStore};
use serde::{Deserialize, Serialize};

pub const RULES_MAX: usize = 256;
pub const RULES_MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuleMatch {
    pub instance: String,
    pub bucket: String,
    pub ns: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Rule {
    pub id: String,
    #[serde(rename = "match")]
    pub matcher: RuleMatch,
    pub read: bool,
    pub write: bool,
    pub reason: String,
    pub by: String,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuleSet {
    pub format: u16,
    pub rev: u64,
    pub rules: Vec<Rule>,
}

impl Default for RuleSet {
    fn default() -> Self {
        Self {
            format: 1,
            rev: 0,
            rules: Vec::new(),
        }
    }
}

/// Glob match supporting `*` (only wildcard used in rules).
pub fn glob_match(pattern: &str, value: &str) -> bool {
    if pattern == "*" || pattern.is_empty() {
        return pattern == "*" || value.is_empty();
    }
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    let (mut pi, mut vi) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while vi < v.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == v[vi]) {
            pi += 1;
            vi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = vi;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            vi = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

impl Rule {
    pub fn matches(&self, instance: &str, bucket: &str, ns: &str, now_ms: u64) -> bool {
        if self.expires_at_ms != 0 && now_ms >= self.expires_at_ms {
            return false;
        }
        if !self.matcher.instance.is_empty() && !glob_match(&self.matcher.instance, instance) {
            return false;
        }
        if !self.matcher.bucket.is_empty() && self.matcher.bucket != bucket {
            return false;
        }
        if !self.matcher.ns.is_empty() && self.matcher.ns != ns {
            return false;
        }
        true
    }
}

impl RuleSet {
    pub fn key(meta_bucket: &str, bucket: &str) -> String {
        let _ = meta_bucket;
        format!("kvcat-meta/{bucket}/RULES")
    }

    /// Evaluate all rules: AND semantics (any forbid wins). Returns
    /// `(read_enabled, write_enabled, matched_rule_ids)`.
    pub fn eval(
        &self,
        instance: &str,
        bucket: &str,
        ns: &str,
        now_ms: u64,
    ) -> (bool, bool, Vec<String>) {
        let (mut r, mut w) = (true, true);
        let mut ids = Vec::new();
        for rule in &self.rules {
            if rule.matches(instance, bucket, ns, now_ms) {
                r &= rule.read;
                w &= rule.write;
                ids.push(rule.id.clone());
            }
        }
        (r, w, ids)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.rules.len() > RULES_MAX {
            return Err(format!("at most {RULES_MAX} rules"));
        }
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        if bytes.len() > RULES_MAX_BYTES {
            return Err(format!("RULES exceeds {RULES_MAX_BYTES} bytes"));
        }
        Ok(())
    }

    pub async fn load(
        store: &Arc<dyn ObjectStore>,
        meta_bucket: &str,
        bucket: &str,
    ) -> Result<Option<(RuleSet, String)>, String> {
        let key = Self::key(meta_bucket, bucket);
        let resp = store
            .get(meta_bucket, &key)
            .await
            .map_err(|e| e.to_string())?;
        if resp.status == 404 {
            return Ok(None);
        }
        if resp.status != 200 {
            return Err(format!("RULES get status {}", resp.status));
        }
        let set: RuleSet = serde_json::from_slice(&resp.body).map_err(|e| e.to_string())?;
        let etag = resp
            .header("etag")
            .map(|s| s.to_string())
            .unwrap_or_default();
        Ok(Some((set, etag)))
    }

    pub async fn store(
        &self,
        store: &Arc<dyn ObjectStore>,
        meta_bucket: &str,
        bucket: &str,
        if_match: Option<&str>,
    ) -> Result<CondPut, String> {
        self.validate()?;
        let key = Self::key(meta_bucket, bucket);
        let body = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let meta = BTreeMap::new();
        let opts = CallOpts {
            timeout: Some(std::time::Duration::from_secs(10)),
            ..CallOpts::default()
        };
        match if_match {
            Some(etag) => store
                .put_if_match(meta_bucket, &key, &body, &meta, etag, &opts)
                .await
                .map_err(|e| e.to_string()),
            None => store
                .put_if_absent(meta_bucket, &key, &body, &meta, &opts)
                .await
                .map_err(|e| e.to_string()),
        }
    }
}

#[cfg(test)]
#[path = "tests/rules.rs"]
mod tests;
