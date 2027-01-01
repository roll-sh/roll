//! The node's pages in memory: the newest image of each, for all open databases together, evicted
//! by use (a clock). An entry says from which version on the page has this image; whoever puts one
//! makes sure it's the newest there is (`Core::keep`, the commit). A closed database keeps nothing here.

use crate::{PAGE, Version};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::HashMap;

const SHARDS: usize = 64;
/// What a page takes with its places in the maps.
const COST: usize = PAGE + 128;

struct Slot {
    owner: u64,
    page: u32,
    used: bool,
    from: Version,
    image: Bytes,
}

#[derive(Default)]
struct Shard {
    owners: HashMap<u64, HashMap<u32, u32>>,
    slots: Vec<Option<Slot>>,
    free: Vec<u32>,
    hand: usize,
}

pub(crate) struct Pages {
    shards: Vec<Mutex<Shard>>,
    /// Slots a shard may have.
    room: usize,
}

impl Pages {
    pub fn new(bytes: usize) -> Self {
        Self { shards: (0..SHARDS).map(|_| Mutex::default()).collect(), room: (bytes / COST / SHARDS).max(1) }
    }

    fn shard(&self, owner: u64, page: u32) -> &Mutex<Shard> {
        // Neighbours go to different shards.
        &self.shards[(owner.wrapping_mul(0x9e37_79b9) as usize).wrapping_add(page as usize) % SHARDS]
    }

    pub fn get(&self, owner: u64, page: u32) -> Option<(Version, Bytes)> {
        let mut s = self.shard(owner, page).lock();
        let at = *s.owners.get(&owner)?.get(&page)?;
        let slot = s.slots[at as usize].as_mut()?;
        slot.used = true;
        Some((slot.from, slot.image.clone()))
    }

    /// The page's newest image, unchanged since `from` at least. `asked`: somebody reads it now;
    /// the pages that came along with one go first when room is needed.
    pub fn put(&self, owner: u64, page: u32, from: Version, image: Bytes, asked: bool) {
        let mut s = self.shard(owner, page).lock();
        if let Some(&at) = s.owners.get(&owner).and_then(|o| o.get(&page)) {
            let slot = s.slots[at as usize].as_mut().expect("the map names slots in use");
            slot.used |= asked;
            if slot.image == image {
                slot.from = slot.from.min(from);
            } else {
                (slot.from, slot.image) = (from, image);
            }
            return;
        }
        let at = s.place(self.room);
        s.slots[at as usize] = Some(Slot { owner, page, used: asked, from, image });
        s.owners.entry(owner).or_default().insert(page, at);
    }

    /// Forget the owner's pages after `last`.
    pub fn truncate(&self, owner: u64, last: u32) {
        for shard in &self.shards {
            let s = &mut *shard.lock();
            let Some(pages) = s.owners.get_mut(&owner) else { continue };
            pages.retain(|page, at| {
                let stay = *page <= last;
                if !stay {
                    s.slots[*at as usize] = None;
                    s.free.push(*at);
                }
                stay
            });
            if pages.is_empty() {
                s.owners.remove(&owner);
            }
            if s.owners.is_empty() {
                *s = Shard::default();
            }
        }
    }

    /// What all of them take.
    pub fn bytes(&self) -> usize {
        self.shards.iter().map(|s| { let s = s.lock(); s.slots.len() - s.free.len() }).sum::<usize>() * COST
    }
}

impl Shard {
    /// A slot nobody uses: a free one, a new one, or the next the clock finds unused.
    fn place(&mut self, room: usize) -> u32 {
        if let Some(at) = self.free.pop() {
            return at;
        }
        if self.slots.len() < room {
            self.slots.push(None);
            return self.slots.len() as u32 - 1;
        }
        loop {
            self.hand = (self.hand + 1) % self.slots.len();
            let slot = self.slots[self.hand].as_mut().expect("free slots are taken first");
            if std::mem::take(&mut slot.used) {
                continue;
            }
            let (owner, page) = (slot.owner, slot.page);
            self.slots[self.hand] = None;
            let pages = self.owners.get_mut(&owner).expect("a slot's owner has a map");
            pages.remove(&page);
            if pages.is_empty() {
                self.owners.remove(&owner);
            }
            return self.hand as u32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_is_used_within_its_room_and_nothing_of_the_closed() {
        let image = |v: u8| Bytes::from(vec![v; PAGE]);
        let c = Pages::new(COST * SHARDS * 10);
        for p in 1..=10 * SHARDS as u32 {
            c.put(1, p, 0, image(p as u8), false);
        }
        // Read again while others come: the read ones stay.
        for p in 1000..1000 + 20 * SHARDS as u32 {
            for hot in 1..=SHARDS as u32 {
                c.get(1, hot).unwrap();
            }
            c.put(2, p, 0, image(1), false);
        }
        assert_eq!(c.bytes(), COST * SHARDS * 10);
        assert_eq!(c.get(1, 5), Some((0, image(5))));
        c.put(1, 5, 9, image(50), true);
        assert_eq!(c.get(1, 5), Some((9, image(50))), "a newer image");
        c.truncate(2, 0);
        c.truncate(1, 5);
        assert_eq!(c.bytes(), COST * 5);
        c.truncate(1, 0);
        assert!(c.shards.iter().all(|s| s.lock().slots.capacity() == 0), "nothing kept for nobody");
    }
}
