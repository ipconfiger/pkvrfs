//! CS-05 fenced weights state machine: pure decision function, version-file
//! parsing (JSON + legacy raw text) and acknowledgement helpers.
use serde_json::Value;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WeightsId {
    pub epoch: u64,
    pub gen: String,
    pub version: String,
    pub fp: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FileState {
    Missing,
    Loading,
    Ready {
        version: String,
        fp: Option<String>,
        in_memory: bool,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Verified {
    pub drain_no: u64,
    pub file_no: u64,
    pub fp: String,
}

pub struct Obs<'a> {
    pub epoch: Option<(u64, &'a str)>,
    pub file: &'a FileState,
    pub file_no: u64,
    pub drain_no: u64,
    pub armed: Option<u64>,
    pub disk_dirty: bool,
    pub verified: Option<&'a Verified>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Open {
    pub id: WeightsId,
    pub drain_no: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Why {
    VersionMissing,
    Loading,
    Unconfirmed,
    DrainMissing,
    NoEpoch,
    StaleEpoch,
    Verifying,
    VersionNotUpdated,
    FpMismatch,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Decision {
    Keep,
    Reopen,
    Switch(WeightsId),
    Block(Why),
}

/// Pure decision function (CS-05 §3).
pub fn decide(open: Option<&Open>, o: &Obs<'_>, cfg_fp: &str) -> Decision {
    use Decision::*;
    let (version, declared, in_memory) = match o.file {
        FileState::Missing => return Block(Why::VersionMissing),
        FileState::Loading => return Block(Why::Loading),
        FileState::Ready {
            version,
            fp,
            in_memory,
        } => (version, fp.as_deref(), *in_memory),
    };
    let same = open.is_some_and(|op| op.id.version == *version);
    let confirmed = o.armed.is_some_and(|n| o.file_no > n);
    if open.is_none() && in_memory && !confirmed {
        return Block(Why::Unconfirmed);
    }
    if let Some(op) = open {
        if same && o.disk_dirty {
            return Block(Why::VersionNotUpdated);
        }
        if !same && !confirmed {
            return Block(Why::Unconfirmed);
        }
        if op.drain_no == o.drain_no {
            if !same {
                return Block(Why::DrainMissing);
            }
            return match o.epoch {
                None => Keep,
                Some((e, g)) if (e, g) == (op.id.epoch, op.id.gen.as_str()) => Keep,
                Some((e, g)) if g == op.id.gen && e < op.id.epoch => Block(Why::StaleEpoch),
                Some((e, g)) => Switch(WeightsId {
                    epoch: e,
                    gen: g.into(),
                    ..op.id.clone()
                }),
            };
        }
    }
    let Some((e, g)) = o.epoch else {
        return Block(Why::NoEpoch);
    };
    let Some(v) = o
        .verified
        .filter(|v| v.drain_no == o.drain_no && v.file_no == o.file_no)
    else {
        return Block(Why::Verifying);
    };
    let expect = match (declared, open) {
        (Some(d), _) => Some(d),
        (None, Some(op)) if same => Some(op.id.fp.as_str()),
        (None, None) => Some(cfg_fp),
        (None, Some(_)) => None,
    };
    if expect.is_some_and(|x| x != v.fp) {
        return Block(if same {
            Why::VersionNotUpdated
        } else {
            Why::FpMismatch
        });
    }
    let id = WeightsId {
        epoch: e,
        gen: g.into(),
        version: version.clone(),
        fp: v.fp.clone(),
    };
    match open {
        Some(op) if op.id == id => Reopen,
        _ => Switch(id),
    }
}

/// Metric/ack state code mapping.
pub fn state_code(d: &Decision) -> u32 {
    match d {
        Decision::Keep | Decision::Reopen => 0,
        Decision::Block(Why::Verifying) => 1,
        Decision::Block(Why::FpMismatch) | Decision::Block(Why::VersionNotUpdated) => 2,
        Decision::Switch(_) => 6,
        Decision::Block(_) => 5,
    }
}

pub struct ParsedVersionFile {
    pub state: FileState,
    pub nonce: String,
    pub raw: String,
}

/// Parse the version file content: JSON object with state loading/ready,
/// or legacy raw text (whole content = version, state ready).
pub fn parse_version_text(text: &str) -> ParsedVersionFile {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return ParsedVersionFile {
            state: FileState::Missing,
            nonce: String::new(),
            raw: String::new(),
        };
    }
    if trimmed.starts_with('{') {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
            let nonce = map
                .get("nonce")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            match map.get("state").and_then(|v| v.as_str()) {
                Some("loading") => {
                    return ParsedVersionFile {
                        state: FileState::Loading,
                        nonce,
                        raw: trimmed.to_string(),
                    };
                }
                Some("ready") => {
                    let Some(version) = map.get("version").and_then(|v| v.as_str()) else {
                        return ParsedVersionFile {
                            state: FileState::Missing,
                            nonce: String::new(),
                            raw: trimmed.to_string(),
                        };
                    };
                    let fp = map
                        .get("model_fp")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    let in_memory = map
                        .get("in_memory")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    return ParsedVersionFile {
                        state: FileState::Ready {
                            version: version.to_string(),
                            fp,
                            in_memory,
                        },
                        nonce: String::new(),
                        raw: trimmed.to_string(),
                    };
                }
                _ => {
                    return ParsedVersionFile {
                        state: FileState::Missing,
                        nonce: String::new(),
                        raw: trimmed.to_string(),
                    };
                }
            }
        }
    }
    // Legacy raw text (also fallback for malformed JSON, matching the tool).
    ParsedVersionFile {
        state: FileState::Ready {
            version: trimmed.to_string(),
            fp: None,
            in_memory: false,
        },
        nonce: String::new(),
        raw: trimmed.to_string(),
    }
}

pub fn read_version_file(path: &str) -> ParsedVersionFile {
    match std::fs::read_to_string(path) {
        Ok(s) => parse_version_text(&s),
        Err(_) => ParsedVersionFile {
            state: FileState::Missing,
            nonce: String::new(),
            raw: String::new(),
        },
    }
}
