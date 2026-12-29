//! While a stored definition is bound nothing is looked up by name, and nothing is chosen by matching
//! types: every function, operator, cast, type, collation and relation it uses was decided when it was
//! made, and is read from its table (`binder::decisions`).
//!
//! It is enforced here, not by a list of what must ask the table: every search of the catalog by name
//! and every choice among overloads says so (`by_name`). One made while a stored definition is bound is
//! an internal error of what binds it (`Binder::with_mode`), whatever came of the search.

use std::cell::{Cell, RefCell};

thread_local! {
    /// Functions and operators not to be found (`hide`).
    static HIDDEN: RefCell<Option<std::collections::HashSet<u32>>> = const { RefCell::new(None) };
    static HIDING: Cell<bool> = const { Cell::new(false) };
    static SEALED: Cell<bool> = const { Cell::new(false) };
    static BROKEN: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Puts the seal back as it was, also when what ran under it panics.
pub(crate) struct Seal(bool);

impl Drop for Seal {
    fn drop(&mut self) {
        SEALED.set(self.0);
    }
}

/// Seal the catalog until the guard goes, or open it for what searches for something else than what a
/// definition's text means: how a name shows under the session's path, what a function called now does,
/// the planner's own operators.
pub(crate) fn seal(on: bool) -> Seal {
    Seal(SEALED.replace(on))
}

/// `name` is searched for.
#[inline]
pub(crate) fn by_name(what: &str, name: &str) {
    if SEALED.get() {
        broken(what, name);
    }
}

#[cold]
fn broken(what: &str, name: &str) {
    BROKEN.with(|b| b.borrow_mut().get_or_insert_with(|| format!("{what} {name} is looked up while a stored definition is bound")).len());
    if std::env::var_os("ROLL_SEAL_TRACE").is_some() {
        eprintln!("SEAL {what} {name}\n{}", std::backtrace::Backtrace::force_capture());
    }
}

/// What was searched for under the seal since the last call.
pub(crate) fn take_broken() -> Option<String> {
    BROKEN.with(|b| b.borrow_mut().take())
}

pub(crate) struct Hide(Option<std::collections::HashSet<u32>>);

impl Drop for Hide {
    fn drop(&mut self) {
        HIDING.set(self.0.is_some());
        HIDDEN.replace(self.0.take());
    }
}

/// Leave these functions and operators out of every search until the guard goes (`old_defs`).
pub(crate) fn hide(oids: std::collections::HashSet<u32>) -> Hide {
    HIDING.set(true);
    Hide(HIDDEN.replace(Some(oids)))
}

/// Puts back whether anything is hidden.
pub(crate) struct Shown(bool);

impl Drop for Shown {
    fn drop(&mut self) {
        HIDING.set(self.0);
    }
}

/// Hide nothing until the guard goes: what a function that is called does isn't part of the definition.
pub(crate) fn hide_nothing() -> Shown {
    Shown(HIDING.replace(false))
}

#[inline]
pub(crate) fn hidden(oid: u32) -> bool {
    HIDING.get() && HIDDEN.with_borrow(|h| h.as_ref().is_some_and(|h| h.contains(&oid)))
}
