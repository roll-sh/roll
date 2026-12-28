//! What is kept in memory of a database's definitions because it may be wanted again: routines, and what bodies were
//! compiled to.
//!
//! It is counted in the database's part of the node's memory, and it goes when anybody finds no room there
//! ([`budget::Spares`]): what wasn't used for longest first, and never what somebody is using. Then it's read, or compiled,
//! again.

use super::Routine;
use crate::kept::Room;
use crate::names::Name;
use crate::programs::Program;
use budget::Hold;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

pub struct Shelf {
    /// Without one nothing is counted, and nothing goes.
    room: Option<Arc<dyn Room>>,
    began: Instant,
    /// Where the compiled bodies are, routines' and triggers'. (One that is gone is taken out now and then.)
    bodies: Mutex<Vec<Weak<Slot>>>,
    routines: Mutex<HashMap<Name, Shelved<Routine>>>,
}

/// A definition, and what it takes.
struct Shelved<T> {
    it: Arc<T>,
    bytes: usize,
    used: AtomicU64,
    _hold: Option<Hold>,
}

/// What a text was compiled to, once it ran: every copy of its definition shares it.
#[derive(Clone, Default)]
pub struct Compiled(Arc<Slot>);

#[derive(Default)]
struct Slot {
    program: Mutex<Option<Arc<Program>>>,
    /// When it was used last ([`Shelf::now`]).
    used: AtomicU64,
    /// It is among [`Shelf::bodies`].
    listed: AtomicBool,
}

impl Compiled {
    /// They are of one definition.
    pub fn is(&self, o: &Compiled) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

/// Something that can go.
enum One {
    Body(Arc<Slot>),
    Routine(Name),
}

impl<T> Shelved<T> {
    fn is_idle(&self) -> bool {
        Arc::strong_count(&self.it) == 1
    }
}

impl Shelf {
    pub fn new(room: Option<Arc<dyn Room>>) -> Arc<Shelf> {
        let shelf = Arc::new(Shelf { room, began: Instant::now(), bodies: Mutex::default(), routines: Mutex::default() });
        if let Some(room) = &shelf.room {
            let spares: Weak<dyn budget::Spares> = Arc::<Shelf>::downgrade(&shelf);
            room.hold().keeps_spares(spares);
        }
        shelf
    }

    /// Milliseconds since the database was loaded.
    fn now(&self) -> u64 {
        self.began.elapsed().as_millis() as u64
    }

    /// Room for something that can go, or `None`: there is none even when all else has gone that can.
    pub fn room_for(&self, bytes: usize) -> Option<Option<Hold>> {
        let Some(room) = &self.room else { return Some(None) };
        let mut hold = room.hold().spare();
        hold.grow(bytes).ok().map(|()| Some(hold))
    }

    /// The same for a definition, which somebody is about to use: it's counted whether there is room or not, and goes as
    /// soon as nobody uses it any more and the room is wanted.
    fn shelve<T>(&self, it: Arc<T>, bytes: usize) -> Shelved<T> {
        let hold = self.room_for(bytes).unwrap_or_else(|| {
            let mut hold = self.room.as_ref()?.hold().spare();
            hold.must_grow(bytes);
            Some(hold)
        });
        Shelved { it, bytes, used: AtomicU64::new(self.now()), _hold: hold }
    }

    pub fn routine(&self, n: &Name) -> Option<Arc<Routine>> {
        let routines = self.routines.lock().unwrap();
        let r = routines.get(n)?;
        r.used.store(self.now(), Relaxed);
        Some(r.it.clone())
    }

    /// Keep it, if `current` still holds then: it was read, and may have been changed since.
    pub fn put_routine(&self, n: &Name, r: &Arc<Routine>, bytes: usize, current: impl Fn() -> bool) {
        let new = self.shelve(r.clone(), bytes);
        let mut routines = self.routines.lock().unwrap();
        let old = if current() { routines.insert(n.clone(), new) } else { Some(new) };
        drop(routines);
        drop(old);
    }

    pub fn forget_routines(&self, names: &[Name]) {
        let mut routines = self.routines.lock().unwrap();
        let gone: Vec<_> = names.iter().filter_map(|n| routines.remove(n)).collect();
        drop(routines);
        drop(gone);
    }

    /// What `c` was compiled to, if it's still there.
    pub fn body(&self, c: &Compiled) -> Option<Arc<Program>> {
        let p = c.0.program.lock().unwrap().clone()?;
        c.0.used.store(self.now(), Relaxed);
        Some(p)
    }

    /// Keep what `c` was compiled to. Whoever was first has it for everybody.
    pub fn put_body(&self, c: &Compiled, new: Arc<Program>) -> Arc<Program> {
        c.0.used.store(self.now(), Relaxed);
        if !c.0.listed.swap(true, Relaxed) {
            let mut bodies = self.bodies.lock().unwrap();
            if bodies.len() == bodies.capacity() {
                bodies.retain(|b| b.strong_count() > 0);
            }
            bodies.push(Arc::downgrade(&c.0));
        }
        c.0.program.lock().unwrap().get_or_insert(new).clone()
    }

    /// How many definitions and how many compiled bodies are kept: for tests.
    pub fn kept(&self) -> (usize, usize) {
        let bodies = self.bodies.lock().unwrap().iter().filter_map(Weak::upgrade).filter(|b| b.program.lock().unwrap().is_some()).count();
        (self.routines.lock().unwrap().len(), bodies)
    }
}

/// Who asks for a little will ask again soon, and each time all that is kept is looked through.
const AT_ONCE: usize = 256 << 10;

impl budget::Spares for Shelf {
    /// (Its locks are held for no longer than it takes to look something up: nobody waits, or asks for room, with one.)
    fn give_up(&self, n: usize) -> usize {
        let n = n.max(AT_ONCE);
        let mut found: Vec<(u64, usize, One)> = Vec::new();
        for slot in self.bodies.lock().unwrap().iter().filter_map(Weak::upgrade) {
            let bytes = slot.program.lock().unwrap().as_ref().filter(|p| Arc::strong_count(p) == 1).map(|p| p.bytes);
            if let Some(bytes) = bytes {
                found.push((slot.used.load(Relaxed), bytes, One::Body(slot)));
            }
        }
        for (name, r) in self.routines.lock().unwrap().iter().filter(|r| r.1.is_idle()) {
            found.push((r.used.load(Relaxed), r.bytes, One::Routine(name.clone())));
        }
        // (Stable: of a routine used last at one time first the body goes.)
        found.sort_by_key(|f| f.0);
        let (mut gone, mut bodies, mut routines) = (0, Vec::new(), Vec::new());
        for (_, bytes, one) in found {
            if gone >= n {
                break;
            }
            // Somebody may have begun to use it.
            let went = match one {
                One::Body(slot) => {
                    let mut p = slot.program.lock().unwrap();
                    let idle = p.as_ref().is_some_and(|p| Arc::strong_count(p) == 1);
                    if idle { p.take().map(|p| bodies.push(p)).is_some() } else { false }
                }
                One::Routine(name) => {
                    let mut all = self.routines.lock().unwrap();
                    let idle = all.get(&name).is_some_and(Shelved::is_idle);
                    if idle { all.remove(&name).map(|r| routines.push(r)).is_some() } else { false }
                }
            };
            gone += if went { bytes } else { 0 };
        }
        // Whoever asks may measure what they allocate meanwhile: this was allocated by others.
        thread_heap::aside(|| drop((bodies, routines)));
        gone
    }
}

impl PartialEq for Compiled {
    /// It is made of what stands beside it.
    fn eq(&self, _: &Compiled) -> bool {
        true
    }
}

impl fmt::Debug for Compiled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Compiled")
    }
}
