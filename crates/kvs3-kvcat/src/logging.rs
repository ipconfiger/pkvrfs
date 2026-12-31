//! Structured JSON logging with rate limiting (EN-22).

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct LogRecord {
    pub ts: u64,
    pub level: String,
    pub event: String,
    pub build_id: String,
    pub instance_id: String,
    pub boot_id: String,
    pub ns: String,
    pub job_id: String,
    pub req16: String,
    pub key16: String,
    pub ep: String,
    pub status: String,
    pub s3_request_id: String,
    pub timeline: u64,
    pub seq: u64,
    pub latency_ms: f64,
    pub suppressed: u32,
    pub summary: bool,
    pub msg: String,
    pub kv: BTreeMap<String, String>,
}

fn truncate_str(s: &mut String, max_bytes: usize) {
    if s.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
}

impl LogRecord {
    pub fn normalize(&mut self) {
        truncate_str(&mut self.msg, 256);
        let mut kv: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in self.kv.iter().take(12) {
            let mut vv = v.clone();
            truncate_str(&mut vv, 64);
            kv.insert(k.clone(), vv);
        }
        self.kv = kv;
    }

    pub fn to_json_line(&mut self) -> String {
        self.normalize();
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Structured logging helper for converted production sites. Derives a stable
/// event key from the first token of the message and promotes key=value tokens
/// into structured kv fields, while keeping the full message in `msg`.
pub fn emit_auto(level: &str, msg: String) {
    let mut toks = msg.split_whitespace();
    let mut first = toks
        .next()
        .unwrap_or("kvcat")
        .trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    if first == "kvs3-kvcat" {
        if let Some(next) = toks.next() {
            let n =
                next.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
            if n == "warning" || n == "warn" {
                first = "kvcat_warning";
            } else if n.is_empty() {
                first = "kvcat";
            } else {
                first = n;
            }
        } else {
            first = "kvcat";
        }
    } else if first.is_empty() || first == "warning" || first == "error" {
        first = "kvcat";
    }
    let event: String = first
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    let event = if event.is_empty() {
        "kvcat".to_string()
    } else {
        event
    };
    let mut kv_pairs: Vec<(String, String)> = Vec::new();
    for tok in msg.split_whitespace() {
        if let Some((k, v)) = tok.split_once('=') {
            let kk: String = k
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !kk.is_empty() && kv_pairs.len() < 12 {
                let vv = v.trim_matches(|c: char| c == '{' || c == '}' || c == ',' || c == '"');
                if !vv.is_empty() {
                    kv_pairs.push((kk, vv.to_string()));
                }
            }
        }
    }
    let kv_refs: Vec<(&str, &str)> = kv_pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    kvs3_common::obs::log_event(
        &event,
        level,
        &kvs3_common::obs::LogCtx::default(),
        &msg,
        &kv_refs,
    );
}

#[derive(Debug, Default)]
pub struct Logger {
    rate: Mutex<std::collections::HashMap<(String, String), (u64, u32)>>,
    pub build_id: String,
}

impl Logger {
    pub fn new(build_id: &str) -> Self {
        Self {
            rate: Mutex::new(std::collections::HashMap::new()),
            build_id: build_id.to_string(),
        }
    }

    /// Returns a formatted JSON line if the (event, ep) rate limit allows it,
    /// else increments the suppressed counter for the next emitted record.
    pub fn log(&self, mut rec: LogRecord, now_ms: u64) -> Option<String> {
        if rec.build_id.is_empty() {
            rec.build_id = self.build_id.clone();
        }
        let key = (rec.event.clone(), rec.ep.clone());
        let mut map = self.rate.lock().unwrap();
        let ent = map.entry(key).or_insert((0, 0));
        if ent.0 != 0 && now_ms.saturating_sub(ent.0) < 1000 {
            ent.1 = ent.1.saturating_add(1);
            return None;
        }
        rec.suppressed = ent.1;
        ent.0 = now_ms;
        ent.1 = 0;
        drop(map);
        Some(rec.to_json_line())
    }
}

#[cfg(test)]
#[path = "tests/logging.rs"]
mod tests;
