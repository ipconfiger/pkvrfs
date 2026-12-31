use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use kvs3_common::proto::{FlagsRequest, RetireResponse};
use serde_json::{json, Value};

use crate::state::KvcatState;

/// CS-05 NONE_HASH self-heal admin endpoint.
pub async fn none_hash_reset(
    state: &Arc<KvcatState>,
    body: &Value,
    now_ms: u64,
) -> Result<Value, (u16, Value)> {
    let ns = body
        .get("ns")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (400, json!({"error": "invalid_ns"})))?;
    let given_fp = match body.get("none_hash_fp").and_then(|v| v.as_str()) {
        Some(fp) => {
            if fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err((400, json!({"error": "invalid_fingerprint"})));
            }
            Some(fp.to_string())
        }
        None => None,
    };
    if !state.knows_ns(&ns) {
        return Err((404, json!({"error": "unknown_ns"})));
    }
    let new_fp = match given_fp {
        Some(fp) => fp,
        None => {
            let mut counts: BTreeMap<String, u64> = BTreeMap::new();
            let mut live = 0u64;
            {
                let map = state.instances.read().unwrap();
                for inst in map.values() {
                    if now_ms.saturating_sub(inst.last_heartbeat_ms) > 300_000 {
                        continue;
                    }
                    live += 1;
                    if !inst.none_hash_fp.is_empty() {
                        *counts.entry(inst.none_hash_fp.clone()).or_insert(0) += 1;
                    }
                }
            }
            let reported: u64 = counts.values().sum();
            let best = counts
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)))
                .map(|(fp, n)| ((*fp).clone(), *n));
            match best {
                Some((fp, n)) if reported > 0 && n * 2 > reported && n * 2 > live / 2 => fp,
                _ => {
                    let mut cands: Vec<Value> = counts
                        .iter()
                        .map(|(fp, n)| json!({"none_hash_fp": fp, "instances": n}))
                        .collect();
                    cands.sort_by_key(|v| {
                        std::cmp::Reverse(v.get("instances").and_then(|x| x.as_u64()).unwrap_or(0))
                    });
                    return Err((409, json!({"error": "ambiguous", "candidates": cands})));
                }
            }
        }
    };
    let old = {
        let mut map = state.namespaces.write().unwrap();
        let Some(st) = map.get_mut(&ns) else {
            return Err((404, json!({"error": "unknown_ns"})));
        };
        let old = st
            .descriptor
            .as_ref()
            .and_then(|d| d.fields.get("none_hash_fp"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if let Some(desc) = st.descriptor.as_mut() {
            if !desc.fields.is_object() {
                desc.fields = json!({});
            }
            if let Some(obj) = desc.fields.as_object_mut() {
                obj.insert("none_hash_fp".into(), Value::String(new_fp.clone()));
            }
        }
        st.meta_dirty_gen = st.meta_dirty_gen.saturating_add(1);
        old
    };
    let (mut agree, mut disagree) = (0u64, 0u64);
    {
        let mut map = state.instances.write().unwrap();
        for inst in map.values_mut() {
            inst.nh_mismatch = !inst.none_hash_fp.is_empty() && inst.none_hash_fp != new_fp;
            if inst.none_hash_fp == new_fp {
                agree += 1;
            } else {
                disagree += 1;
            }
        }
    }
    state.mark_dirty(&ns, now_ms);
    if state.store.is_some() {
        if let Err(e) = crate::snapshot::persist_ns_full(state, &ns, now_ms).await {
            crate::logging::emit_auto(
                "error",
                format!("none_hash_reset persist failed ns={ns}: {e}"),
            );
            return Err((503, json!({"error": "persist_failed"})));
        }
    }
    let _ = Ordering::Relaxed;
    Ok(json!({
        "ns": ns,
        "old": old,
        "new": new_fp,
        "agree": agree,
        "disagree": disagree,
    }))
}

pub fn set_instance_flags(
    state: &KvcatState,
    id: &str,
    flags: &FlagsRequest,
) -> Result<(bool, bool), String> {
    state
        .set_flags(id, flags)
        .ok_or_else(|| format!("unknown instance {id}"))
}

pub async fn bump_epoch(state: &KvcatState) -> Result<u64, String> {
    state.bump_epoch_persisted().await
}

pub fn retire_ns(state: &KvcatState, ns: &str, now_ms: u64) -> RetireResponse {
    RetireResponse {
        tombstoned: state.retire(ns, now_ms),
        seq: 0,
        durable: 0,
    }
}

#[cfg(test)]
#[path = "tests/admin.rs"]
mod tests;
