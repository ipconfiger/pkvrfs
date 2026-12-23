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
}

/// Active claim hint propagated in a delta so peer instances can return
/// RETRY instead of MISS while an upload is in progress (W11).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TentativeKey {
    /// Claim key id string `{64hex}-g{group}`, same as the claim key.
    pub key: String,
    /// Remaining claim TTL in milliseconds (server clock).
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Delta {
    pub seq: u64,
    #[serde(default)]
    pub adds: Vec<ObjMeta>,
    #[serde(default)]
    pub removes: Vec<String>,
    /// Active tentative (claimed, not yet published) keys. Omitted when empty
    /// so old peers/WAL JSON stay unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tentative: Vec<TentativeKey>,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RegisterRequest {
    pub instance: String,
    pub descriptor: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RegisterResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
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
pub struct RetireResponse {
    pub tombstoned: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_fields_ignored_and_missing_fails() {
        let snap: Snapshot =
            serde_json::from_str(r#"{"ns":"n","seq":1,"keys":2,"filter":null,"extra":true}"#)
                .unwrap();
        assert_eq!(snap.ns, "n");
        assert_eq!(snap.seq, 1);
        assert!(serde_json::from_str::<ObjMeta>(r#"{"key":"k"}"#).is_err());
    }

    #[test]
    fn request_defaults_and_roundtrip() {
        let claim: ClaimRequest = serde_json::from_str(r#"{"owner":"i","keys":["k"]}"#).unwrap();
        assert_eq!(claim.ttl_s, 60);
        let hb: HeartbeatRequest = serde_json::from_str(r#"{"ns":"n"}"#).unwrap();
        assert_eq!(hb.read_weight, 1.0);
        assert_eq!(hb.epoch, None);
        let flags: FlagsRequest = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(flags.read_enabled, None);
        let req = ReportRequest::default();
        assert!(req.frontier.is_empty());
        let resp = RegisterResponse {
            status: "ok".into(),
            fields: vec![],
        };
        assert!(!serde_json::to_string(&resp).unwrap().contains("fields"));
        let err = ErrorBody::new("bad", "x");
        assert_eq!(err.error, "bad");
        assert_eq!(ErrorBody::default().message, "");
    }

    #[test]
    fn object_meta_serialization_shape() {
        let o = ObjMeta {
            key: "k".into(),
            len: 10,
            pos: 128,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "00".into(),
            durability: String::new(),
        };
        let v = serde_json::to_value(&o).unwrap();
        assert_eq!(v["key"], json!("k"));
        // Empty durability is omitted so old JSON shape is unchanged.
        assert!(v.get("durability").is_none());
        assert_eq!(o.clone(), serde_json::from_value(v).unwrap());
        // Legacy JSON without durability deserializes to empty/durable.
        let legacy: ObjMeta = serde_json::from_str(
            r#"{"key":"k","len":10,"pos":128,"parent":"-","class":"auto","xxh3":"00"}"#,
        )
        .unwrap();
        assert_eq!(legacy.durability, "");
        // Temp durability round-trips and serializes explicitly.
        let temp = ObjMeta {
            durability: "temp".into(),
            ..legacy.clone()
        };
        let tv = serde_json::to_value(&temp).unwrap();
        assert_eq!(tv["durability"], json!("temp"));
        assert_eq!(temp, serde_json::from_value(tv).unwrap());
        let d = Delta::default();
        assert_eq!(d.seq, 0);
        let s = Snapshot::default();
        assert!(s.filter.is_none());
        let t = TooFarBehind {
            error: "too_far_behind".into(),
            oldest_seq: 1,
        };
        assert_eq!(t.oldest_seq, 1);
        let pr = PublishResponse {
            published: 1,
            skipped: 0,
        };
        assert_eq!(pr.published, 1);
        let fr = FrontierCount {
            key: "k".into(),
            count: 2,
        };
        assert_eq!(fr.count, 2);
        let rr = RetireResponse::default();
        assert_eq!(rr.tombstoned, 0);
        let er = EpochResponse {
            epoch: 3,
            generation: "g".into(),
        };
        assert_eq!(er.epoch, 3);
        let hr = HeartbeatResponse {
            read_grant_bytes_per_s: 1.0,
            write_grant_bytes_per_s: 2.0,
            read_enabled: true,
            write_enabled: false,
            epoch: 3,
            epoch_ok: true,
            share_ttl_s: 5,
            generation: "g".into(),
            read_link_bytes_per_s: 10.0,
            read_active_instances: 1,
        };
        assert!(hr.epoch_ok);
        let _ = AbsentReport {
            key: "k".into(),
            reason: "404".into(),
        };
        let _ = FrontierReport {
            key: "k".into(),
            req: "r".into(),
        };
        let _ = RegisterRequest {
            instance: "i".into(),
            descriptor: json!({}),
        };
        let _ = ClaimResponse { results: vec![] };
        let _ = ReportResponse::default();
    }

    #[test]
    fn delta_tentative_defaults_and_roundtrip() {
        // Old JSON without the tentative field still deserializes.
        let old: Delta = serde_json::from_str(r#"{"seq":4,"adds":[],"removes":["k"]}"#).unwrap();
        assert_eq!(old.seq, 4);
        assert!(old.tentative.is_empty());
        // Empty tentative is omitted from serialized JSON.
        let empty = serde_json::to_string(&old).unwrap();
        assert!(!empty.contains("tentative"));
        // Non-empty tentative round-trips.
        let d = Delta {
            seq: 5,
            adds: vec![],
            removes: vec![],
            tentative: vec![TentativeKey {
                key: "k".into(),
                ttl_ms: 1500,
            }],
        };
        let v = serde_json::to_value(&d).unwrap();
        assert_eq!(v["tentative"][0]["key"], json!("k"));
        assert_eq!(v["tentative"][0]["ttl_ms"], json!(1500));
        assert_eq!(d.clone(), serde_json::from_value(v).unwrap());
    }
}
