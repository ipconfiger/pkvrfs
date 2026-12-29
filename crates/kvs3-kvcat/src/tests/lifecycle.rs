use super::*;

#[test]
fn lifecycle_freeze_and_expiry_rules() {
    assert_eq!(Life::parse("frozen"), Life::Frozen);
    assert!(!Life::Frozen.data_routes_registered());
    assert!(Life::Active.data_routes_registered());
    assert!(can_freeze(
        0,
        false,
        1000,
        1000 + FREEZE_IDLE_MS,
        FREEZE_IDLE_MS
    ));
    assert!(!can_freeze(
        1,
        false,
        1000,
        1000 + FREEZE_IDLE_MS,
        FREEZE_IDLE_MS
    ));
    assert!(!can_freeze(
        0,
        true,
        1000,
        1000 + FREEZE_IDLE_MS,
        FREEZE_IDLE_MS
    ));
    assert!(!can_freeze(
        0,
        false,
        0,
        1000 + FREEZE_IDLE_MS,
        FREEZE_IDLE_MS
    ));
    assert!(!frozen_expired(1000, 1000 + FROZEN_RESTORE_MS - 1));
    assert!(frozen_expired(1000, 1000 + FROZEN_RESTORE_MS));
    assert_eq!(shard_prefix("kv/ns1/", 0x0a), "kv/ns1/0a/");
}
