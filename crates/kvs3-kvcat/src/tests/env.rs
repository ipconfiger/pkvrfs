use super::*;

#[tokio::test]
async fn deterministic_env_clock_rng_and_inline_tasks() {
    let a = Env::deterministic(42);
    let b = Env::deterministic(42);
    assert_eq!(a.now_ms(), b.now_ms());
    assert_eq!(a.random_u64(), b.random_u64());
    assert!(a.inline());
    let before = a.now_ms();
    a.advance_ms(250);
    assert_eq!(a.now_ms(), before + 250);
    assert_eq!(a.wall_ms(), 1_798_000_000_250u64);
    let r = a.spawn_blocking(|| 7u32).await.unwrap();
    assert_eq!(r, 7);
    let mut map: Map<&str, u32> = Map::new();
    map.insert("k", 1);
    let _set: Set<&str> = Set::new();
    assert_eq!(map["k"], 1);
}
