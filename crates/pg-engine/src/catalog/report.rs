//! What the upgrade of a database has to tell its owner. Every step adds to one list (`Catalog::tell`), in the commit that does
//! what is told, so a stop half way loses nothing; when the upgrade has ended, `Engine::tell_upgrade` writes all of it to the
//! server's log, the serious first, and then empties the list: a crash between the two tells it twice, never not at all.
//!
//! The client is told nothing: the first login upgrades, whoever that is. A definition's own text may be told, a row's values not.

use super::Catalog;
use serde::{Deserialize, Serialize};

/// How much it matters, the most first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Class {
    /// Using it fails until it is mended.
    Refused,
    /// It works, and decides who sees which rows by something that was taken from its owner's settings.
    Access,
    /// A constraint, an index or a partitioned table that doesn't do all it says.
    Unenforced,
    /// It works, but the same text is refused when it is made again.
    Again,
    /// It works.
    Known,
}

impl Class {
    fn title(self) -> &'static str {
        match self {
            Class::Refused => "refused until mended",
            Class::Access => "works, but check it: access depends on it",
            Class::Unenforced => "not enforced or not used in full",
            Class::Again => "works here, refused when made again",
            Class::Known => "to know",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub class: Class,
    /// `policy p on table s.t`.
    pub object: String,
    /// What is wrong with it.
    pub wrong: String,
    /// What happens until it is mended; empty: nothing.
    pub until: String,
    /// The statement that mends it, or what to do; empty: nothing.
    pub mend: String,
}

impl std::fmt::Display for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}: {}", self.class.title(), self.object, self.wrong)?;
        if !self.until.is_empty() {
            write!(f, ". Until it is mended: {}", self.until)?;
        }
        if !self.mend.is_empty() {
            write!(f, ". To mend it: {}", self.mend)?;
        }
        Ok(())
    }
}

impl Catalog {
    /// One more thing the upgrade's report tells (once, however often a step that was stopped is done).
    pub fn tell(&mut self, class: Class, object: impl Into<String>, wrong: impl Into<String>, until: impl Into<String>, mend: impl Into<String>) {
        let item = Item { class, object: object.into(), wrong: wrong.into(), until: until.into(), mend: mend.into() };
        if !self.upgrade_report.contains(&item) {
            self.upgrade_report.push(item);
        }
    }
}

/// The report's lines: how much there is, then all of it.
pub fn lines(items: &[Item]) -> Vec<String> {
    let mut items: Vec<&Item> = items.iter().collect();
    // (Stable: within a class as the steps told it.)
    items.sort_by_key(|i| i.class);
    let known = items.iter().filter(|i| i.class == Class::Known).count();
    let all = items.len();
    let mut out = vec![format!("upgrade report: {} to look at, {known} more to know", all - known)];
    out.extend(items.iter().enumerate().map(|(n, i)| format!("upgrade report {} of {all}: {i}", n + 1)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_serious_come_first_and_none_is_left_out() {
        let mut c = Catalog::default();
        c.tell(Class::Known, "column g of table public.t", "old values", "", "UPDATE public.t SET a = a");
        c.tell(Class::Refused, "policy p on table public.t", "two meanings", "reading the table fails", "ALTER POLICY ..");
        c.tell(Class::Known, "column g of table public.t", "old values", "", "UPDATE public.t SET a = a");
        assert_eq!(
            lines(&c.upgrade_report),
            [
                "upgrade report: 1 to look at, 1 more to know",
                "upgrade report 1 of 2: refused until mended: policy p on table public.t: two meanings. Until it is mended: reading the table fails. To mend it: ALTER POLICY ..",
                "upgrade report 2 of 2: to know: column g of table public.t: old values. To mend it: UPDATE public.t SET a = a",
            ]
        );
    }
}
