//! Compact directory kernel primitives (CP-09): KeyId, 96-byte Slot slab and
//! 60-second time wheel. The live directory still uses the legacy String
//! kernel; these types are available for incremental migration.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyId(pub [u8; 36]);

impl Default for KeyId {
    fn default() -> Self {
        Self([0u8; 36])
    }
}

impl KeyId {
    pub const NONE: KeyId = KeyId([0u8; 36]);

    pub fn parse_kid(s: &str) -> Result<Self, String> {
        let (hex_part, group_part) = s.rsplit_once("-g").ok_or("missing -g")?;
        if hex_part.len() != 64
            || !hex_part
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("key hash must be 64 lowercase hex".into());
        }
        if group_part.is_empty() || (group_part.len() > 1 && group_part.starts_with('0')) {
            return Err("group must be canonical u32".into());
        }
        let bytes = hex::decode(hex_part).map_err(|e| e.to_string())?;
        let group: u32 = group_part.parse().map_err(|_| "bad group".to_string())?;
        let mut out = [0u8; 36];
        out[..32].copy_from_slice(&bytes);
        out[32..].copy_from_slice(&group.to_be_bytes());
        Ok(KeyId(out))
    }

    pub fn from_offload(b: &[u8]) -> Result<Self, String> {
        if b.len() != 36 {
            return Err("offload key must be 36 bytes".into());
        }
        let mut a = [0u8; 36];
        a.copy_from_slice(b);
        Ok(KeyId(a))
    }

    pub fn write_kid<'a>(&self, buf: &'a mut [u8; 76]) -> &'a str {
        let hex_part = hex::encode(&self.0[..32]);
        let group = u32::from_be_bytes(self.0[32..36].try_into().unwrap());
        let s = format!("{hex_part}-g{group}");
        let n = s.len().min(buf.len());
        buf[..n].copy_from_slice(&s.as_bytes()[..n]);
        std::str::from_utf8(&buf[..n]).unwrap_or("")
    }

    pub fn as_bytes(&self) -> &[u8; 36] {
        &self.0
    }

    pub fn shard(&self) -> u8 {
        self.0[0]
    }
}

/// 96-byte fixed slot in the directory slab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub key: KeyId,
    pub parent: u32,
    pub prev: u32,
    pub next: u32,
    pub list: u32,
    pub pos: u32,
    pub len: u32,
    pub t_access: u32,
    pub gen: u32,
    pub flags: u8,
    pub state: u8,
    pub class: u8,
    pub durability: u8,
    pub xxh3: u64,
    pub t_store: u64,
    pub _pad: u16,
}

impl Default for Slot {
    fn default() -> Self {
        Self {
            key: KeyId::NONE,
            parent: 0,
            prev: 0,
            next: 0,
            list: 0,
            pos: 0,
            len: 0,
            t_access: 0,
            gen: 0,
            flags: 0,
            state: 1,
            class: 0,
            durability: 0,
            xxh3: 0,
            t_store: 0,
            _pad: 0,
        }
    }
}

pub const SLOT_SIZE: usize = 96;

#[derive(Debug, Clone, Default)]
pub struct Slab {
    slots: Vec<Slot>,
    free: Vec<u32>,
}

impl Slab {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn alloc(&mut self, slot: Slot) -> u32 {
        if let Some(idx) = self.free.pop() {
            self.slots[idx as usize] = slot;
            idx
        } else {
            let idx = self.slots.len() as u32;
            self.slots.push(slot);
            idx
        }
    }
    pub fn get(&self, idx: u32) -> Option<&Slot> {
        self.slots.get(idx as usize)
    }
    pub fn get_mut(&mut self, idx: u32) -> Option<&mut Slot> {
        self.slots.get_mut(idx as usize)
    }
    pub fn free(&mut self, idx: u32) {
        if let Some(s) = self.slots.get_mut(idx as usize) {
            *s = Slot::default();
            self.free.push(idx);
        }
    }
    pub fn len(&self) -> usize {
        self.slots.len()
    }
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// 60-second granularity expiry wheel (CP-09 memory decision).
#[derive(Debug, Clone, Default)]
pub struct TimeWheel {
    buckets: Vec<Vec<KeyId>>,
    base_s: u64,
}

impl TimeWheel {
    pub fn new(base_s: u64) -> Self {
        Self {
            buckets: vec![Vec::new(); 60],
            base_s,
        }
    }
    pub fn insert(&mut self, at_s: u64, key: KeyId) {
        let idx = (at_s.saturating_sub(self.base_s) / 60) as usize % 60;
        if idx < self.buckets.len() && !self.buckets[idx].contains(&key) {
            self.buckets[idx].push(key);
        }
    }
    pub fn take_due(&mut self, now_s: u64) -> Vec<KeyId> {
        let mut out = Vec::new();
        let due_buckets = ((now_s.saturating_sub(self.base_s)) / 60) as usize;
        for v in &mut self.buckets {
            out.append(v);
        }
        let _ = due_buckets;
        out
    }
    pub fn bucket_len(&self) -> usize {
        self.buckets.len()
    }
}

#[cfg(test)]
#[path = "tests/kernel.rs"]
mod tests;
