//! Collations: what a collation does once an expression has derived it (pg_locale.c and its
//! providers). Comparison (`varstr_cmp`), equality and grouping under nondeterministic
//! collations, case mapping (upper, lower, initcap, casefold), and the regex engine's
//! character classification, per provider:
//!
//! - builtin (C, C.UTF-8, PG_UNICODE_FAST): byte order; Postgres's own Unicode case tables;
//! - libc: C and POSIX are ASCII-only; other locales behave as the reference server's musl
//!   does (byte order, its Unicode classes and simple case mappings);
//! - ICU: ICU4C 78.1, the reference server's ICU (see icu.rs).
//!
//! The database default ("default", oid 100) is the database's own locale (dblocale.rs:
//! pg_database's provider and locale, libc C unless initdb or CREATE DATABASE chose
//! another), which the catalog carries (`Catalog::db_locale`).

pub mod case;
pub mod dblocale;
pub mod icu;
pub mod labels;
#[cfg(feature = "icu4x")]
mod icu4x;
mod libc;
#[rustfmt::skip]
mod tables;

use crate::catalog::names::SearchPath;
use crate::error::{Error, Result, code};
use crate::types::Value;
use crate::types::regex::Strategy;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub use dblocale::{DbDefault, DbLocale};

pub const DEFAULT_OID: u32 = 100;
pub const C_OID: u32 = 950;
pub const POSIX_OID: u32 = 951;

/// A pg_collation row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CollationDef {
    pub oid: u32,
    pub name: String,
    pub namespace: u32,
    pub owner: u32,
    /// 'd' default, 'c' libc, 'i' ICU, 'b' builtin.
    pub provider: char,
    pub deterministic: bool,
    pub encoding: i32,
    pub collate: Option<String>,
    pub ctype: Option<String>,
    pub locale: Option<String>,
    pub icu_rules: Option<String>,
    pub version: Option<String>,
}

impl CollationDef {
    /// The locale string the provider's version and behavior come from.
    pub fn locale_str(&self) -> &str {
        match self.provider {
            'c' => self.collate.as_deref().unwrap_or(""),
            _ => self.locale.as_deref().unwrap_or(""),
        }
    }
}

/// The collations Postgres 18's initdb made in the reference server, in oid order.
pub fn static_defs() -> &'static [CollationDef] {
    static DEFS: OnceLock<Vec<CollationDef>> = OnceLock::new();
    DEFS.get_or_init(|| {
        let field = |s: &str| crate::catalog::system::copy_field(s);
        include_str!("../../catalog/data/pg_collation.tsv")
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                CollationDef {
                    oid: f[0].parse().unwrap_or(0),
                    name: field(f[1]).unwrap_or_default(),
                    namespace: f[2].parse().unwrap_or(11),
                    owner: f[3].parse().unwrap_or(10),
                    provider: f[4].chars().next().unwrap_or('c'),
                    deterministic: f[5] == "t",
                    encoding: f[6].parse().unwrap_or(-1),
                    collate: field(f[7]),
                    ctype: field(f[8]),
                    locale: field(f[9]),
                    icu_rules: field(f[10]),
                    version: field(f[11]),
                }
            })
            .collect()
    })
}

/// (locale, version) of the imported ICU collations.
#[cfg(feature = "icu4x")]
pub(crate) fn static_icu_locales() -> &'static [(String, String)] {
    static LOCS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    LOCS.get_or_init(|| {
        static_defs()
            .iter()
            .filter(|d| d.provider == 'i')
            .filter_map(|d| Some((d.locale.clone()?, d.version.clone()?)))
            .collect()
    })
}

/// A built-in collation by name.
pub fn static_by_name(name: &str) -> Option<&'static CollationDef> {
    static BY_NAME: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    let map = BY_NAME.get_or_init(|| {
        static_defs()
            .iter()
            .enumerate()
            .map(|(i, d)| (d.name.as_str(), i))
            .collect()
    });
    map.get(name).map(|&i| &static_defs()[i])
}

/// A built-in collation by oid.
pub fn static_by_oid(oid: u32) -> Option<&'static CollationDef> {
    static BY_OID: OnceLock<HashMap<u32, usize>> = OnceLock::new();
    let map = BY_OID.get_or_init(|| {
        static_defs()
            .iter()
            .enumerate()
            .map(|(i, d)| (d.oid, i))
            .collect()
    });
    map.get(&oid).map(|&i| &static_defs()[i])
}

/// How a collation classifies characters and maps case.
#[derive(Clone, Debug)]
pub enum Ctype {
    /// ctype C (C, POSIX, builtin C): ASCII only.
    Ascii,
    /// The builtin provider: simple mappings (C.UTF-8) or full ones (PG_UNICODE_FAST).
    Builtin { full: bool },
    /// A libc locale other than C/POSIX (musl).
    Libc,
    /// ICU, under the collation's locale.
    Icu(Arc<icu::Icu>),
}

/// An opened collation (`pg_locale_t`).
#[derive(Clone, Debug)]
pub struct Collation {
    pub oid: u32,
    pub name: String,
    pub provider: char,
    pub deterministic: bool,
    pub ctype: Ctype,
    /// `collate_is_c`: strings sort by their bytes, as the planner knows (a libc locale
    /// other than C or POSIX isn't, though musl's strcoll compares bytes too).
    pub collate_is_c: bool,
    icu: Option<Arc<icu::Icu>>,
    /// A composite type's comparison (`Collation::record`): per field, the collation its
    /// values compare under.
    pub fields: Option<Arc<[Option<Arc<Collation>>]>>,
    /// An enum's comparison (`Collation::enumeration`): its labels by their places.
    pub labels: Option<Arc<labels::Labels>>,
    /// bpchar's (`Collation::blank_trimmed`): strings without their trailing spaces. The
    /// collation's own `deterministic` and oid; this one's `deterministic` is false (equal
    /// values can differ in bytes).
    trims: Option<(bool, u32)>,
    /// A hash partition key's, of a table made before `partition::PartKey::hash`: its rows were
    /// routed by the hash before (`partition::row_hash`).
    pub legacy_hash: bool,
}

/// `builtin_validate_locale`'s canonical names.
pub fn builtin_canonical(locale: &str) -> Option<&'static str> {
    match locale {
        "C" => Some("C"),
        "C.UTF-8" | "C.UTF8" => Some("C.UTF-8"),
        "PG_UNICODE_FAST" => Some("PG_UNICODE_FAST"),
        _ => None,
    }
}

fn is_c_locale(l: &str) -> bool {
    l == "C" || l == "POSIX"
}

impl Collation {
    /// `pg_newlocale_from_collation`.
    pub fn open(def: &CollationDef) -> Result<Collation> {
        let mut icu = None;
        let ctype = match def.provider {
            // (pg_collation's own "default" row: libc C, the default locale.)
            'd' => Ctype::Ascii,
            'b' => match def.locale.as_deref().and_then(builtin_canonical) {
                Some("C") => Ctype::Ascii,
                Some("PG_UNICODE_FAST") => Ctype::Builtin { full: true },
                Some(_) => Ctype::Builtin { full: false },
                None => {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!(
                            "invalid locale name \"{}\" for builtin provider",
                            def.locale.as_deref().unwrap_or("")
                        ),
                    ));
                }
            },
            'i' => {
                let opened = Arc::new(icu::open(
                    def.locale.as_deref().unwrap_or(""),
                    def.icu_rules.as_deref(),
                )?);
                icu = Some(opened.clone());
                Ctype::Icu(opened)
            }
            _ => {
                if is_c_locale(def.ctype.as_deref().unwrap_or("C")) {
                    Ctype::Ascii
                } else {
                    Ctype::Libc
                }
            }
        };
        let collate_is_c = match def.provider {
            'c' => is_c_locale(def.collate.as_deref().unwrap_or("C")),
            'i' => false,
            _ => true,
        };
        Ok(Collation {
            oid: def.oid,
            name: identity(def),
            provider: def.provider,
            deterministic: def.deterministic,
            ctype,
            collate_is_c,
            icu,
            fields: None,
            labels: None,
            trims: None,
            legacy_hash: false,
        })
    }

    /// record_cmp's comparison of a composite type's values: field `i` under `fields[i]`
    /// (its attcollation, kept only when it doesn't compare as bytes, or a nested composite's
    /// own), the others as their type compares them; None when no field needs one. Records
    /// carry no type, so the binder derives this from theirs (`binder::record_coll`) and it
    /// travels as any collation does: with a call, a sort key's `<`, an index key column.
    pub fn record(fields: Vec<Option<Arc<Collation>>>) -> Option<Arc<Collation>> {
        if fields.iter().all(Option::is_none) {
            return None;
        }
        // An identity of its own, the same for the same fields' collations: pathkeys and
        // index keys match collations by oid. (Real collation oids stay below 2^31.)
        let mut h: u32 = 0x811c_9dc5;
        for f in &fields {
            for b in f.as_ref().map_or(0, |c| c.oid).to_le_bytes() {
                h = (h ^ b as u32).wrapping_mul(0x0100_0193);
            }
        }
        Some(Arc::new(Collation {
            oid: h | 0x8000_0000,
            name: "record".into(),
            provider: 'r',
            deterministic: fields.iter().flatten().all(|c| c.deterministic),
            ctype: Ctype::Ascii,
            collate_is_c: false,
            icu: None,
            fields: Some(fields.into()),
            labels: None,
            trims: None,
            legacy_hash: false,
        }))
    }

    /// The comparison function `f` of a type's made default btree class (`partition::comparator`), as values are told
    /// apart by: equal ones needn't be the same bytes.
    pub fn of_class(f: u32) -> Option<Arc<Collation>> {
        let c = crate::catalog::partition::comparator(f)?;
        Some(Arc::new(Collation { oid: f.wrapping_mul(0x9E37_79B1) | 0x8000_0000, deterministic: false, ..(*c).clone() }))
    }

    /// `of_class` of varchar's class, its function called under the collation named `name`.
    fn of_string_class(f: u32, name: Option<&str>) -> Option<Arc<Collation>> {
        let Some(name) = name.filter(|n| *n != "default") else { return Collation::of_class(f) };
        let c = crate::catalog::partition::comparator_under(f, name, 0)?;
        let of_name = name.bytes().fold(f.wrapping_mul(0x9E37_79B1), |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
        Some(Arc::new(Collation { oid: of_name | 0x8000_0000, deterministic: false, ..(*c).clone() }))
    }

    /// Of an array whose elements a function compares (`of_class`).
    fn of_elements(self: Arc<Collation>) -> Arc<Collation> {
        Arc::new(Collation {
            oid: self.oid.wrapping_mul(0x0100_0193) | 0x8000_0000,
            name: "elements".into(),
            provider: 'a',
            fields: Some(vec![Some(self.clone())].into()),
            ..(*self).clone()
        })
    }

    /// What an array's elements compare under.
    pub fn element(&self) -> &Collation {
        match (&self.fields, self.provider) {
            (Some(f), 'a') => f.first().and_then(Option::as_deref).unwrap_or(self),
            _ => self,
        }
    }

    /// Whether a made function compares these values or some inside them: nothing else says which are equal.
    pub fn by_function(&self) -> bool {
        crate::catalog::partition::comparator_fn(self).is_some() || self.fields.iter().flat_map(|f| f.iter()).flatten().any(|c| c.by_function())
    }

    /// This one, for a hash partition key whose rows went by the hash before (`legacy_hash`).
    pub fn hashed_as_before(&self) -> Collation {
        Collation { legacy_hash: true, ..self.clone() }
    }

    /// enum_cmp: the values of enum `labels.oid` by their labels' places (`EnumType::order`).
    pub fn enumeration(labels: labels::Labels) -> Collation {
        Collation {
            // (As a record's: an identity of its own, the type's.)
            oid: labels.oid.wrapping_mul(0x9E37_79B1) | 0x8000_0000,
            name: "enum".into(),
            provider: 'e',
            deterministic: true,
            ctype: Ctype::Ascii,
            collate_is_c: false,
            icu: None,
            fields: None,
            labels: Some(Arc::new(labels)),
            trims: None,
            legacy_hash: false,
        }
    }

    /// bpcharcmp under this collation, for bpchar values inside an array, a range or a
    /// composite, and partition bounds (a bare one's operators trim their operands themselves).
    pub fn blank_trimmed(&self) -> Arc<Collation> {
        if self.trims.is_some() {
            return Arc::new(self.clone());
        }
        Arc::new(Collation {
            oid: self.oid.wrapping_mul(0x9E37_79B1).wrapping_add(0x42) | 0x8000_0000,
            deterministic: false,
            trims: Some((self.deterministic, self.oid)),
            ..self.clone()
        })
    }

    /// The collation strings sort and compare under when that isn't by bytes, by oid; one that
    /// trims as the collation it is made of (bpchar's operators trim by themselves).
    pub fn order_oid(&self) -> Option<u32> {
        match self.trims {
            Some((exact, oid)) => (self.icu.is_some() || !exact).then_some(oid),
            None => (!self.bytewise() || !self.deterministic).then_some(self.oid),
        }
    }

    /// Whether equal strings are the same bytes, those of a blank-trimmed one after trimming:
    /// `deterministic` of the collation itself.
    pub fn exact(&self) -> bool {
        self.trims.map_or(self.deterministic, |t| t.0)
    }

    /// A string as it is compared: bpchar's without trailing spaces.
    fn shown<'a>(&self, s: &'a str) -> &'a str {
        if self.trims.is_some() { crate::types::text::bpchar_trim(s) } else { s }
    }

    /// Whether strings compare as bytes (`collate_is_c`, or a libc locale whose strcoll is
    /// strcmp). A record collation, an enum's and one that trims never do.
    pub fn bytewise(&self) -> bool {
        self.icu.is_none() && self.fields.is_none() && self.labels.is_none() && self.trims.is_none()
    }

    /// `ctype_is_c`.
    pub fn ctype_is_c(&self) -> bool {
        matches!(self.ctype, Ctype::Ascii)
    }

    /// `pg_strcoll` (no tie-break).
    pub fn strcoll(&self, a: &str, b: &str) -> Ordering {
        match &self.icu {
            None => a.as_bytes().cmp(b.as_bytes()),
            Some(i) => icu_compare(i, a, b),
        }
    }

    /// `varstr_cmp`: strcoll, with deterministic collations breaking ties by bytes.
    pub fn cmp(&self, a: &str, b: &str) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        if let Some(l) = &self.labels {
            return l.cmp(a, b);
        }
        let (a, b) = (self.shown(a), self.shown(b));
        match &self.icu {
            None => a.as_bytes().cmp(b.as_bytes()),
            Some(i) => match icu_compare(i, a, b) {
                Ordering::Equal if self.exact() => a.as_bytes().cmp(b.as_bytes()),
                o => o,
            },
        }
    }

    /// texteq under the collation.
    pub fn eq(&self, a: &str, b: &str) -> bool {
        if self.deterministic {
            a == b
        } else {
            self.cmp(a, b) == Ordering::Equal
        }
    }

    /// A key equal for strings the collation finds equal (for hashing and grouping under a
    /// nondeterministic collation: its sort key, with the terminating NUL hashtext hashes).
    pub fn key(&self, s: &str) -> Vec<u8> {
        let s = self.shown(s);
        match (&self.icu, self.exact()) {
            (Some(i), false) => match unicode(s) {
                Some(u) => i.sort_key(&u),
                None => i.sort_key(s),
            },
            _ => s.as_bytes().to_vec(),
        }
    }

    /// A byte string comparing as `strcoll` does (ICU's sort key; the bytes for a collation
    /// that sorts by them).
    pub fn sort_key(&self, s: &str) -> Vec<u8> {
        let s = self.shown(s);
        match &self.icu {
            Some(i) => match unicode(s) {
                Some(u) => i.sort_key(&u),
                None => i.sort_key(s),
            },
            None => s.as_bytes().to_vec(),
        }
    }

    /// Append the parts of an index key a string has under this collation (each ended by
    /// `put`): they compare as the strings do and are the same for equal ones.
    pub fn index_key(&self, s: &str, put: &mut dyn FnMut(&[u8])) {
        if let Some(l) = &self.labels {
            return put(&l.key(s));
        }
        let s = self.shown(s);
        if self.icu.is_some() {
            // (Without ICU's terminating 0.)
            let mut k = self.sort_key(s);
            if k.last() == Some(&0) {
                k.pop();
            }
            put(&k);
        }
        if self.icu.is_none() || self.exact() {
            put(s.as_bytes());
        }
    }

    /// The ctype case mapping and regex classes go by: a libc locale in a database whose
    /// encoding isn't UTF8 maps bytes with musl's `toupper`, which knows ASCII only.
    fn eff_ctype(&self) -> &Ctype {
        match &self.ctype {
            Ctype::Libc if database_encoding() != dblocale::UTF8 => &Ctype::Ascii,
            c => c,
        }
    }

    pub fn upper(&self, s: &str) -> String {
        if let Some(r) = self.icu_mapped(s, |i, u| i.upper(u)) {
            return r;
        }
        match self.eff_ctype() {
            Ctype::Ascii => s.to_ascii_uppercase(),
            Ctype::Builtin { full } => case::convert(s, case::CaseKind::Upper, *full),
            Ctype::Libc => libc::upper(s),
            Ctype::Icu(i) => i.upper(s),
        }
    }

    pub fn lower(&self, s: &str) -> String {
        if let Some(r) = self.icu_mapped(s, |i, u| i.lower(u)) {
            return r;
        }
        match self.eff_ctype() {
            Ctype::Ascii => s.to_ascii_lowercase(),
            Ctype::Builtin { full } => case::convert(s, case::CaseKind::Lower, *full),
            Ctype::Libc => libc::lower(s),
            Ctype::Icu(i) => i.lower(s),
        }
    }

    pub fn casefold(&self, s: &str) -> String {
        match self.eff_ctype() {
            Ctype::Ascii => s.to_ascii_lowercase(),
            Ctype::Builtin { full } => case::convert(s, case::CaseKind::Fold, *full),
            Ctype::Libc => libc::lower(s),
            Ctype::Icu(i) => i.fold(s),
        }
    }

    pub fn initcap(&self, s: &str) -> String {
        if let Some(r) = self.icu_mapped(s, |i, u| i.title(u)) {
            return r;
        }
        match self.eff_ctype() {
            Ctype::Ascii => {
                let mut out = String::with_capacity(s.len());
                let mut prev_alnum = false;
                for c in s.chars() {
                    let c = if prev_alnum {
                        c.to_ascii_lowercase()
                    } else {
                        c.to_ascii_uppercase()
                    };
                    out.push(c);
                    prev_alnum = c.is_ascii_alphanumeric();
                }
                out
            }
            Ctype::Builtin { full } => {
                let posix = !*full;
                case::title(s, *full, |c| {
                    Strategy::Builtin { posix }.isalnum(c)
                })
            }
            Ctype::Libc => libc::title(s),
            Ctype::Icu(i) => i.title(s),
        }
    }

    /// An ICU case mapping in a database whose encoding isn't UTF8: ICU maps the text as
    /// Unicode, and the result comes back in the database's encoding.
    fn icu_mapped(&self, s: &str, f: impl Fn(&icu::Icu, &str) -> String) -> Option<String> {
        let Ctype::Icu(i) = &self.ctype else {
            return None;
        };
        let u = unicode(s)?;
        let enc = database_encoding();
        Some(crate::types::mbconv::server::from_unicode(enc, &f(i, &u)).unwrap_or_else(|_| s.to_string()))
    }

    /// The regex engine's strategy (`pg_set_regex_collation`).
    pub fn regex_strategy(&self) -> Result<Strategy> {
        if !self.deterministic {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "nondeterministic collations are not supported for regular expressions",
            ));
        }
        Ok(match self.eff_ctype() {
            Ctype::Ascii => Strategy::C,
            Ctype::Builtin { full } => Strategy::Builtin { posix: !*full },
            Ctype::Libc => Strategy::Libc,
            Ctype::Icu(_) => Strategy::Icu,
        })
    }
}

/// Character probes and simple case mappings of the libc and ICU strategies, for the regex
/// engine.
pub mod probes {
    pub use super::libc::{
        isalnum as libc_isalnum, isalpha as libc_isalpha, isdigit as libc_isdigit,
        isgraph as libc_isgraph, islower as libc_islower, isprint as libc_isprint,
        ispunct as libc_ispunct, isspace as libc_isspace, isupper as libc_isupper,
        tolower as libc_tolower, toupper as libc_toupper,
    };
    pub use super::icu::probes::{
        isalnum as icu_isalnum, isalpha as icu_isalpha, isdigit as icu_isdigit,
        isgraph as icu_isgraph, islower as icu_islower, isprint as icu_isprint,
        ispunct as icu_ispunct, isspace as icu_isspace, isupper as icu_isupper,
        tolower as icu_tolower, toupper as icu_toupper,
    };
}

/// Text of a database whose encoding isn't UTF8 as Unicode (what Postgres gives ICU);
/// `None` in a UTF8 database or for ASCII.
fn unicode(s: &str) -> Option<String> {
    let enc = database_encoding();
    if enc == dblocale::UTF8 || s.is_ascii() {
        return None;
    }
    crate::types::mbconv::server::to_unicode(enc, s).ok().map(|u| u.into_owned())
}

/// ICU's comparison of `a` and `b` (as Unicode).
fn icu_compare(i: &icu::Icu, a: &str, b: &str) -> Ordering {
    match (unicode(a), unicode(b)) {
        (None, None) => i.compare(a, b),
        (ua, ub) => i.compare(ua.as_deref().unwrap_or(a), ub.as_deref().unwrap_or(b)),
    }
}

/// Opened collations, by definition.
fn cache() -> &'static Mutex<HashMap<String, Arc<Collation>>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<Collation>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The opened collation of a definition (cached).
pub fn get(def: &CollationDef) -> Result<Arc<Collation>> {
    let key = format!(
        "{}\u{1}{}\u{1}{}\u{1}{:?}\u{1}{:?}\u{1}{:?}\u{1}{:?}",
        def.oid, def.name, def.provider, def.deterministic, def.locale, def.ctype, def.icu_rules
    );
    if let Some(c) = cache().lock().map(|m| m.get(&key).cloned()).ok().flatten() {
        return Ok(c);
    }
    let c = Arc::new(Collation::open(def)?);
    if let Ok(mut m) = cache().lock() {
        if m.len() > 4096 {
            m.clear();
        }
        m.insert(key, c.clone());
    }
    Ok(c)
}

/// libc C, the default of a database whose catalog carries no locale.
fn libc_c() -> &'static Arc<Collation> {
    static D: OnceLock<Arc<Collation>> = OnceLock::new();
    D.get_or_init(|| DbDefault::open(DbLocale::default()).expect("libc C").collation)
}

/// The default collation of the database `cat` is a catalog of (`init_database_collation`).
pub fn default_for(cat: &crate::catalog::Catalog) -> Arc<Collation> {
    match &cat.db_locale {
        Some(d) => d.collation.clone(),
        None => libc_c().clone(),
    }
}

/// The locale of the database `cat` is a catalog of.
pub fn db_locale(cat: &crate::catalog::Catalog) -> DbLocale {
    cat.db_locale.as_ref().map(|d| d.locale.clone()).unwrap_or_default()
}

thread_local! {
    /// The default collation of the database whose statement runs on this thread, for what
    /// runs under DEFAULT_COLLATION_OID with no catalog at hand (text search, jsonpath's
    /// like_regex, calls the binder attached no collation to); set from the catalog by
    /// `binder::note_catalog`.
    static DEFAULT: std::cell::RefCell<Option<Arc<DbDefault>>> = const { std::cell::RefCell::new(None) };
}

/// Make `cat`'s database default the thread's (`default`).
pub fn note_default(cat: &crate::catalog::Catalog) {
    let d = cat.db_locale.as_ref();
    DEFAULT.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().map(Arc::as_ptr) != d.map(Arc::as_ptr) {
            *c = d.cloned();
        }
    });
}

/// The default collation of the database whose statement runs on this thread (libc C when
/// none has run).
pub fn default() -> Arc<Collation> {
    DEFAULT
        .with(|c| c.borrow().as_ref().map(|d| d.collation.clone()))
        .unwrap_or_else(|| libc_c().clone())
}

/// `default()` when it doesn't compare by bytes (an ICU database), for what compares
/// under DEFAULT_COLLATION_OID on its own (jsonb).
pub fn default_unless_bytewise() -> Option<Arc<Collation>> {
    DEFAULT.with(|c| {
        c.borrow()
            .as_ref()
            .filter(|d| !d.collation.bytewise())
            .map(|d| d.collation.clone())
    })
}

/// `GetDatabaseEncoding()` of the database whose statement runs on this thread (UTF8
/// when none has run).
pub fn database_encoding() -> i32 {
    DEFAULT.with(|c| c.borrow().as_ref().map_or(dblocale::UTF8, |d| d.locale.encoding))
}

/// `database_ctype_is_c` of the database whose statement runs on this thread: text search
/// classifies characters by the database's LC_CTYPE (libc's), whatever its provider.
pub fn database_ctype_is_c() -> bool {
    DEFAULT.with(|c| c.borrow().as_ref().is_none_or(|d| d.locale.ctype_is_c()))
}

/// A collation by (unqualified) name: the catalog's own ones, then the built-in ones;
/// "default" is the database's.
pub fn by_name(cat: &crate::catalog::Catalog, name: &str) -> Option<Arc<Collation>> {
    if name == "default" {
        return Some(default_for(cat));
    }
    def_by_name(cat, name).and_then(|d| get(&d).ok())
}

/// A collation by oid, as `by_name`.
pub fn by_oid(cat: &crate::catalog::Catalog, oid: u32) -> Option<Arc<Collation>> {
    if oid == DEFAULT_OID {
        return Some(default_for(cat));
    }
    def_by_oid(cat, oid).and_then(|d| get(&d).ok())
}

/// What the engine keeps of a collation (a column's, an index key's, a COLLATE's): a built-in one's
/// name; a CREATE COLLATION one's oid after a NUL, which no name a user writes can hold. Two
/// schemas' collations of one name are two, and one that is renamed stays itself.
pub fn identity(d: &CollationDef) -> String {
    if d.oid < crate::catalog::FIRST_USER_OID { d.name.clone() } else { format!("\0{}", d.oid) }
}

/// `identity` of a user's collation, by its oid.
pub(crate) fn identity_of(oid: u32) -> String {
    format!("\0{oid}")
}

pub(crate) fn identity_oid(id: &str) -> Option<u32> {
    id.strip_prefix('\0')?.parse().ok()
}

/// The identity of the collation `names` means along the path.
pub fn named(cat: &crate::catalog::Catalog, search_path: &SearchPath, names: &[String]) -> Result<Option<String>> {
    Ok(resolve(cat, search_path, names)?.map(|d| identity(&d)))
}

/// A collation's definition by its `identity`.
pub fn def_by_name(cat: &crate::catalog::Catalog, id: &str) -> Option<CollationDef> {
    match identity_oid(id) {
        Some(oid) => cat.collations.get(&oid).map(|d| (**d).clone()),
        None => static_by_name(id).cloned(),
    }
}

/// get_collation_name of an `identity`: the bare name.
pub fn plain_name(cat: &crate::catalog::Catalog, id: &str) -> String {
    match identity_oid(id) {
        Some(oid) => cat.collations.get(&oid).map_or_else(|| oid.to_string(), |d| d.name.clone()),
        None => id.to_string(),
    }
}

/// `plain_name` over the running statement's catalog, for messages.
pub fn label(id: &str) -> String {
    if identity_oid(id).is_none() {
        return id.to_string();
    }
    crate::session::current::with_current(|c| c.txn.try_borrow().ok().map(|t| plain_name(&t.catalog(), id)))
        .flatten()
        .unwrap_or_else(|| id.trim_start_matches('\0').to_string())
}

/// generate_collation_name of an `identity`: quoted, with its schema when the path doesn't find it.
pub fn shown(cat: &crate::catalog::Catalog, search_path: &SearchPath, id: &str) -> String {
    let _open = crate::catalog::seal::seal(false);
    use crate::catalog::quote_ident;
    match identity_oid(id).and_then(|oid| cat.collations.get(&oid)) {
        Some(d) if resolve(cat, search_path, std::slice::from_ref(&d.name)).ok().flatten().is_none_or(|f| f.oid != d.oid) => {
            format!("{}.{}", quote_ident(cat.schema_name(d.namespace)), quote_ident(&d.name))
        }
        _ => quote_ident(&plain_name(cat, id)),
    }
}

/// A collation's definition by oid.
pub fn def_by_oid(cat: &crate::catalog::Catalog, oid: u32) -> Option<CollationDef> {
    if let Some(d) = cat.collations.get(&oid) {
        return Some((**d).clone());
    }
    static_by_oid(oid).cloned()
}

/// Compare two values under a collation: strings by it, arrays element by element; others
/// as their type does.
pub fn cmp_values(c: &Collation, a: &Value, b: &Value) -> Ordering {
    // A stand-in for a made btree operator class's comparison function.
    if let Some(o) = crate::catalog::partition::comparator_cmp(c, a, b) {
        return o;
    }
    match (a, b) {
        (Value::Text(x), Value::Text(y)) => c.cmp(x, y),
        (Value::Ext(crate::ext::types::CITEXT, x), Value::Ext(crate::ext::types::CITEXT, y)) => crate::ext::citext::cmp_under(c, x, y),
        // Ranges of a collatable subtype: their bounds under it.
        (Value::Range(_), Value::Range(_)) | (Value::Multirange(_), Value::Multirange(_)) => {
            let _g = crate::types::range::under_ref(c);
            a.cmp_total(b)
        }
        // record_cmp: a NULL field after a value, two NULLs equal.
        (Value::Record(x), Value::Record(y)) if let Some(f) = &c.fields => {
            for (i, (p, q)) in x.iter().zip(y.iter()).enumerate() {
                let o = match (p.is_null(), q.is_null()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    _ => match f.get(i).and_then(Option::as_ref) {
                        Some(fc) => cmp_values(fc, p, q),
                        None => p.cmp_total(q),
                    },
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        (Value::Array(x), Value::Array(y)) => {
            let c = c.element();
            for (p, q) in x.items.iter().zip(y.items.iter()) {
                let o = match (p.is_null(), q.is_null()) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    _ => cmp_values(c, p, q),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.items.len().cmp(&y.items.len()).then_with(|| x.cmp_shape(y))
        }
        _ => a.cmp_total(b),
    }
}

/// How values of `ty` compare when it isn't as the values say by themselves (`cmp_total`),
/// `DataType::own_order`: a composite's fields each under its attcollation or its type's own
/// order (`Collation::record`: record_cmp), an enum's labels by their places, bpchar values
/// inside another type without their trailing spaces; an array's its elements', a range's its
/// subtype's. None when values compare as they are. A field without a COLLATE (an anonymous
/// record's without one in `RowType::colls`) is under the database default. (A bare string, or an
/// array of strings, is under the collation its expression derives: `for_strings`.)
pub fn for_type(cat: &crate::catalog::Catalog, ty: &crate::types::DataType) -> Option<Arc<Collation>> {
    if !ty.own_order() {
        return None;
    }
    for_type_at(cat, ty, 0, false)
}

/// `for_type` as the operators over whole values compare (record_cmp, array_cmp): what is inside a composite or an
/// array goes by its type's default class, a made one too. An index's keys don't (`for_type`).
pub fn for_operator(cat: &crate::catalog::Catalog, ty: &crate::types::DataType) -> Option<Arc<Collation>> {
    match cat.sorts_by_class(ty) {
        true => for_inside(cat, ty, 0, true),
        false => for_type(cat, ty),
    }
}

/// How values of `ty` are sorted and told apart (ORDER BY, GROUP BY, DISTINCT, UNION, a window's PARTITION BY): by the
/// type's default btree class, a made one's function (`Catalog::type_made_order`); else as `for_operator`.
pub fn for_sort(cat: &crate::catalog::Catalog, ty: &crate::types::DataType) -> Option<Arc<Collation>> {
    match cat.sorts_by_class(ty) {
        true => for_type_at(cat, ty, 0, true),
        false => for_type(cat, ty),
    }
}

/// How strings of type `ty` are sorted and told apart where varchar has a made default btree class, `ty` varchar or an array of it:
/// by the class's function, under the collation named `name`. varchar is the one string type without a class of its own that is the
/// default (it sorts as text), so the one that can be given one. Its operators stay text's, and so does `max`.
pub fn by_varchar_class(cat: &crate::catalog::Catalog, name: Option<&str>, ty: &crate::types::DataType) -> Option<Arc<Collation>> {
    use crate::types::DataType as T;
    if cat.opclasses.is_empty() {
        return None;
    }
    match ty {
        T::Varchar(_) => Collation::of_string_class(cat.type_made_order(ty)?, name),
        T::Array(e) => Some(by_varchar_class(cat, name, e)?.of_elements()),
        _ => None,
    }
}

/// Whether `ty` is citext, or an array of it.
pub fn citext(ty: &crate::types::DataType) -> bool {
    match ty {
        crate::types::DataType::Array(e) => citext(e),
        crate::types::DataType::Base(b) => b.ext == crate::ext::types::CITEXT,
        _ => false,
    }
}

/// What a sort of `ty`'s values under the collation named `name` has to be told: None where the values' own order is it, which is
/// the bytes' for strings and the database's default collation for citext.
pub fn for_order(cat: &crate::catalog::Catalog, name: &str, ty: &crate::types::DataType) -> Option<Arc<Collation>> {
    by_name(cat, name).filter(|c| !c.bytewise() || citext(ty) && by_name(cat, "default").is_some_and(|d| !d.bytewise()))
}

/// The comparison of values of `ty`, a string type or an array of one, inside another type
/// under collation `c`: bpchar's trims; None where they compare as bytes.
pub fn for_strings(c: Arc<Collation>, ty: &crate::types::DataType) -> Option<Arc<Collation>> {
    use crate::types::DataType as T;
    let mut elem = ty;
    while let T::Array(e) = elem {
        elem = e;
    }
    if matches!(elem, T::Bpchar(_)) {
        return Some(c.blank_trimmed());
    }
    (!c.bytewise() || !c.deterministic).then_some(c)
}

/// `made`: by made default classes too.
fn for_type_at(cat: &crate::catalog::Catalog, ty: &crate::types::DataType, depth: usize, made: bool) -> Option<Arc<Collation>> {
    if made && let Some(f) = cat.type_made_order(ty) {
        return Collation::of_class(f);
    }
    for_inside(cat, ty, depth, made)
}

/// `for_type_at`, but for a made class of the type itself.
fn for_inside(cat: &crate::catalog::Catalog, ty: &crate::types::DataType, depth: usize, made: bool) -> Option<Arc<Collation>> {
    use crate::types::DataType as T;
    if depth > 32 {
        return None;
    }
    match ty {
        T::Enum(oid, ..) => cat.enums.get(oid).map(|e| e.order().clone()),
        T::Row(rt) => {
            let fields = rt
                .fields
                .iter()
                .enumerate()
                .map(|(i, (_, fty))| {
                    if fty.collatable() {
                        let name = field_collation(cat, rt, i);
                        if made && let Some(c) = by_varchar_class(cat, name.as_deref(), fty) {
                            return Some(c);
                        }
                        for_strings(by_name(cat, name.as_deref().unwrap_or("default"))?, fty)
                    } else {
                        for_type_at(cat, fty, depth + 1, made)
                    }
                })
                .collect();
            Collation::record(fields)
        }
        T::Array(e) if e.collatable() => by_varchar_class(cat, None, ty).filter(|_| made).or_else(|| for_strings(default_for(cat), ty)),
        T::Array(e) => {
            let c = for_type_at(cat, e, depth + 1, made)?;
            Some(if crate::catalog::partition::comparator_fn(&c).is_some() { c.of_elements() } else { c })
        }
        T::Range(r) | T::Multirange(r) if r.subtype.collatable() => r.coll_in(cat),
        T::Range(r) | T::Multirange(r) => for_type_at(cat, &r.subtype, depth + 1, false),
        _ => None,
    }
}

/// The collation field `i` of a composite type is declared with (its attcollation when not
/// the default): a CREATE TYPE's COLLATE, a table's column's, an anonymous row's
/// `RowType::colls`.
pub fn field_collation(cat: &crate::catalog::Catalog, rt: &crate::types::RowType, i: usize) -> Option<String> {
    if rt.oid == 0 {
        return rt.colls.get(i).cloned().flatten().map(|c| c.to_string());
    }
    let field = &rt.fields.get(i)?.0;
    if let Some(c) = cat.composites.get(&rt.oid) {
        // (Without a COLLATE, the domain's it is declared as.)
        return c.collations.get(field).cloned().or_else(|| {
            let mut d = cat.domains.get(cat.composite_domains.get(&rt.oid)?.get(field)?)?;
            for _ in 0..32 {
                if d.collation.is_some() {
                    return d.collation.clone();
                }
                d = cat.domains.get(&d.base_domain?)?;
            }
            None
        });
    }
    let (rel, false) = *cat.tables.ix().rowtypes.get(&rt.oid)? else {
        return None;
    };
    let t = cat.tables.get(&rel)?;
    t.live_columns().find(|(_, c)| &c.name == field)?.1.collation.clone()
}

/// Equality of two values under a collation.
pub fn eq_values(c: &Collation, a: &Value, b: &Value) -> bool {
    if let Some(o) = crate::catalog::partition::comparator_cmp(c, a, b) {
        return o == Ordering::Equal;
    }
    match (a, b) {
        (Value::Text(x), Value::Text(y)) => c.eq(x, y),
        // (record_eq: NULL fields equal each other.)
        (Value::Record(x), Value::Record(y)) if let Some(f) = &c.fields => {
            x.len() == y.len()
                && x.iter().zip(y.iter()).enumerate().all(|(i, (p, q))| match (p.is_null(), q.is_null()) {
                    (true, true) => true,
                    (false, false) => match f.get(i).and_then(Option::as_ref) {
                        Some(fc) => eq_values(fc, p, q),
                        None => p.cmp_total(q) == Ordering::Equal,
                    },
                    _ => false,
                })
        }
        (Value::Range(_), Value::Range(_)) | (Value::Multirange(_), Value::Multirange(_)) => {
            cmp_values(c, a, b) == Ordering::Equal
        }
        (Value::Array(x), Value::Array(y)) => {
            x.items.len() == y.items.len()
                && x.dims == y.dims
                && x.items.iter().zip(y.items.iter()).all(|(p, q)| match (p.is_null(), q.is_null()) {
                    (true, true) => true,
                    (false, false) => eq_values(c.element(), p, q),
                    _ => false,
                })
        }
        _ => a.cmp_total(b) == Ordering::Equal,
    }
}

/// A value with its strings replaced by keys equal under a nondeterministic collation (for
/// hashing and grouping).
pub fn key_value(c: &Collation, v: &Value) -> Value {
    if c.deterministic {
        return v.clone();
    }
    match v {
        Value::Text(s) => Value::bytea(c.key(s)),
        Value::Record(r) => match &c.fields {
            Some(f) => Value::Record(Arc::new(
                r.iter()
                    .enumerate()
                    .map(|(i, x)| match f.get(i).and_then(Option::as_ref) {
                        Some(fc) => key_value(fc, x),
                        None => x.clone(),
                    })
                    .collect(),
            )),
            None => v.clone(),
        },
        Value::Array(a) => {
            let mut a = (**a).clone();
            for x in a.items.iter_mut() {
                *x = key_value(c, x);
            }
            Value::Array(Arc::new(a))
        }
        Value::Range(r) => Value::Range(Arc::new(key_range(c, r))),
        Value::Multirange(m) => Value::Multirange(Arc::new(m.iter().map(|r| key_range(c, r)).collect())),
        v => v.clone(),
    }
}

fn key_range(c: &Collation, r: &crate::types::range::Range) -> crate::types::range::Range {
    crate::types::range::Range {
        lower: r.lower.as_ref().map(|v| key_value(c, v)),
        upper: r.upper.as_ref().map(|v| key_value(c, v)),
        ..r.clone()
    }
}

/// `get_collation_actual_version`.
pub fn actual_version(provider: char, locale: &str) -> Result<Option<String>> {
    Ok(match provider {
        'b' => match builtin_canonical(locale) {
            Some(_) => Some("1".into()),
            None => {
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("invalid locale name \"{locale}\" for builtin provider"),
                ));
            }
        },
        'i' => Some(icu::version(locale)?),
        // musl reports no version.
        _ => None,
    })
}

/// Functions whose behavior depends on their input collation beyond those the binder already
/// checks for one (comparisons, case mapping, LIKE, regular expressions).
pub fn sensitive(def: &crate::sql::func::FuncDef) -> bool {
    matches!(
        def.name,
        "hashtext"
            | "hashtextextended"
            | "hashbpchar"
            | "hashbpcharextended"
            | "hash_array"
            | "hash_array_extended"
            | "string_to_array"
            | "string_to_table"
            | "array_sort"
            | "array_position"
            | "array_positions"
            | "array_remove"
            | "array_replace"
            | "arraycontains"
            | "arraycontained"
            | "arrayoverlap"
    ) || (matches!(def.name, "@>" | "<@" | "&&")
        && matches!(def.args.first(), Some(crate::types::DataType::AnyArray)))
}

/// `def` running under the collation named `name` (an input collation the binder derived),
/// when that behaves differently from the database default; C-like collations take the
/// ASCII variant `c_def`.
pub fn apply(
    def: &Arc<crate::sql::func::FuncDef>,
    name: &str,
    cat: &crate::catalog::Catalog,
    c_def: Option<&crate::sql::func::FuncDef>,
) -> Option<Arc<crate::sql::func::FuncDef>> {
    if matches!(name, "C" | "POSIX" | "ucs_basic") {
        return None;
    }
    let coll = by_name(cat, name)?;
    if coll.ctype_is_c() && coll.bytewise() && coll.deterministic {
        return c_def.map(|d| Arc::new(d.clone()));
    }
    // (A call without a collation runs under the database default, `default()`.)
    if name == "default" && coll.bytewise() {
        return None;
    }
    Some(Arc::new(crate::sql::func::FuncDef {
        coll: Some(coll),
        ..(**def).clone()
    }))
}

impl Collation {
    /// `text_position_next_internal` under a nondeterministic collation: from byte `start`,
    /// the first position where a nonempty substring of `hay` equals `needle`, and that
    /// substring's length (the longest such when `greedy`).
    pub fn find(&self, hay: &str, needle: &str, start: usize, greedy: bool) -> Option<(usize, usize)> {
        let mut h = start;
        while h < hay.len() {
            if !greedy
                && hay.len() - h >= needle.len()
                && hay.is_char_boundary(h + needle.len())
                && self.strcoll(&hay[h..h + needle.len()], needle) == Ordering::Equal
            {
                return Some((h, needle.len()));
            }
            let mut found = None;
            for (off, ch) in hay[h..].char_indices() {
                let end = h + off + ch.len_utf8();
                if self.strcoll(&hay[h..end], needle) == Ordering::Equal {
                    found = Some((h, end - h));
                    if !greedy {
                        break;
                    }
                }
            }
            if found.is_some() {
                return found;
            }
            h += hay[h..].chars().next().map_or(1, |c| c.len_utf8());
        }
        None
    }

    /// The pieces of `s` between matches of `sep` (greedy), for split_part and
    /// string_to_array.
    pub fn split<'a>(&self, s: &'a str, sep: &str) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut from = 0;
        while let Some((at, len)) = self.find(s, sep, from, true) {
            out.push(&s[from..at]);
            from = at + len;
        }
        out.push(&s[from..]);
        out
    }
}

/// The error substring searches give under a nondeterministic collation they can't run with.
pub fn nondeterministic_search_error() -> Error {
    Error::new(
        code::FEATURE_NOT_SUPPORTED,
        "nondeterministic collations are not supported for substring searches",
    )
}

/// Whether a (possibly schema-qualified) collation name resolves.
pub fn exists(cat: &crate::catalog::Catalog, names: &[String]) -> bool {
    match names {
        [name] => static_by_name(name).is_some() || cat.collations.values().any(|d| d.name == *name),
        [_, ..] => resolve(cat, &SearchPath::engine([]), names).is_ok_and(|d| d.is_some()),
        [] => false,
    }
}

/// `get_collation_oid`: a (possibly schema-qualified) collation name through the search path.
pub fn resolve(
    cat: &crate::catalog::Catalog,
    search_path: &SearchPath,
    names: &[String],
) -> Result<Option<CollationDef>> {
    crate::catalog::seal::by_name("collation", names.last().map_or("", String::as_str));
    let in_schema = |ns: u32, name: &str| -> Option<CollationDef> {
        if ns == crate::catalog::PG_CATALOG_OID
            && let Some(d) = static_by_name(name)
        {
            return Some(d.clone());
        }
        cat.collations
            .values()
            .find(|d| d.namespace == ns && d.name == name)
            .map(|d| (**d).clone())
    };
    let (schema, name) = match names {
        [name] => (None, name),
        [.., schema, name] => (Some(schema.as_str()), name),
        [] => return Ok(None),
    };
    Ok(search_path.schemas_for(cat, schema)?.into_iter().find_map(|ns| in_schema(ns, name)))
}

/// The "does not exist" error of a collation name.
pub fn no_such_collation(names: &[String]) -> Error {
    Error::new(
        code::UNDEFINED_OBJECT,
        format!(
            "collation \"{}\" for encoding \"{}\" does not exist",
            names.join("."),
            crate::types::mbconv::server::name(database_encoding())
        ),
    )
}

/// Per column of `cols`, the key of `t` that a foreign key on index `ix` (`depend::fk_index`) references, what finds its values equal where those can be so and
/// differ in bytes: the function of a made operator class of the key's index, a nondeterministic collation, or the type's
/// own comparison (bpchar inside another type, a made default class of a field's or an element's type). None: all go by bytes.
pub fn key_equality(cat: &crate::catalog::Catalog, t: &crate::catalog::Table, cols: &[usize], ix: impl FnOnce() -> Option<u32>) -> Option<Vec<Option<Arc<Collation>>>> {
    let own = |c: &usize| t.columns.get(*c).is_some_and(|c| c.ty.own_order());
    if cat.opclasses.is_empty() && cat.collations.values().all(|d| d.deterministic) && !cols.iter().any(own) {
        return None;
    }
    // (An index by a class of PostgreSQL's, also one made before its type had a default class, goes by that one's `=`.)
    let ix = match cat.opclasses.is_empty() {
        true => None,
        false => ix().and_then(|ix| cat.indexes.get(&ix)),
    };
    let equality = |i: usize| {
        let c = t.columns.get(i)?;
        let of = |k: &&crate::catalog::IndexColumn| matches!(k.key, crate::catalog::IndexKey::Column(x) if x == i);
        if let Some(f) = ix.and_then(|ix| ix.columns.iter().find(of)).and_then(|k| cat.index_made_order(k, &c.ty)) {
            return Collation::of_class(f);
        }
        let k = match c.ty.collatable() {
            true if !c.ty.own_order() => by_name(cat, c.collation.as_deref()?),
            true => for_strings(by_name(cat, c.collation.as_deref().unwrap_or("default"))?, &c.ty),
            false => for_operator(cat, &c.ty),
        };
        k.filter(|k| !k.deterministic)
    };
    let v: Vec<_> = cols.iter().map(|c| equality(*c)).collect();
    v.iter().any(Option::is_some).then_some(v)
}

/// Whether index key format 5 changed how a key of type `ty` is encoded: jsonb, an enum, an
/// array (its dimensions), and what holds one, bpchar values, a range of strings, or a field
/// under its domain's collation.
pub fn rekeyed(cat: &crate::catalog::Catalog, ty: &crate::types::DataType) -> bool {
    use crate::types::DataType as T;
    fn inside(cat: &crate::catalog::Catalog, ty: &T, depth: usize) -> bool {
        if depth > 32 {
            return false;
        }
        match ty {
            T::Jsonb | T::Enum(..) | T::Bpchar(_) | T::Array(_) | T::OidVector | T::Int2Vector => true,
            T::Range(r) | T::Multirange(r) => r.subtype.collatable() || inside(cat, &r.subtype, depth + 1),
            T::Row(rt) => {
                cat.composite_domains
                    .get(&rt.oid)
                    .is_some_and(|m| m.values().any(|d| cat.domains.get(d).is_some_and(|d| d.collation.is_some() || d.base_domain.is_some())))
                    || rt.fields.iter().any(|(_, t)| inside(cat, t, depth + 1))
            }
            _ => false,
        }
    }
    match ty {
        T::Bpchar(_) => false,
        T::Range(r) | T::Multirange(r) if !matches!(r.subtype, T::Bpchar(_)) => inside(cat, &r.subtype, 0),
        ty => inside(cat, ty, 0),
    }
}

/// Per key column of an index, the nondeterministic collation its uniqueness follows (its
/// COLLATE, or the column's); empty when none has one.
pub fn index_nondet(
    cat: &crate::catalog::Catalog,
    t: &crate::catalog::Table,
    ix: &crate::catalog::Index,
) -> Vec<Option<Arc<Collation>>> {
    let trims = |i: &crate::catalog::IndexColumn| match i.key {
        crate::catalog::IndexKey::Column(i) => t.columns.get(i).is_some_and(|c| c.ty.own_order()),
        crate::catalog::IndexKey::Expr(_) => false,
    };
    if cat.collations.values().all(|d| d.deterministic) && !ix.columns.iter().any(trims) {
        return Vec::new();
    }
    let v: Vec<Option<Arc<Collation>>> = ix
        .columns
        .iter()
        .map(|c| {
            // (A composite column: its fields' collations; bpchar inside another type.)
            if let crate::catalog::IndexKey::Column(i) = c.key
                && let Some(col) = t.columns.get(i)
                && !col.ty.collatable()
                && col.ty.own_order()
            {
                return for_type(cat, &col.ty).filter(|k| !k.deterministic);
            }
            let name = c.collation.clone().or_else(|| match c.key {
                crate::catalog::IndexKey::Column(i) => {
                    t.columns.get(i).and_then(|col| col.collation.clone())
                }
                crate::catalog::IndexKey::Expr(_) => None,
            })?;
            by_name(cat, &name).filter(|k| !k.deterministic)
        })
        .collect();
    if v.iter().any(Option::is_some) { v } else { Vec::new() }
}

/// Whether two key tuples are equal under per-column collations (NULLs equal only when
/// `nulls_equal`).
pub fn keys_equal(a: &[Value], b: &[Value], colls: &[Option<Arc<Collation>>], nulls_equal: bool) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).enumerate().all(|(i, (x, y))| match (x.is_null(), y.is_null()) {
            (true, true) => nulls_equal,
            (false, false) => match colls.get(i).and_then(Option::as_ref) {
                Some(c) => eq_values(c, x, y),
                None => x.cmp_total(y) == Ordering::Equal,
            },
            _ => false,
        })
}
