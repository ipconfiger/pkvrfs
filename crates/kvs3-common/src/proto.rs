use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fuse16::FilterSnapshot;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct ErrorBody {
    pub error: String,
    pub message: String,
}

impl ErrorBody {
    pub fn new(error: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Snapshot {
    pub ns: String,
    pub seq: u64,
    pub keys: u64,
    pub filter: Option<FilterSnapshot>,
    #[serde(default)]
    pub built_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ObjMeta {
    pub key: String,
    pub len: u32,
    pub pos: u32,
    pub parent: String,
    pub class: String,
    #[serde(default)]
    pub xxh3: String,
    /// Durability class: empty/"durable" is the default durable tier,
    /// "temp" marks disposable temporary objects. Empty is omitted from JSON
    /// so legacy peers/WAL stay wire-compatible.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub durability: String,
    /// Segment object key for multi-chunk packing. Empty means the legacy
    /// one-row-per-object layout. Omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub seg: String,
    /// Byte offset of this chunk's row inside the segment object.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub seg_off: u32,
    /// Per-chunk MAC computed by the engine for segment chunks; empty for
    /// legacy chunks. Omitted from JSON when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mac: String,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// Range-style lookup of segment placement for chunk keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct SegMapRequest {
    pub keys: Vec<String>,
}

/// Placement of one Present segment chunk. `durability` is empty for the
/// default durable tier and "temp" for temporary objects (engine uses it to
/// pick main vs temp bucket); empty is treated as durable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SegMapEntry {
    pub key: String,
    pub seg: String,
    pub seg_off: u32,
    #[serde(default)]
    pub xxh3: String,
    #[serde(default)]
    pub mac: String,
    #[serde(default)]
    pub durability: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SegMapResponse {
    #[serde(default)]
    pub entries: Vec<SegMapEntry>,
}

/// Active claim hint propagated in a delta so peer instances can return
/// RETRY instead of MISS while an upload is in progress (W11).
///
/// DP-11 §3.4: a segmented entry starts at `key` and covers `rows` consecutive
/// in-flight rows in the same batch/group; `last16` is the first 16 hex chars
/// of the last row's key id and `last_eta_ms` its remaining ETA. Old kvcat
/// replies omit these fields (defaults: rows=1, empty last16, eta unknown).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TentativeKey {
    /// Claim key id string `{64hex}-g{group}`, same as the claim key.
    pub key: String,
    /// Remaining claim TTL in milliseconds (server clock).
    pub ttl_ms: u64,
    /// First 16 hex chars of the claiming instance id (owner16).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub owner16: String,
    /// Remaining ETA for the first row in milliseconds (0 = unknown).
    pub eta_ms: u64,
    /// Number of consecutive in-flight rows covered by this segment (>=1).
    pub rows: u32,
    /// First 16 hex chars of the last covered row's key id.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last16: String,
    /// Remaining ETA for the last covered row (0 = unknown for rows > 1).
    pub last_eta_ms: u64,
}

impl Default for TentativeKey {
    fn default() -> Self {
        Self {
            key: String::new(),
            ttl_ms: 0,
            owner16: String::new(),
            eta_ms: 0,
            rows: 1,
            last16: String::new(),
            last_eta_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Delta {
    pub seq: u64,
    #[serde(default)]
    pub adds: Vec<ObjMeta>,
    #[serde(default)]
    pub removes: Vec<String>,
    /// Active tentative (claimed, not yet published) keys/segments. Omitted
    /// when empty so old peers/WAL JSON stay unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tentative: Vec<TentativeKey>,
    /// Issuing timeline (CP-06 §3.4); 0 for legacy replies.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub timeline: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TooFarBehind {
    pub error: String,
    pub oldest_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClaimRequest {
    pub owner: String,
    #[serde(default = "default_ttl")]
    pub ttl_s: u64,
    pub keys: Vec<String>,
    /// Writer instance boot id (DP-11 §3.4).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub boot_id: String,
    /// Estimated remaining transfer time for tentative waiters, ms.
    #[serde(default)]
    pub est_ms: u64,
}
fn default_ttl() -> u64 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClaimResponse {
    pub results: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReleaseRequest {
    pub owner: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ReleaseResponse {
    pub released: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublishRequest {
    pub owner: String,
    pub objs: Vec<ObjMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PublishResponse {
    pub published: u64,
    pub skipped: u64,
    /// Applied catalog sequence (CP-06 §3.4).
    #[serde(default)]
    pub seq: u64,
    /// Issuing timeline (CP-06 §3.4).
    #[serde(default)]
    pub timeline: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AbsentReport {
    pub key: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FrontierReport {
    pub key: String,
    pub req: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ReportRequest {
    #[serde(default)]
    pub instance: String,
    #[serde(default)]
    pub applied_seq: u64,
    #[serde(default)]
    pub access: Vec<String>,
    #[serde(default)]
    pub absent: Vec<AbsentReport>,
    #[serde(default)]
    pub corrupt: Vec<AbsentReport>,
    #[serde(default)]
    pub frontier: Vec<FrontierReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FrontierCount {
    pub key: String,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ReportResponse {
    #[serde(default)]
    pub frontier_counts: Vec<FrontierCount>,
}

/// Authoritative configuration sent back by kvcat on register (§3.4, AV-01).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Authority {
    pub bucket: String,
    pub temp_bucket: String,
    pub meta_bucket: String,
    pub temp_ttl_s: u64,
    pub grace_s: u64,
    pub temp_grace_s: u64,
    pub row_bytes: u64,
    pub state_format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct RegisterRequest {
    pub instance: String,
    pub descriptor: Value,
    pub caps: Vec<String>,
    pub build_id: String,
    pub boot_id: String,
    pub row_bytes: u64,
    pub deadline_cap_ms: u64,
    pub timeline: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct RegisterResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub caps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority: Option<Authority>,
    pub timeline: u64,
    pub fork_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub none_hash_fp: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct HeartbeatRequest {
    #[serde(default)]
    pub ns: String,
    #[serde(default)]
    pub epoch: Option<u64>,
    #[serde(default)]
    pub read_demand_bytes_per_s: f64,
    #[serde(default)]
    pub write_demand_bytes_per_s: f64,
    #[serde(default = "default_weight")]
    pub read_weight: f64,
    #[serde(default = "default_weight")]
    pub write_weight: f64,
    #[serde(default)]
    pub applied_seq: u64,
    /// §3.4 heartbeat extension fields; all optional for HEAD compatibility.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub boot_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caps: Vec<String>,
    #[serde(default)]
    pub hb_seq: u64,
    #[serde(default)]
    pub timeline: u64,
    #[serde(default)]
    pub read_used_bytes_per_s: f64,
    #[serde(default)]
    pub read_backlog_bytes: u64,
    #[serde(default)]
    pub put_backlog_bytes: u64,
    #[serde(default)]
    pub tentative_waiters: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub get_permits_held: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub get_permits_cap: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub put_permits_held: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub put_permits_cap: Option<u32>,
}
fn default_weight() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HeartbeatResponse {
    pub read_grant_bytes_per_s: f64,
    pub write_grant_bytes_per_s: f64,
    pub read_enabled: bool,
    pub write_enabled: bool,
    pub epoch: u64,
    pub epoch_ok: bool,
    pub share_ttl_s: u64,
    #[serde(default)]
    pub generation: String,
    #[serde(default)]
    pub read_link_bytes_per_s: f64,
    #[serde(default)]
    pub read_active_instances: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weights_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_offer_bytes_per_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_readers: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub get_permits: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub put_permits: Option<u32>,
    #[serde(default)]
    pub timeline: u64,
    #[serde(default)]
    pub durable_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct FlagsRequest {
    pub read_enabled: Option<bool>,
    pub write_enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EpochResponse {
    pub epoch: u64,
    #[serde(default)]
    pub generation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct RetireResponse {
    pub tombstoned: u64,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub durable: u64,
}

#[cfg(test)]
#[path = "tests/proto.rs"]
mod tests;
