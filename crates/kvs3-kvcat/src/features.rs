//! Feature container for kvcat configuration (CP-01, ADR-19).
//!
//! Unknown keys warn (they may belong to a newer binary) instead of failing
//! startup; known keys with the wrong type are configuration errors; unknown
//! enum values fall back to the default with a warning so a new config value
//! can still boot an older binary.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Bool,
    U64 { min: u64, max: u64 },
    F64 { min: f64, max: f64 },
    Enum(&'static [&'static str]),
    StrList,
    Table,
}

impl Kind {
    pub fn type_name(&self) -> &'static str {
        match self {
            Kind::Bool => "bool",
            Kind::U64 { .. } => "u64",
            Kind::F64 { .. } => "f64",
            Kind::Enum(_) => "enum",
            Kind::StrList => "string[]",
            Kind::Table => "table",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FeatureSpec {
    pub name: &'static str,
    pub kind: Kind,
    pub default: &'static str,
    pub item: &'static str,
    pub flip_gate: &'static str,
    pub remove_by: &'static str,
}

/// Single registry for all kvcat feature switches. Each later work item adds
/// one row; `kvcat --print-features` emits this list as JSON.
pub const SPECS: &[FeatureSpec] = &[
    FeatureSpec {
        name: "segment_v1_unsafe",
        kind: Kind::Bool,
        default: "false",
        item: "CP-01",
        flip_gate: "-",
        remove_by: "R5.5",
    },
    FeatureSpec {
        name: "legacy_epoch_import",
        kind: Kind::Bool,
        default: "false",
        item: "CP-01",
        flip_gate: "-",
        remove_by: "R5.4",
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Features {
    pub segment_v1_unsafe: bool,
    pub legacy_epoch_import: bool,
}

#[derive(Serialize)]
struct SpecJson<'a> {
    name: &'a str,
    kind: &'a str,
    default: &'a str,
    item: &'a str,
    flip_gate: &'a str,
    remove_by: &'a str,
}

pub fn specs_json() -> String {
    let rows: Vec<SpecJson> = SPECS
        .iter()
        .map(|s| SpecJson {
            name: s.name,
            kind: s.kind.type_name(),
            default: s.default,
            item: s.item,
            flip_gate: s.flip_gate,
            remove_by: s.remove_by,
        })
        .collect();
    serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".to_string())
}

/// Parse the `[features]` TOML table into typed Features. Returns the parsed
/// values plus human-readable warnings for unknown keys and unknown enum
/// values.
pub fn parse(t: &toml::Table) -> Result<(Features, Vec<String>), String> {
    let mut out = Features::default();
    let mut warnings = Vec::new();
    for (key, value) in t {
        let Some(spec) = SPECS.iter().find(|s| s.name == key.as_str()) else {
            warnings.push(format!(
                "config_unknown_feature: unknown feature key '{key}'"
            ));
            continue;
        };
        match spec.name {
            "segment_v1_unsafe" => {
                out.segment_v1_unsafe = parse_bool(key, value)?;
            }
            "legacy_epoch_import" => {
                out.legacy_epoch_import = parse_bool(key, value)?;
            }
            _ => match &spec.kind {
                Kind::Bool => {
                    let _ = parse_bool(key, value)?;
                }
                Kind::U64 { min, max } => {
                    let v = value
                        .as_integer()
                        .ok_or_else(|| format!("feature '{key}' must be an integer"))?;
                    if v < 0 || (v as u64) < *min || (v as u64) > *max {
                        return Err(format!("feature '{key}' out of range {min}..={max}"));
                    }
                }
                Kind::F64 { min, max } => {
                    let v = value
                        .as_float()
                        .or_else(|| value.as_integer().map(|i| i as f64))
                        .ok_or_else(|| format!("feature '{key}' must be a number"))?;
                    if !v.is_finite() || v < *min || v > *max {
                        return Err(format!("feature '{key}' out of range {min}..={max}"));
                    }
                }
                Kind::Enum(allowed) => {
                    let s = value
                        .as_str()
                        .ok_or_else(|| format!("feature '{key}' must be a string"))?;
                    if !allowed.contains(&s) {
                        warnings.push(format!(
                            "feature '{key}' has unknown value '{s}'; using default '{}'",
                            spec.default
                        ));
                    }
                }
                Kind::StrList => {
                    if !value.is_array() {
                        return Err(format!("feature '{key}' must be an array of strings"));
                    }
                    if let Some(arr) = value.as_array() {
                        if arr.iter().any(|v| v.as_str().is_none()) {
                            return Err(format!("feature '{key}' must be an array of strings"));
                        }
                    }
                }
                Kind::Table => {
                    if !value.is_table() {
                        return Err(format!("feature '{key}' must be a table"));
                    }
                }
            },
        }
    }
    Ok((out, warnings))
}

fn parse_bool(key: &str, value: &toml::Value) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| format!("feature '{key}' must be a boolean"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_known_unknown_and_wrong_type() {
        let mut t = toml::Table::new();
        t.insert("segment_v1_unsafe".into(), toml::Value::Boolean(true));
        t.insert("foo".into(), toml::Value::Integer(1));
        let (f, warnings) = parse(&t).unwrap();
        assert!(f.segment_v1_unsafe);
        assert!(!f.legacy_epoch_import);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("foo"));
        let mut bad = toml::Table::new();
        bad.insert(
            "segment_v1_unsafe".into(),
            toml::Value::String("yes".into()),
        );
        assert!(parse(&bad).is_err());
        assert!(specs_json().contains("segment_v1_unsafe"));
        assert!(specs_json().contains("legacy_epoch_import"));
    }
}
