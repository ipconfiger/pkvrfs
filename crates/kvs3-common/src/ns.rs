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
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_json_sorts_and_compacts() {
        let v = json!({"b": 1, "a": {"y": [2, 1], "x": "z"}, "c": null});
        assert_eq!(
            canonical_json(&v),
            r#"{"a":{"x":"z","y":[2,1]},"b":1,"c":null}"#
        );
        let nested = json!({"é": "中文", "a": true});
        assert_eq!(canonical_json(&nested), "{\"a\":true,\"é\":\"中文\"}");
    }

    #[test]
    fn canonical_json_primitives() {
        assert_eq!(canonical_json(&json!(3)), "3");
        assert_eq!(canonical_json(&json!(true)), "true");
        assert_eq!(canonical_json(&json!("x")), "\"x\"");
        assert_eq!(canonical_json(&json!(null)), "null");
    }

    #[test]
    fn ns_id_deterministic_and_sensitive() {
        let f1 = json!({"model_fp": "aaaa", "tokens_per_hash": 128, "groups": [{"g": 0}]});
        let f2 = json!({"groups": [{"g": 0}], "tokens_per_hash": 128, "model_fp": "aaaa"});
        assert_eq!(ns_id_from_fields(&f1), ns_id_from_fields(&f2));
        assert_eq!(ns_id_from_fields(&f1).len(), 16);
        let mut f3 = f1.clone();
        f3["model_fp"] = json!("bbbb");
        assert_ne!(ns_id_from_fields(&f1), ns_id_from_fields(&f3));
    }

    #[test]
    fn sha256_hex_known() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn descriptor_creation_and_diff() {
        let fields = json!({"model_fp": "aa", "tokens_per_hash": 128});
        let d = Descriptor::new("ns", "inst", "2026-12-20T00:00:00Z", fields).unwrap();
        assert_eq!(d.fmt, 1);
        assert_eq!(d.fields_map().unwrap().len(), 2);
        assert_eq!(d.diff_fields(&d), Vec::<String>::new());

        let mut other = d.clone();
        other.fields["tokens_per_hash"] = json!(64);
        other.fields["extra"] = json!(true);
        assert_eq!(
            other.diff_fields(&d),
            vec!["extra".to_string(), "tokens_per_hash".to_string()]
        );
        assert!(matches!(
            Descriptor::new("ns", "i", "t", json!(1)),
            Err(NsError::NotObject)
        ));

        let bad = Descriptor {
            ns_id: "n".into(),
            fmt: 1,
            created_by: "i".into(),
            created_at: "t".into(),
            fields: json!(3),
            bucket: String::new(),
        };
        assert_eq!(bad.fields_map().unwrap_err(), NsError::NotObject);
        let d2 = Descriptor::new("ns", "i", "t", json!({"x": 1})).unwrap();
        assert!(bad.diff_fields(&d2).contains(&"fields".to_string()));
    }

    #[test]
    fn descriptor_missing_field_is_mismatch() {
        let a = Descriptor::new("ns", "i", "t", json!({"model_fp": "a", "k": 1})).unwrap();
        let b = Descriptor::new("ns", "i", "t", json!({"model_fp": "a"})).unwrap();
        assert_eq!(a.diff_fields(&b), vec!["k".to_string()]);
    }

    #[test]
    fn none_hash_fill_rules() {
        let mut a = Descriptor::new("ns", "i", "t", json!({"model_fp": "a"})).unwrap();
        let b = Descriptor::new(
            "ns",
            "i",
            "t",
            json!({"model_fp": "a", "none_hash_fp": "1234"}),
        )
        .unwrap();
        assert!(a.diff_fields(&b).is_empty());
        assert!(a.fill_none_hash("1234"));
        assert!(!a.fill_none_hash("9999"));
        assert!(a.diff_fields(&b).is_empty());
        let c = Descriptor::new(
            "ns",
            "i",
            "t",
            json!({"model_fp": "a", "none_hash_fp": "9999"}),
        )
        .unwrap();
        assert_eq!(a.diff_fields(&c), vec!["none_hash_fp".to_string()]);
        let mut empty = Descriptor::new("ns", "i", "t", json!({"none_hash_fp": ""})).unwrap();
        assert!(empty.fill_none_hash("abc"));
        let mut null = Descriptor::new("ns", "i", "t", json!({"none_hash_fp": null})).unwrap();
        assert!(null.fill_none_hash("abc"));
        let bad = Descriptor {
            ns_id: "n".into(),
            fmt: 1,
            created_by: "i".into(),
            created_at: "t".into(),
            fields: json!([]),
            bucket: String::new(),
        };
        let mut bad = bad;
        assert!(!bad.fill_none_hash("x"));
    }

    #[test]
    fn none_hash_fp_does_not_change_ns_id() {
        let base = serde_json::json!({"model_fp": "aa", "weights_epoch": "static"});
        let mut with_fp = base.clone();
        with_fp["none_hash_fp"] = serde_json::json!("deadbeef");
        assert_eq!(ns_id_from_fields(&base), ns_id_from_fields(&with_fp));
    }
}
