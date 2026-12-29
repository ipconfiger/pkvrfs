use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum NsError {
    #[error("descriptor fields must be an object")]
    NotObject,
    #[error("missing field: {0}")]
    MissingField(String),
}

/// Deterministic JSON: keys sorted lexicographically, no whitespace, UTF-8.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap());
                out.push(':');
                write_canonical(&map[*k], out);
            }
            out.push('}');
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, v) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(v, out);
            }
            out.push(']');
        }
        _ => out.push_str(&serde_json::to_string(value).unwrap()),
    }
}

pub fn ns_id_from_fields(fields: &Value) -> String {
    // none_hash_fp is discovered after the descriptor is first built; it is
    // stored for cross-instance verification but must not change the namespace id.
    let cleaned = match fields.as_object() {
        Some(obj) if obj.contains_key("none_hash_fp") => {
            let mut v = fields.clone();
            if let Some(m) = v.as_object_mut() {
                m.remove("none_hash_fp");
            }
            Some(v)
        }
        _ => None,
    };
    let canonical = canonical_json(cleaned.as_ref().unwrap_or(fields));
    let digest = Sha256::digest(canonical.as_bytes());
    hex::encode(&digest[..8])
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Namespace descriptor stored at _ns/<ns_id>.json and in kvcat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Descriptor {
    pub ns_id: String,
    pub fmt: u32,
    pub created_by: String,
    pub created_at: String,
    #[serde(default)]
    pub fields: Value,
    /// Data bucket this namespace belongs to. Top-level field, never part of
    /// fields/ns_id; empty on older descriptors.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bucket: String,
}

impl Descriptor {
    pub fn new(
        ns_id: impl Into<String>,
        created_by: impl Into<String>,
        created_at: impl Into<String>,
        fields: Value,
    ) -> Result<Self, NsError> {
        if !fields.is_object() {
            return Err(NsError::NotObject);
        }
        Ok(Self {
            ns_id: ns_id.into(),
            fmt: 1,
            created_by: created_by.into(),
            created_at: created_at.into(),
            fields,
            bucket: String::new(),
        })
    }

    pub fn fields_map(&self) -> Result<&serde_json::Map<String, Value>, NsError> {
        self.fields.as_object().ok_or(NsError::NotObject)
    }

    /// Compare descriptors field by field. Missing keys count as mismatch,
    /// except none_hash_fp which may be filled in later.
    pub fn diff_fields(&self, other: &Self) -> Vec<String> {
        let empty = serde_json::Map::new();
        let a = self.fields.as_object().unwrap_or(&empty);
        let b = other.fields.as_object().unwrap_or(&empty);
        let mut keys: Vec<String> = a.keys().chain(b.keys()).cloned().collect();
        keys.sort();
        keys.dedup();
        let mut out = Vec::new();
        for k in keys {
            let av = a.get(&k);
            let bv = b.get(&k);
            if k == "none_hash_fp" {
                let a_empty = av.map(is_empty_value).unwrap_or(true);
                let b_empty = bv.map(is_empty_value).unwrap_or(true);
                if a_empty || b_empty {
                    continue;
                }
            }
            if av != bv {
                out.push(k);
            }
        }
        if (!self.fields.is_object() || !other.fields.is_object())
            && !out.iter().any(|x| x == "fields")
        {
            out.push("fields".to_string());
        }
        out
    }

    pub fn fill_none_hash(&mut self, fp: &str) -> bool {
        let Ok(map) = self.fields.as_object_mut().ok_or(NsError::NotObject) else {
            return false;
        };
        match map.get("none_hash_fp") {
            Some(v) if !is_empty_value(v) => false,
            _ => {
                map.insert("none_hash_fp".to_string(), Value::String(fp.to_string()));
                true
            }
        }
    }
}

fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
#[path = "tests/ns.rs"]
mod tests;
