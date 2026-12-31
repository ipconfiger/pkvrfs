use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct FaultRule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub key_prefix: Option<String>,
    #[serde(default)]
    pub probability: Option<f64>,
    #[serde(default)]
    pub times: Option<u32>,
    #[serde(default)]
    pub window_ms: Option<u64>,
    #[serde(default)]
    pub delay_ms: Option<u64>,
    #[serde(default)]
    pub jitter_ms: Option<u64>,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub truncate_bytes: Option<usize>,
    #[serde(default)]
    pub zero_body: Option<bool>,
    #[serde(default)]
    pub meta_override: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub corrupt_at: Option<usize>,
    #[serde(default)]
    pub chunked: Option<bool>,
    #[serde(default)]
    pub hang_ms: Option<u64>,
    #[serde(default)]
    pub drop_after_bytes: Option<usize>,
    #[serde(default)]
    pub unreadable_after_put_ms: Option<u64>,
    #[serde(default)]
    pub ignore_conditions: Option<bool>,
    #[serde(default)]
    pub apply_then_error: Option<bool>,
    /// EN-21 RDMA delivery behavior override for requests with NIXL headers
    /// (`deliver`, `ignore`, `refuse`, `late_write`, `partial_500`, `short`).
    #[serde(default)]
    pub rdma: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FaultsDoc {
    #[serde(default)]
    pub rules: Vec<FaultRule>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FaultAction {
    pub id: String,
    pub delay_ms: u64,
    pub jitter_ms: u64,
    pub status: Option<u16>,
    pub code: Option<String>,
    pub truncate_bytes: Option<usize>,
    pub zero_body: bool,
    pub meta_override: Option<BTreeMap<String, String>>,
    pub corrupt_at: Option<usize>,
    pub chunked: bool,
    pub hang_ms: u64,
    pub drop_after_bytes: Option<usize>,
    pub unreadable_after_put_ms: Option<u64>,
    pub ignore_conditions: bool,
    pub apply_then_error: bool,
    pub rdma: Option<String>,
}

#[derive(Debug, Clone)]
struct RuleState {
    rule: FaultRule,
    fired: u32,
    created_ms: u64,
}

#[derive(Default)]
struct Inner {
    rules: Vec<RuleState>,
    rng: u64,
    unreadable: HashMap<String, u64>,
}

/// Rule engine for /_mock/faults. All state is behind a Mutex; matching is cheap.
pub struct FaultEngine {
    inner: Mutex<Inner>,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
}

impl Default for FaultEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FaultEngine {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                rules: vec![],
                rng: 0x9E3779B97F4A7C15,
                unreadable: HashMap::new(),
            }),
            clock: Box::new(real_now_ms),
        }
    }

    /// Test constructor with a fixed clock function.
    pub fn with_clock(clock: Box<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                rules: vec![],
                rng: 0x9E3779B97F4A7C15,
                unreadable: HashMap::new(),
            }),
            clock,
        }
    }

    pub fn now_ms(&self) -> u64 {
        (self.clock)()
    }

    pub fn set_rules(&self, rules: Vec<FaultRule>) {
        let now = self.now_ms();
        let mut inner = self.inner.lock().unwrap();
        inner.rules = rules
            .into_iter()
            .map(|rule| RuleState {
                rule,
                fired: 0,
                created_ms: now,
            })
            .collect();
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.rules.clear();
        inner.unreadable.clear();
    }

    pub fn rules_json(&self) -> Vec<FaultRule> {
        self.inner
            .lock()
            .unwrap()
            .rules
            .iter()
            .map(|r| r.rule.clone())
            .collect()
    }

    pub fn note_put(&self, key: &str, unreadable_ms: Option<u64>) {
        if let Some(ms) = unreadable_ms {
            if ms > 0 {
                let until = self.now_ms() + ms;
                self.inner
                    .lock()
                    .unwrap()
                    .unreadable
                    .insert(key.to_string(), until);
            }
        }
    }

    pub fn is_unreadable(&self, key: &str) -> bool {
        let now = self.now_ms();
        let mut inner = self.inner.lock().unwrap();
        match inner.unreadable.get(key).copied() {
            Some(until) if now < until => true,
            Some(_) => {
                inner.unreadable.remove(key);
                false
            }
            None => false,
        }
    }

    fn next_random(inner: &mut Inner) -> f64 {
        inner.rng = inner
            .rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (inner.rng >> 11) as f64 / ((1u64 << 53) as f64)
    }

    /// Match the first active rule for op and key. Increments the fired counter.
    pub fn match_rule(&self, op: &str, key: &str) -> Option<FaultAction> {
        let now = self.now_ms();
        let mut inner = self.inner.lock().unwrap();
        let len = inner.rules.len();
        let mut merged: Option<FaultAction> = None;
        for i in 0..len {
            let rs = &inner.rules[i];
            let rule = rs.rule.clone();
            let op_ok = rule.op.is_empty() || rule.op == "*" || rule.op.eq_ignore_ascii_case(op);
            if !op_ok {
                continue;
            }
            if let Some(k) = &rule.key {
                if k != key {
                    continue;
                }
            }
            if let Some(p) = &rule.key_prefix {
                if !key.starts_with(p) {
                    continue;
                }
            }
            if let Some(t) = rule.times {
                if rs.fired >= t {
                    continue;
                }
            }
            if let Some(w) = rule.window_ms {
                if now.saturating_sub(rs.created_ms) >= w {
                    continue;
                }
            }
            if let Some(p) = rule.probability {
                if p <= 0.0 {
                    continue;
                }
                if p < 1.0 {
                    let r = Self::next_random(&mut inner);
                    if r >= p {
                        continue;
                    }
                }
            }
            inner.rules[i].fired += 1;
            let action = FaultAction {
                id: rule.id.clone(),
                delay_ms: rule.delay_ms.unwrap_or(0),
                jitter_ms: rule.jitter_ms.unwrap_or(0),
                status: rule.status,
                code: rule.code.clone(),
                truncate_bytes: rule.truncate_bytes,
                zero_body: rule.zero_body.unwrap_or(false),
                meta_override: rule.meta_override.clone(),
                corrupt_at: rule.corrupt_at,
                chunked: rule.chunked.unwrap_or(false),
                hang_ms: rule.hang_ms.unwrap_or(0),
                drop_after_bytes: rule.drop_after_bytes,
                unreadable_after_put_ms: rule.unreadable_after_put_ms,
                ignore_conditions: rule.ignore_conditions.unwrap_or(false),
                apply_then_error: rule.apply_then_error.unwrap_or(false),
                rdma: rule.rdma.clone(),
            };
            match &mut merged {
                None => merged = Some(action),
                Some(m) => {
                    m.delay_ms += action.delay_ms;
                    m.jitter_ms = m.jitter_ms.max(action.jitter_ms);
                    if m.status.is_none() {
                        m.status = action.status;
                        m.code = action.code;
                    }
                    if let Some(t) = action.truncate_bytes {
                        m.truncate_bytes = Some(m.truncate_bytes.map(|x| x.min(t)).unwrap_or(t));
                    }
                    m.zero_body |= action.zero_body;
                    if let Some(over) = action.meta_override {
                        let map = m.meta_override.get_or_insert_with(BTreeMap::new);
                        for (k, v) in over {
                            map.insert(k, v);
                        }
                    }
                    if m.corrupt_at.is_none() {
                        m.corrupt_at = action.corrupt_at;
                    }
                    m.chunked |= action.chunked;
                    m.hang_ms += action.hang_ms;
                    if let Some(d) = action.drop_after_bytes {
                        m.drop_after_bytes =
                            Some(m.drop_after_bytes.map(|x| x.min(d)).unwrap_or(d));
                    }
                    if m.unreadable_after_put_ms.is_none() {
                        m.unreadable_after_put_ms = action.unreadable_after_put_ms;
                    }
                    m.ignore_conditions |= action.ignore_conditions;
                    m.apply_then_error |= action.apply_then_error;
                    if m.rdma.is_none() {
                        m.rdma = action.rdma;
                    }
                }
            }
        }
        merged
    }

    pub fn jitter(&self, max_ms: u64) -> u64 {
        if max_ms == 0 {
            return 0;
        }
        let mut inner = self.inner.lock().unwrap();
        let r = Self::next_random(&mut inner);
        (r * (max_ms as f64 + 1.0)) as u64 % (max_ms + 1)
    }
}

pub fn real_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    fn engine_with_clock(now: Arc<AtomicU64>) -> FaultEngine {
        let c = now.clone();
        FaultEngine::with_clock(Box::new(move || c.load(Ordering::SeqCst)))
    }

    fn rule(id: &str) -> FaultRule {
        FaultRule {
            id: id.into(),
            op: "*".into(),
            ..Default::default()
        }
    }

    #[test]
    fn matching_by_op_key_prefix_and_wildcard() {
        let now = Arc::new(AtomicU64::new(1000));
        let e = engine_with_clock(now);
        let mut r1 = rule("r1");
        r1.op = "GET".into();
        r1.key = Some("kv/a".into());
        r1.status = Some(404);
        let mut r2 = rule("r2");
        r2.op = "PUT".into();
        r2.key_prefix = Some("kv/".into());
        r2.delay_ms = Some(50);
        e.set_rules(vec![r1, r2]);
        assert_eq!(e.rules_json().len(), 2);
        let a = e.match_rule("GET", "kv/a").unwrap();
        assert_eq!(a.status, Some(404));
        assert_eq!(a.id, "r1");
        assert!(e.match_rule("GET", "kv/b").is_none());
        let a = e.match_rule("PUT", "kv/b").unwrap();
        assert_eq!(a.delay_ms, 50);
        assert!(e.match_rule("HEAD", "kv/b").is_none());
        let mut r3 = rule("r3");
        r3.op = "".into();
        e.set_rules(vec![r3]);
        assert!(e.match_rule("DELETE", "anything").is_some());
        e.clear();
        assert!(e.match_rule("GET", "kv/a").is_none());
        assert!(e.rules_json().is_empty());
    }

    #[test]
    fn times_and_window_expire() {
        let now = Arc::new(AtomicU64::new(1000));
        let e = engine_with_clock(now.clone());
        let mut r1 = rule("t");
        r1.times = Some(2);
        r1.op = "GET".into();
        let mut r2 = rule("w");
        r2.window_ms = Some(100);
        r2.op = "PUT".into();
        e.set_rules(vec![r1, r2]);
        assert!(e.match_rule("GET", "k").is_some());
        assert!(e.match_rule("GET", "k").is_some());
        assert!(e.match_rule("GET", "k").is_none());
        assert!(e.match_rule("PUT", "k").is_some());
        now.store(1050, Ordering::SeqCst);
        assert!(e.match_rule("PUT", "k").is_some());
        now.store(1100, Ordering::SeqCst);
        assert!(e.match_rule("PUT", "k").is_none());
    }

    #[test]
    fn probability_and_jitter() {
        let now = Arc::new(AtomicU64::new(0));
        let e = engine_with_clock(now);
        let mut never = rule("n");
        never.probability = Some(0.0);
        e.set_rules(vec![never]);
        for _ in 0..10 {
            assert!(e.match_rule("GET", "k").is_none());
        }
        let mut half = rule("h");
        half.probability = Some(0.5);
        e.set_rules(vec![half]);
        let mut hits = 0;
        for _ in 0..200 {
            if e.match_rule("GET", "k").is_some() {
                hits += 1;
            }
        }
        assert!(hits > 50 && hits < 150, "hits={hits}");
        assert_eq!(e.jitter(0), 0);
        let j = e.jitter(10);
        assert!(j <= 10);
    }

    #[test]
    fn full_action_fields_and_unreadable() {
        let now = Arc::new(AtomicU64::new(100));
        let e = engine_with_clock(now.clone());
        let mut r = rule("all");
        r.op = "GET".into();
        r.delay_ms = Some(5);
        r.jitter_ms = Some(2);
        r.status = Some(503);
        r.code = Some("SlowDown".into());
        r.truncate_bytes = Some(10);
        r.zero_body = Some(true);
        let mut m = BTreeMap::new();
        m.insert("kv-xxh3".into(), "00".into());
        r.meta_override = Some(m.clone());
        r.corrupt_at = Some(1);
        r.chunked = Some(true);
        r.hang_ms = Some(30);
        r.drop_after_bytes = Some(7);
        r.unreadable_after_put_ms = Some(50);
        r.ignore_conditions = Some(true);
        r.apply_then_error = Some(true);
        e.set_rules(vec![r]);
        let a = e.match_rule("GET", "k").unwrap();
        assert_eq!(a.delay_ms, 5);
        assert_eq!(a.jitter_ms, 2);
        assert_eq!(a.status, Some(503));
        assert_eq!(a.code.as_deref(), Some("SlowDown"));
        assert_eq!(a.truncate_bytes, Some(10));
        assert!(a.zero_body);
        assert_eq!(a.meta_override, Some(m));
        assert_eq!(a.corrupt_at, Some(1));
        assert!(a.chunked);
        assert_eq!(a.hang_ms, 30);
        assert_eq!(a.drop_after_bytes, Some(7));
        assert_eq!(a.unreadable_after_put_ms, Some(50));
        assert!(a.ignore_conditions);
        assert!(a.apply_then_error);

        e.note_put("kv/a", Some(50));
        assert!(e.is_unreadable("kv/a"));
        assert!(!e.is_unreadable("kv/b"));
        now.store(160, Ordering::SeqCst);
        assert!(!e.is_unreadable("kv/a"));
        assert!(!e.is_unreadable("kv/a"));
        e.note_put("kv/c", Some(0));
        assert!(!e.is_unreadable("kv/c"));
    }

    #[test]
    fn real_now_is_large() {
        assert!(real_now_ms() > 1_600_000_000_000);
        let d = FaultsDoc::default();
        assert!(d.rules.is_empty());
    }
}
