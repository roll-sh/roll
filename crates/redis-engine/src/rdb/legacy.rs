//! What roll's own snapshots held before they were written as RDB 81: hashes with field TTLs and
//! streams in layouts of their own. Only [`super::load_snapshot`] reads these.

use super::decode::{Dec, R, Src, bad};
use super::listpack::{Item, Listpack};
use super::ty;
use crate::types::stream::Group;
use crate::value::Value;

/// Fields with a TTL relative to the earliest one, which comes first.
const HASH_TTL: u8 = 24;
/// A listpack of (field, value, expiry).
const HASH_LISTPACK_TTL: u8 = 25;
const STREAM_4: u8 = 26;
pub(super) const STREAM_5: u8 = 27;

impl<S: Src> Dec<'_, S> {
    /// [`Dec::object`], for a snapshot of the old version.
    pub(super) fn old_object(&mut self, t: u8) -> R<Value> {
        match t {
            HASH_TTL => {
                let min = self.ms()?;
                let n = self.len()?;
                let h = self.hash_fields(n, |d, a, b| {
                    let at = match d.len()? {
                        0 => 0,
                        rel => i64::try_from(rel).ok().and_then(|r| min.checked_add(r - 1)).ok_or(bad("invalid hash field expiry"))?,
                    };
                    d.string(a)?;
                    d.string(b)?;
                    Ok(at)
                })?;
                Ok(Value::Hash(Box::new(h)))
            }
            HASH_LISTPACK_TTL => {
                self.ms()?;
                let mut lp = Vec::new();
                self.string(&mut lp)?;
                let items: Vec<Item> = Listpack::parse(&lp).ok_or(bad("hash listpack integrity check failed"))?.iter().collect();
                if !items.len().is_multiple_of(3) {
                    return Err(bad("hash listpack with a partial entry"));
                }
                let mut entries = items.as_chunks::<3>().0.iter();
                let mut ib = itoa::Buffer::new();
                let h = self.hash_fields((items.len() / 3) as u64, |_, a, b| {
                    let e = entries.next().ok_or(bad("hash listpack with a partial entry"))?;
                    for (out, it) in [(a, &e[0]), (b, &e[1])] {
                        out.clear();
                        out.extend_from_slice(it.bytes(&mut ib));
                    }
                    e[2].norm().int().ok_or(bad("invalid hash field expiry"))
                })?;
                Ok(Value::Hash(Box::new(h)))
            }
            STREAM_4 | STREAM_5 => {
                let s = self.stream(t)?;
                self.skip_idempotent_producers()?;
                Ok(Value::Stream(Box::new(s)))
            }
            // Never written, and Valkey's now.
            ty::HASH_2 | ty::PATH_HASH => Err(bad("unknown object type")),
            t => self.object(t),
        }
    }

    /// Entries that were pending without a consumer: given back to the group, so they aren't
    /// pending any more. Returns how many there were.
    pub(super) fn old_unowned(&mut self, g: &mut Group) -> R<usize> {
        let n = self.len()?;
        for _ in 0..n {
            let id = self.id()?;
            match g.nack(id) {
                Some(n) if n.consumer.is_none() => g.remove_nack(id),
                _ => return Err(bad("stream PEL entry without a consumer")),
            };
        }
        Ok(n as usize)
    }

    /// Idempotent producers' state: how long and how many ids were remembered, each producer's
    /// ids, and two counters.
    fn skip_idempotent_producers(&mut self) -> R<()> {
        let mut skip = Vec::new();
        self.len()?;
        self.len()?;
        for _ in 0..self.len()? {
            self.string(&mut skip)?;
            for _ in 0..self.len()? {
                self.string(&mut skip)?;
                self.id_pair()?;
            }
        }
        self.len()?;
        self.len()?;
        Ok(())
    }
}
