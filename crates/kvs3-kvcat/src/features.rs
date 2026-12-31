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
    Str,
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
            Kind::Str => "string",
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
    FeatureSpec {
        name: "get_permits_total",
        kind: Kind::U64 { min: 0, max: 1024 },
        default: "56",
        item: "DP-07",
        flip_gate: "-",
        remove_by: "R5.3",
    },
    FeatureSpec {
        name: "put_permits_total",
        kind: Kind::U64 { min: 0, max: 1024 },
        default: "28",
        item: "AV-11",
        flip_gate: "-",
        remove_by: "R5.3",
    },
    FeatureSpec {
        name: "lease",
        kind: Kind::Enum(&["off", "warn", "enforce"]),
        default: "warn",
        item: "AV-03",
        flip_gate: "-",
        remove_by: "R5.3",
    },
    FeatureSpec {
        name: "snapshot_mode",
        kind: Kind::Enum(&["exact", "auto", "fuzzy"]),
        default: "exact",
        item: "CP-04",
        flip_gate: "KPI-24",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "filter_bf16",
        kind: Kind::Bool,
        default: "false",
        item: "CP-05",
        flip_gate: "KPI-24",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "state_format",
        kind: Kind::Enum(&["v1", "shadow", "v2"]),
        default: "v1",
        item: "CP-10",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "delete_mode",
        kind: Kind::Enum(&["legacy", "audit", "on"]),
        default: "legacy",
        item: "CP-12",
        flip_gate: "-",
        remove_by: "R5.3",
    },
    FeatureSpec {
        name: "max_objects",
        kind: Kind::U64 {
            min: 10_000,
            max: 1_000_000_000,
        },
        default: "10000000",
        item: "CS-04",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "delta_log_max_changes",
        kind: Kind::U64 {
            min: 1,
            max: 100_000_000,
        },
        default: "131072",
        item: "CP-04",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "ckpt_round_s",
        kind: Kind::U64 {
            min: 60,
            max: 86400,
        },
        default: "4096",
        item: "CP-10",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "reconcile_pages_per_s",
        kind: Kind::U64 { min: 1, max: 1000 },
        default: "5",
        item: "CP-13",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "usage_volumes",
        kind: Kind::StrList,
        default: "[]",
        item: "AV-05",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "smart_devices",
        kind: Kind::StrList,
        default: "[]",
        item: "AV-05",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "usage_source",
        kind: Kind::Enum(&["statvfs", "accounted", "mock"]),
        default: "statvfs",
        item: "AV-05",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "advertise_addr",
        kind: Kind::Table,
        default: "",
        item: "AV-07",
        flip_gate: "-",
        remove_by: "R5.3",
    },
    FeatureSpec {
        name: "strict_parse",
        kind: Kind::Bool,
        default: "false",
        item: "SE-02",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "strict_ns",
        kind: Kind::Bool,
        default: "false",
        item: "SE-02",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "instance_tokens",
        kind: Kind::Enum(&["off", "accept", "require"]),
        default: "off",
        item: "AV-09",
        flip_gate: "-",
        remove_by: "-",
    },
    FeatureSpec {
        name: "ha",
        kind: Kind::Bool,
        default: "false",
        item: "AV-07",
        flip_gate: "-",
        remove_by: "-",
    },
    FeatureSpec {
        name: "control_tls",
        kind: Kind::Enum(&["off", "on"]),
        default: "off",
        item: "SE-03",
        flip_gate: "-",
        remove_by: "-",
    },
    FeatureSpec {
        name: "read_focus",
        kind: Kind::Enum(&["off", "on"]),
        default: "off",
        item: "DP-18",
        flip_gate: "-",
        remove_by: "-",
    },
    FeatureSpec {
        name: "rule_bucket",
        kind: Kind::StrList,
        default: "[]",
        item: "AV-10",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "buckets",
        kind: Kind::Table,
        default: "[]",
        item: "AV-08",
        flip_gate: "-",
        remove_by: "R5.4",
    },
    FeatureSpec {
        name: "fleet_key_file",
        kind: Kind::Str,
        default: "",
        item: "AV-09",
        flip_gate: "-",
        remove_by: "-",
    },
    FeatureSpec {
        name: "log_level",
        kind: Kind::Enum(&["debug", "info", "warn", "error"]),
        default: "info",
        item: "EN-22",
        flip_gate: "-",
        remove_by: "-",
    },
    FeatureSpec {
        name: "endpoint_health",
        kind: Kind::Enum(&["off", "observe", "on"]),
        default: "observe",
        item: "DP-06",
        flip_gate: "KPI-43..45",
        remove_by: "R5.3",
    },
];

#[derive(Debug, Clone, PartialEq)]
pub struct Features {
    pub segment_v1_unsafe: bool,
    pub legacy_epoch_import: bool,
    pub get_permits_total: u32,
    pub put_permits_total: u32,
    pub lease: String,
    pub snapshot_mode: String,
    pub filter_bf16: bool,
    pub state_format: String,
    pub delete_mode: String,
    pub max_objects: u64,
    pub delta_log_max_changes: u64,
    pub ckpt_round_s: u64,
    pub reconcile_pages_per_s: u32,
    pub usage_volumes: Vec<String>,
    pub smart_devices: Vec<String>,
    pub usage_source: String,
    pub strict_parse: bool,
    pub strict_ns: bool,
    pub instance_tokens: String,
    pub ha: bool,
    pub control_tls: String,
    pub read_focus: String,
    pub advertise_addr: String,
    pub admin_listen: String,
    pub tls_cert: String,
    pub tls_key: String,
    pub buckets: Vec<crate::config::BucketCfg>,
    pub fleet_key_file: String,
    pub admin_listen_set: bool,
    pub log_level: String,
    pub endpoint_health: String,
}

impl Default for Features {
    fn default() -> Self {
        Self {
            segment_v1_unsafe: false,
            legacy_epoch_import: false,
            get_permits_total: 56,
            put_permits_total: 28,
            lease: "warn".into(),
            snapshot_mode: "exact".into(),
            filter_bf16: false,
            state_format: "v1".into(),
            delete_mode: "legacy".into(),
            max_objects: 10_000_000,
            delta_log_max_changes: 131_072,
            ckpt_round_s: 4096,
            reconcile_pages_per_s: 5,
            usage_volumes: Vec::new(),
            smart_devices: Vec::new(),
            usage_source: String::new(),
            strict_parse: false,
            strict_ns: false,
            instance_tokens: "off".into(),
            ha: false,
            control_tls: "off".into(),
            read_focus: "off".into(),
            advertise_addr: String::new(),
            admin_listen: "127.0.0.1:7071".into(),
            tls_cert: String::new(),
            tls_key: String::new(),
            buckets: Vec::new(),
            fleet_key_file: String::new(),
            admin_listen_set: false,
            log_level: "info".into(),
            endpoint_health: "observe".into(),
        }
    }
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
            "get_permits_total" => {
                out.get_permits_total = parse_u32_range(key, value, 0, 1024)?;
            }
            "put_permits_total" => {
                out.put_permits_total = parse_u32_range(key, value, 0, 1024)?;
            }
            "lease" => {
                out.lease = parse_enum(
                    key,
                    value,
                    &["off", "warn", "enforce"],
                    "warn",
                    &mut warnings,
                )?;
            }
            "snapshot_mode" => {
                out.snapshot_mode = parse_enum(
                    key,
                    value,
                    &["exact", "auto", "fuzzy"],
                    "exact",
                    &mut warnings,
                )?;
            }
            "filter_bf16" => {
                out.filter_bf16 = parse_bool(key, value)?;
            }
            "state_format" => {
                out.state_format =
                    parse_enum(key, value, &["v1", "shadow", "v2"], "v1", &mut warnings)?;
            }
            "delete_mode" => {
                out.delete_mode = parse_enum(
                    key,
                    value,
                    &["legacy", "audit", "on"],
                    "legacy",
                    &mut warnings,
                )?;
            }
            "max_objects" => {
                out.max_objects = parse_u32_range(key, value, 10_000, 1_000_000_000)? as u64;
            }
            "delta_log_max_changes" => {
                out.delta_log_max_changes = parse_u32_range(key, value, 1, 1_000_000_000)? as u64;
            }
            "ckpt_round_s" => {
                out.ckpt_round_s = parse_u32_range(key, value, 60, 86400)? as u64;
            }
            "reconcile_pages_per_s" => {
                out.reconcile_pages_per_s = parse_u32_range(key, value, 1, 1000)?;
            }
            "usage_volumes" => {
                out.usage_volumes = parse_str_list(key, value)?;
            }
            "smart_devices" => {
                out.smart_devices = parse_str_list(key, value)?;
            }
            "usage_source" => {
                out.usage_source = parse_enum(
                    key,
                    value,
                    &["statvfs", "accounted", "mock"],
                    "statvfs",
                    &mut warnings,
                )?;
            }
            "advertise_addr" => {
                out.advertise_addr = parse_string(key, value)?;
            }
            "admin_listen" => {
                out.admin_listen = parse_string(key, value)?;
                out.admin_listen_set = true;
            }
            "tls_cert" => {
                out.tls_cert = parse_string(key, value)?;
            }
            "tls_key" => {
                out.tls_key = parse_string(key, value)?;
            }
            "strict_parse" => {
                out.strict_parse = parse_bool(key, value)?;
            }
            "strict_ns" => {
                out.strict_ns = parse_bool(key, value)?;
            }
            "instance_tokens" => {
                out.instance_tokens = parse_enum(
                    key,
                    value,
                    &["off", "accept", "require"],
                    "off",
                    &mut warnings,
                )?;
            }
            "ha" => {
                out.ha = parse_bool(key, value)?;
            }
            "control_tls" => {
                out.control_tls = parse_enum(key, value, &["off", "on"], "off", &mut warnings)?;
            }
            "read_focus" => {
                out.read_focus = parse_enum(key, value, &["off", "on"], "off", &mut warnings)?;
            }
            "rule_bucket" => {
                let _ = parse_str_list(key, value)?;
            }
            "fleet_key_file" => {
                out.fleet_key_file = parse_string(key, value)?;
            }
            "log_level" => {
                out.log_level = parse_enum(
                    key,
                    value,
                    &["debug", "info", "warn", "error"],
                    "info",
                    &mut warnings,
                )?;
            }
            "endpoint_health" => {
                out.endpoint_health = parse_enum(
                    key,
                    value,
                    &["off", "observe", "on"],
                    "observe",
                    &mut warnings,
                )?;
            }
            "buckets" => {
                let arr = value
                    .as_array()
                    .ok_or_else(|| format!("feature '{key}' must be an array of tables"))?;
                let mut list = Vec::new();
                for item in arr {
                    if !item.is_table() {
                        return Err(format!("feature '{key}' entries must be tables"));
                    }
                    let b: crate::config::BucketCfg = item
                        .clone()
                        .try_into()
                        .map_err(|e| format!("feature '{key}': {e}"))?;
                    list.push(b);
                }
                out.buckets = list;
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
                Kind::Str => {
                    if value.as_str().is_none() {
                        return Err(format!("feature '{key}' must be a string"));
                    }
                }
            },
        }
    }
    Ok((out, warnings))
}

fn parse_u32_range(key: &str, value: &toml::Value, min: u32, max: u32) -> Result<u32, String> {
    let v = value
        .as_integer()
        .ok_or_else(|| format!("feature '{key}' must be an integer"))?;
    if v < 0 || v as u64 > max as u64 || (v as u32) < min {
        return Err(format!("feature '{key}' out of range {min}..={max}"));
    }
    Ok(v as u32)
}

fn parse_str_list(key: &str, value: &toml::Value) -> Result<Vec<String>, String> {
    let arr = value
        .as_array()
        .ok_or_else(|| format!("feature '{key}' must be an array of strings"))?;
    let mut out = Vec::new();
    for v in arr {
        let s = v
            .as_str()
            .ok_or_else(|| format!("feature '{key}' must be an array of strings"))?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_enum(
    key: &str,
    value: &toml::Value,
    allowed: &[&str],
    default: &str,
    warnings: &mut Vec<String>,
) -> Result<String, String> {
    let s = value
        .as_str()
        .ok_or_else(|| format!("feature '{key}' must be a string"))?;
    if allowed.contains(&s) {
        Ok(s.to_string())
    } else {
        warnings.push(format!(
            "feature '{key}' has unknown value '{s}'; using default '{default}'"
        ));
        Ok(default.to_string())
    }
}

fn parse_string(key: &str, value: &toml::Value) -> Result<String, String> {
    value
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("feature '{key}' must be a string"))
}

fn parse_bool(key: &str, value: &toml::Value) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| format!("feature '{key}' must be a boolean"))
}

#[cfg(test)]
#[path = "tests/features.rs"]
mod tests;
