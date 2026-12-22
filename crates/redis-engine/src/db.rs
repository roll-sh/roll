//! One logical database (`SELECT n`): the keyspace plus the index of keys with a TTL.

use crate::dict::Dict;
use crate::keyspace::{KeySpace, KvMut};
use crate::object::ObjectMut;
use crate::value::{Entry, KEY_OVERHEAD, Str, Value, ValueRef, key_mem};

#[derive(Default)]
pub struct Db {
    /// The keys, and the index of those with a TTL (for active expiry and `volatile-*`
    /// eviction).
    pub keys: KeySpace,
    /// Approximate bytes used by this database (keys, values and overheads).
    pub mem: usize,
    /// Cursor of the active-expiry scan over the TTL index.
    pub expire_cursor: u64,
    /// Running average TTL of sampled keys (INFO keyspace `avg_ttl`).
    pub avg_ttl: i64,
    /// Hashes with field TTLs (`keys_with_volatile_items`): key → its next field expiry, for active
    /// field expiry. Kept in sync on insert/remove and by [`Db::sync_field_expiry`].
    pub field_expires: Dict<Str, i64>,
    /// Cursor of the active field-expiry scan over `field_expires`.
    pub field_expire_cursor: u64,
}

/// When a value's first field expires (0 = none does).
#[inline]
fn field_expiry_of(v: ValueRef<'_>) -> i64 {
    match v {
        ValueRef::Hash(h) => h.min_expire(),
        _ => 0,
    }
}

impl Db {
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn expires(&self) -> usize {
        self.keys.expires_len()
    }

    /// Bytes a key costs on top of its value.
    #[inline]
    pub fn key_cost(key: &Str) -> usize {
        KEY_OVERHEAD + key_mem(key)
    }

    /// Insert a brand-new key (caller checked it is absent).
    pub fn insert_new(&mut self, key: &[u8], mut entry: Entry) -> KvMut<'_> {
        let k = Str::from_slice(key);
        entry.settle(key.len());
        self.mem += Self::key_cost(&k) + entry.value.mem();
        if entry.expire != 0 {
            self.mem += Self::key_cost(&k);
        }
        let sub = field_expiry_of(entry.value.view());
        if sub != 0 {
            self.field_expires.insert(k.clone(), sub);
            self.mem += Self::key_cost(&k);
        }
        self.keys.insert_new(key, entry)
    }

    /// Remove a key, returning its entry.
    pub fn remove(&mut self, key: &[u8]) -> Option<Entry> {
        let (k, e) = self.keys.remove_entry(key)?;
        self.mem = self.mem.saturating_sub(Self::key_cost(&k) + e.value.mem());
        if e.expire != 0 {
            self.mem = self.mem.saturating_sub(Self::key_cost(&k));
        }
        if matches!(e.value, Value::Hash(_)) && !self.field_expires.is_empty() && self.field_expires.remove(key).is_some() {
            self.mem = self.mem.saturating_sub(Self::key_cost(&k));
        }
        Some(e)
    }

    /// Set or clear (0) a key's expiry (the keyspace keeps its TTL index). Returns false when the
    /// key doesn't exist.
    pub fn set_expire(&mut self, key: &[u8], at: i64) -> bool {
        let Some(mut e) = self.keys.get_mut(key) else { return false };
        let had = e.expire() != 0;
        e.set_expire_raw(at);
        e.settle(key.len());
        match (had, at != 0) {
            (false, true) => {
                self.mem += Self::key_cost(&Str::from_slice(key));
            }
            (true, false) => {
                self.mem = self.mem.saturating_sub(KEY_OVERHEAD + key.len().saturating_sub(22));
            }
            _ => {}
        }
        true
    }

    /// Bring the `field_expires` index in line with the value at `key` (after a hash's field TTLs
    /// changed, or the key's value was replaced).
    pub fn sync_field_expiry(&mut self, key: &[u8]) {
        let sub = self.keys.get(key).map_or(0, |e| field_expiry_of(e.value()));
        if sub == 0 {
            if !self.field_expires.is_empty() && let Some((k, _)) = self.field_expires.remove_entry(key) {
                self.mem = self.mem.saturating_sub(Self::key_cost(&k));
            }
        } else if let Some(at) = self.field_expires.get_mut(key) {
            *at = sub;
        } else {
            let k = Str::from_slice(key);
            self.mem += Self::key_cost(&k);
            self.field_expires.insert_new(k, sub);
        }
    }

    pub fn clear(&mut self) {
        self.keys.clear();
        self.field_expires.clear();
        self.field_expire_cursor = 0;
        self.mem = 0;
        self.expire_cursor = 0;
        self.avg_ttl = 0;
    }

    /// Total bytes including the hash tables themselves.
    pub fn used_bytes(&self) -> usize {
        self.mem + self.keys.table_bytes() + self.keys.expires_table_bytes() + self.field_expires.table_bytes()
    }
}
