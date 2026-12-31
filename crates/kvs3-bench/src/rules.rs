use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

/// JSON document accepted by `POST /_peer/rules`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct RulesDoc {
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Rule {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "match", default)]
    pub matcher: MatchSpec,
    /// Maximum number of times this rule may trigger for the same object.
    /// `None` means unlimited.
    #[serde(default)]
    pub times_per_key: Option<u32>,
    /// When true, a PUT still commits the object before returning the fault
    /// (matches mocks3/RustFS `apply_then_error` semantics).
    #[serde(default)]
    pub apply_then_error: bool,
    pub action: Action,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct MatchSpec {
    #[serde(default)]
    pub key_prefix: Option<String>,
    #[serde(default)]
    pub every: Option<u64>,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub method: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Stall {
        #[serde(default)]
        after_bytes: u64,
        #[serde(default)]
        ms: u64,
    },
    Truncate {
        #[serde(default)]
        after_bytes: u64,
    },
    Error {
        #[serde(default = "default_error_status")]
        status: u16,
        #[serde(default = "default_error_code")]
        code: String,
        #[serde(default)]
        retry_after_s: Option<u64>,
    },
    Reset {
        #[serde(default)]
        after_bytes: u64,
    },
    Blackhole,
    Delay {
        #[serde(default)]
        ms: u64,
        #[serde(default)]
        delay_ms: Option<u64>,
    },
    Rate {
        #[serde(default)]
        bytes_per_s: u64,
        #[serde(default)]
        rate_bps: Option<u64>,
    },
    Corrupt {
        #[serde(default)]
        offset: Option<u64>,
        #[serde(default)]
        at: Option<u64>,
    },
}

fn default_error_status() -> u16 {
    500
}

fn default_error_code() -> String {
    "InternalError".to_string()
}

impl Action {
    pub fn stall_ms(&self) -> Option<u64> {
        match self {
            Action::Stall { ms, .. } => Some(*ms),
            _ => None,
        }
    }

    pub fn stall_after(&self) -> u64 {
        match self {
            Action::Stall { after_bytes, .. } => *after_bytes,
            _ => 0,
        }
    }

    pub fn truncate_after(&self) -> u64 {
        match self {
            Action::Truncate { after_bytes } => *after_bytes,
            _ => 0,
        }
    }

    pub fn reset_after(&self) -> u64 {
        match self {
            Action::Reset { after_bytes } => *after_bytes,
            _ => 0,
        }
    }

    pub fn delay_ms(&self) -> u64 {
        match self {
            Action::Delay { ms, delay_ms } => {
                if *ms > 0 {
                    *ms
                } else {
                    delay_ms.unwrap_or(0)
                }
            }
            _ => 0,
        }
    }

    pub fn rate_bytes_per_s(&self) -> u64 {
        match self {
            Action::Rate {
                bytes_per_s,
                rate_bps,
            } => {
                if *bytes_per_s > 0 {
                    *bytes_per_s
                } else {
                    rate_bps.unwrap_or(0)
                }
            }
            _ => 0,
        }
    }

    pub fn corrupt_offset(&self) -> Option<u64> {
        match self {
            Action::Corrupt { offset, at } => offset.or(*at),
            _ => None,
        }
    }
}

/// Never inject into the engine health probe keys. A failing probe would make
/// the peer look dead and prevents recovery testing.
pub fn is_probe_key(key: &str) -> bool {
    key.starts_with("kv/_kvs3_probe/")
}

/// Hash bytes used for deterministic `every/offset` selection.
/// For `kv/{ns}/{h0h1}/{h2h3}/{hash}-gN.kv` this is the block hash decoded from
/// the object key id; otherwise blake3(key). The first 8 bytes are interpreted
/// as a big-endian u64 (independent of request ordering).
pub fn hash_key_for(key: &str) -> Vec<u8> {
    if key.starts_with("kv/") {
        if let Some(kid) = key.rsplit('/').next().and_then(|f| f.strip_suffix(".kv")) {
            if let Some((hash_hex, _group)) = kid.rsplit_once("-g") {
                if let Ok(bytes) = hex::decode(hash_hex) {
                    if bytes.len() >= 8 {
                        return bytes;
                    }
                }
            }
        }
    }
    blake3::hash(key.as_bytes()).as_bytes().to_vec()
}

fn hash_u64(hash: &[u8]) -> u64 {
    if hash.len() >= 8 {
        u64::from_be_bytes([
            hash[0], hash[1], hash[2], hash[3], hash[4], hash[5], hash[6], hash[7],
        ])
    } else {
        let mut buf = [0u8; 8];
        let n = hash.len().min(8);
        buf[..n].copy_from_slice(&hash[..n]);
        u64::from_be_bytes(buf)
    }
}

impl Rule {
    pub fn matches(&self, method: &str, key: &str, hash: &[u8]) -> bool {
        if is_probe_key(key) {
            return false;
        }
        if let Some(m) = &self.matcher.method {
            if !m.eq_ignore_ascii_case(method) {
                return false;
            }
        }
        if let Some(prefix) = &self.matcher.key_prefix {
            if !key.starts_with(prefix.as_str()) {
                return false;
            }
        }
        if let Some(every) = self.matcher.every {
            if every > 0 && hash_u64(hash) % every != self.matcher.offset.unwrap_or(0) {
                return false;
            }
        }
        true
    }
}

#[derive(Default)]
pub struct RulesState {
    inner: Mutex<RulesInner>,
}

#[derive(Default)]
struct RulesInner {
    rules: Vec<Rule>,
    hits: HashMap<(usize, String), u32>,
}

impl RulesState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the complete rule set and reset per-key trigger counters.
    pub fn replace(&self, rules: Vec<Rule>) {
        let mut g = self.inner.lock().unwrap();
        g.rules = rules;
        g.hits.clear();
    }

    pub fn clear(&self) {
        self.replace(Vec::new());
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.inner.lock().unwrap().rules.clone()
    }

    /// Select the first matching rule for an object and whether its effect is
    /// applied after the operation. `times_per_key` is consumed only when a
    /// rule actually triggers.
    pub fn select_detailed(&self, method: &str, key: &str, hash: &[u8]) -> Option<(Action, bool)> {
        let mut g = self.inner.lock().unwrap();
        for idx in 0..g.rules.len() {
            if !g.rules[idx].matches(method, key, hash) {
                continue;
            }
            if let Some(limit) = g.rules[idx].times_per_key {
                let count = g.hits.get(&(idx, key.to_string())).copied().unwrap_or(0);
                if count >= limit {
                    continue;
                }
                g.hits.insert((idx, key.to_string()), count + 1);
            }
            return Some((g.rules[idx].action.clone(), g.rules[idx].apply_then_error));
        }
        None
    }

    /// Select the first matching rule for an object.
    pub fn select(&self, method: &str, key: &str, hash: &[u8]) -> Option<Action> {
        self.select_detailed(method, key, hash).map(|(a, _)| a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action_kind(a: &Action) -> &'static str {
        match a {
            Action::Stall { .. } => "stall",
            Action::Truncate { .. } => "truncate",
            Action::Error { .. } => "error",
            Action::Reset { .. } => "reset",
            Action::Blackhole => "blackhole",
            Action::Delay { .. } => "delay",
            Action::Rate { .. } => "rate",
            Action::Corrupt { .. } => "corrupt",
        }
    }

    #[test]
    fn parses_design_example_and_matches_by_prefix() {
        let doc: RulesDoc = serde_json::from_str(
            r#"{"rules":[{"id":"s1","match":{"key_prefix":"kv/","every":512,"offset":3,"method":"GET"},"times_per_key":1,"action":{"type":"stall","after_bytes":1048576,"ms":60000}}]}"#,
        )
        .unwrap();
        assert_eq!(doc.rules.len(), 1);
        assert_eq!(doc.rules[0].id, "s1");
        assert_eq!(doc.rules[0].times_per_key, Some(1));
        let st = RulesState::new();
        st.replace(doc.rules);
        // Find a key hash whose first 8 bytes mod 512 == 3.
        let mut found = None;
        for i in 0u64..10000 {
            let mut key_bytes = vec![0u8; 32];
            key_bytes[..8].copy_from_slice(&i.to_be_bytes());
            let key = format!("kv/ns/00/00/{}-g0.kv", hex::encode(&key_bytes));
            let hash = hash_key_for(&key);
            if hash_u64(&hash) % 512 == 3 {
                found = Some(key);
                break;
            }
        }
        let key = found.unwrap();
        let hash = hash_key_for(&key);
        let a = st.select("GET", &key, &hash).unwrap();
        assert_eq!(action_kind(&a), "stall");
        // times_per_key=1: second request on the same object does not trigger.
        assert!(st.select("GET", &key, &hash).is_none());
        // Wrong method never matches.
        let other = format!("kv/ns/00/00/{}-g0.kv", "00".repeat(32));
        let h2 = hash_key_for(&other);
        assert!(st.select("PUT", &other, &h2).is_none());
    }

    #[test]
    fn selection_is_deterministic_and_order_independent() {
        let doc: RulesDoc = serde_json::from_str(
            r#"{"rules":[{"id":"e","match":{"key_prefix":"kv/","every":4,"offset":1,"method":"GET"},"action":{"type":"error","status":503,"code":"SlowDown"}}]}"#,
        )
        .unwrap();
        let keys: Vec<String> = (0u64..100)
            .map(|i| {
                let mut b = vec![0u8; 32];
                b[..8].copy_from_slice(&i.to_be_bytes());
                format!("kv/ns/00/00/{}-g0.kv", hex::encode(&b))
            })
            .collect();
        let mut selected_fwd = Vec::new();
        let st1 = RulesState::new();
        st1.replace(doc.rules.clone());
        for k in &keys {
            if st1.select("GET", k, &hash_key_for(k)).is_some() {
                selected_fwd.push(k.clone());
            }
        }
        let mut selected_rev = Vec::new();
        let st2 = RulesState::new();
        st2.replace(doc.rules.clone());
        for k in keys.iter().rev() {
            if st2.select("GET", k, &hash_key_for(k)).is_some() {
                selected_rev.push(k.clone());
            }
        }
        selected_rev.reverse();
        assert_eq!(selected_fwd, selected_rev);
        assert_eq!(selected_fwd.len(), 25);
    }

    #[test]
    fn probe_keys_are_never_selected() {
        let doc: RulesDoc = serde_json::from_str(
            r#"{"rules":[{"id":"all","match":{"key_prefix":"kv/","method":"GET"},"action":{"type":"blackhole"}}]}"#,
        )
        .unwrap();
        let st = RulesState::new();
        st.replace(doc.rules);
        let probe = "kv/_kvs3_probe/0123456789abcdef";
        assert!(st.select("GET", probe, &hash_key_for(probe)).is_none());
        assert!(st.select("HEAD", probe, &hash_key_for(probe)).is_none());
        assert!(st
            .select("GET", "kv/ns/00/00/abc-g0.kv", b"12345678")
            .is_some());
    }

    #[test]
    fn delay_rate_corrupt_aliases() {
        let d: Action = serde_json::from_str(r#"{"type":"delay","ms":7}"#).unwrap();
        assert_eq!(d.delay_ms(), 7);
        let d2: Action = serde_json::from_str(r#"{"type":"delay","delay_ms":9}"#).unwrap();
        assert_eq!(d2.delay_ms(), 9);
        let r: Action = serde_json::from_str(r#"{"type":"rate","rate_bps":100}"#).unwrap();
        assert_eq!(r.rate_bytes_per_s(), 100);
        let c: Action = serde_json::from_str(r#"{"type":"corrupt","at":12}"#).unwrap();
        assert_eq!(c.corrupt_offset(), Some(12));
    }
}
