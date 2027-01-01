//! What is kept in memory of a database's definitions because it may be wanted again: tables with their statistics, views,
//! routines, and what bodies were compiled to.
//!
//! It is counted in the database's part of the node's memory, and it goes when anybody finds no room there
//! ([`budget::Spares`]): what wasn't used for longest first, and never what somebody is using. Then it's read, or compiled,
//! again. It is the same then: whoever uses a definition, and be it in a transaction of several statements, has a lock on
//! its name. Nothing is lost with it: statistics are stored when they are found, and rows are counted when a table is read.

use super::{Relation, Routine};
use crate::bind::numbering::Named;
use crate::kept::{ENTRY, Room};
use crate::names::Name;
use crate::programs::Program;
use budget::Hold;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Instant;

pub struct Shelf {
    /// Without one nothing is counted, and nothing goes.
    room: Option<Arc<dyn Room>>,
    began: Instant,
    /// Where the compiled bodies are, routines' and triggers'. (One that is gone is taken out now and then.)
    bodies: Mutex<Vec<Weak<Slot>>>,
    routines: Mutex<HashMap<Name, Shelved<Routine>>>,
    /// By schema, then name.
    relations: Mutex<HashMap<String, HashMap<String, Shelved<Relation>>>>,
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
    /// Whoever compiles it, one at a time; and how much the last one found no room for.
    turn: tokio::sync::Mutex<usize>,
    /// When it was used last ([`Shelf::now`]).
    used: AtomicU64,
    /// It is among [`Shelf::bodies`].
    listed: AtomicBool,
    /// What the text names, once somebody asked: few have more than some hundred bytes of it.
    named: OnceLock<Arc<Named>>,
}

impl Compiled {
    /// They are of one definition.
    pub fn is(&self, o: &Compiled) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }

    /// What the variables and programs are that its text names. (One that names very many is gone through each time.)
    pub fn named(&self, body: &str) -> Arc<Named> {
        if let Some(n) = self.0.named.get() {
            return n.clone();
        }
        let new = Arc::new(Named::of(body));
        if new.bytes() <= 4096 { self.0.named.get_or_init(|| new).clone() } else { new }
    }

    /// To be had by whoever compiles it, for as long as that computes and no longer: others hold memory while they wait for it.
    pub async fn turn(&self) -> tokio::sync::MutexGuard<'_, usize> {
        self.0.turn.lock().await
    }
}

/// Something that can go.
enum One<'a> {
    Body(&'a Slot),
    Routine(&'a Name),
    Relation(&'a str, &'a str),
}

/// Whether nobody has a definition but the shelf.
trait Idle {
    fn is_idle(&self) -> bool;
}

impl Idle for Arc<Routine> {
    fn is_idle(&self) -> bool {
        Arc::strong_count(self) == 1
    }
}

impl Idle for Arc<Relation> {
    fn is_idle(&self) -> bool {
        Arc::strong_count(self) == 1 && if let Relation::Table(t) = &**self { Arc::strong_count(t) == 1 } else { true }
    }
}

impl Shelf {
    pub fn new(room: Option<Arc<dyn Room>>) -> Arc<Shelf> {
        let shelf = Arc::new(Shelf { room, began: Instant::now(), bodies: Mutex::default(), routines: Mutex::default(), relations: Mutex::default() });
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

    /// For a definition that somebody is about to use: it's counted whether there is room or not, and goes as soon as nobody
    /// uses it any more and the room is wanted.
    fn shelve<T>(&self, it: Arc<T>, bytes: usize) -> Shelved<T> {
        let bytes = bytes + ENTRY + size_of::<Shelved<T>>();
        let hold = self.room.as_ref().map(|room| {
            let mut hold = room.hold().spare();
            if hold.grow(bytes).is_err() {
                hold.must_grow(bytes);
            }
            hold
        });
        Shelved { it, bytes, used: AtomicU64::new(self.now()), _hold: hold }
    }

    pub fn routine(&self, n: &Name) -> Option<Arc<Routine>> {
        let routines = self.routines.lock().unwrap();
        let r = routines.get(n)?;
        r.used.store(self.now(), Relaxed);
        Some(r.it.clone())
    }

    /// Keep it, if `current` still holds then: it was read, and may have been changed since. The one to use: of those who read
    /// it at one time whoever was first has it for everybody, with what it's compiled to.
    pub fn put_routine(&self, n: &Name, r: Arc<Routine>, bytes: usize, current: impl Fn() -> bool) -> Arc<Routine> {
        let new = self.shelve(r.clone(), bytes);
        let mut routines = self.routines.lock().unwrap();
        let current = current();
        let first = routines.get(n).filter(|_| current).map(|first| first.it.clone());
        if current && first.is_none() {
            routines.insert(n.clone(), new);
            return r;
        }
        drop(routines);
        first.unwrap_or(r)
    }

    pub fn forget_routines(&self, names: &[Name]) {
        let mut routines = self.routines.lock().unwrap_or_else(PoisonError::into_inner);
        let gone: Vec<_> = names.iter().filter_map(|n| routines.remove(n)).collect();
        drop(routines);
        drop(gone);
    }

    pub fn relation(&self, schema: &str, name: &str) -> Option<Arc<Relation>> {
        let relations = self.relations.lock().unwrap();
        let r = relations.get(schema)?.get(name)?;
        r.used.store(self.now(), Relaxed);
        Some(r.it.clone())
    }

    /// [`Shelf::put_routine`]
    pub fn put_relation(&self, schema: &str, name: &str, r: Arc<Relation>, bytes: usize, current: impl Fn() -> bool) -> Arc<Relation> {
        let new = self.shelve(r.clone(), bytes);
        let mut relations = self.relations.lock().unwrap();
        let current = current();
        let first = relations.get(schema).and_then(|s| s.get(name)).filter(|_| current).map(|first| first.it.clone());
        if current && first.is_none() {
            relations.entry(schema.into()).or_default().insert(name.into(), new);
            return r;
        }
        drop(relations);
        first.unwrap_or(r)
    }

    /// Put a relation in another's place, if that is still the one known. (It takes as much: only its statistics are
    /// other ones.)
    pub fn replace_relation(&self, schema: &str, name: &str, old: &Arc<Relation>, new: &Arc<Relation>) {
        let mut relations = self.relations.lock().unwrap();
        if let Some(r) = relations.get_mut(schema).and_then(|s| s.get_mut(name)).filter(|r| Arc::ptr_eq(&r.it, old)) {
            r.it = new.clone();
        }
    }

    pub fn forget_relations<'a>(&self, names: impl Iterator<Item = (&'a str, &'a str)>) {
        let mut relations = self.relations.lock().unwrap_or_else(PoisonError::into_inner);
        let gone: Vec<_> = names.filter_map(|(schema, name)| relations.get_mut(schema)?.remove(name)).collect();
        drop(relations);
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

    /// How many tables and views, routines and compiled bodies are kept: for tests.
    pub fn kept(&self) -> (usize, usize, usize) {
        let bodies = self.bodies.lock().unwrap().iter().filter_map(Weak::upgrade).filter(|b| b.program.lock().unwrap().is_some()).count();
        (self.relations.lock().unwrap().values().map(HashMap::len).sum(), self.routines.lock().unwrap().len(), bodies)
    }
}

/// Who asks for a little will ask again soon, and each time all that is kept is looked through.
const AT_ONCE: usize = 256 << 10;

impl budget::Spares for Shelf {
    /// Whoever asks may measure what they allocate meanwhile: what goes was allocated by others.
    fn give_up(&self, n: usize) -> usize {
        thread_heap::aside(|| self.let_go(n))
    }

    fn idle(&self) -> usize {
        thread_heap::aside(|| {
            let slots: Vec<Arc<Slot>> = self.bodies.lock().unwrap().iter().filter_map(Weak::upgrade).collect();
            let body = |s: &Arc<Slot>| s.program.lock().unwrap().as_ref().filter(|p| Arc::strong_count(p) == 1).map_or(0, |p| p.bytes);
            let bodies: usize = slots.iter().map(body).sum();
            let routines: usize = self.routines.lock().unwrap().values().filter(|r| r.it.is_idle()).map(|r| r.bytes).sum();
            let relations: usize = self.relations.lock().unwrap().values().flat_map(HashMap::values).filter(|r| r.it.is_idle()).map(|r| r.bytes).sum();
            bodies + routines + relations
        })
    }
}

impl Shelf {
    /// What a statement needs that only waits to begin again goes too, and is compiled once more. Kept for those who wait it would
    /// be room that those who run don't have: with ten functions in one another and four connections in each of five databases about
    /// 115 of the 256 MB that are open to them. There all twenty are answered as it is, in the same time as when nothing went.
    ///
    /// (Its locks are held for no longer than it takes to look something up: nobody waits, or asks for room, with one.)
    fn let_go(&self, n: usize) -> usize {
        let n = n.max(AT_ONCE);
        let mut found: Vec<(u64, usize, One)> = Vec::new();
        // (Whoever else has one may let go of it now: then it is dropped at the end, with the others.)
        let slots: Vec<Arc<Slot>> = self.bodies.lock().unwrap().iter().filter_map(Weak::upgrade).collect();
        for slot in &slots {
            let bytes = slot.program.lock().unwrap().as_ref().filter(|p| Arc::strong_count(p) == 1).map(|p| p.bytes);
            if let Some(bytes) = bytes {
                found.push((slot.used.load(Relaxed), bytes, One::Body(slot)));
            }
        }
        // Nobody else has two of its locks at a time. From here on nobody begins to use a definition; a body somebody may.
        let (mut routines, mut relations) = (self.routines.lock().unwrap(), self.relations.lock().unwrap());
        for (name, r) in routines.iter().filter(|r| r.1.it.is_idle()) {
            found.push((r.used.load(Relaxed), r.bytes, One::Routine(name)));
        }
        for (schema, its) in relations.iter() {
            for (name, r) in its.iter().filter(|r| r.1.it.is_idle()) {
                found.push((r.used.load(Relaxed), r.bytes, One::Relation(schema, name)));
            }
        }
        // (Stable: of a routine used last at one time first the body goes.)
        found.sort_by_key(|f| f.0);
        let (mut gone, mut bodies, mut names, mut tables) = (0, Vec::new(), Vec::new(), Vec::new());
        for (_, bytes, one) in found {
            if gone >= n {
                break;
            }
            match one {
                One::Body(slot) => {
                    let mut p = slot.program.lock().unwrap();
                    if p.as_ref().is_none_or(|p| Arc::strong_count(p) > 1) {
                        continue;
                    }
                    bodies.push(p.take());
                }
                One::Routine(name) => names.push(name.clone()),
                One::Relation(schema, name) => tables.push((schema.to_string(), name.to_string())),
            }
            gone += bytes;
        }
        let routines_gone: Vec<_> = names.iter().map(|n| routines.remove(n)).collect();
        let relations_gone: Vec<_> = tables.iter().filter_map(|(schema, name)| relations.get_mut(schema)?.remove(name)).collect();
        drop((routines, relations));
        drop((bodies, slots, routines_gone, relations_gone));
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
