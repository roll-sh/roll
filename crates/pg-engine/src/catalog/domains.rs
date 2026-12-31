//! Where the values of a domain are stored.

use super::{Catalog, Domain, Table};
use crate::error::{Error, Result, code};
use crate::types::Value;
use std::sync::Arc;

/// Where a type has values of a domain (`Catalog::within`).
pub(crate) enum Within {
    Itself,
    /// In each element of an array.
    Items(Box<Within>),
    /// In these fields of a row.
    Fields(Vec<(usize, Within)>),
    /// In the bounds of a range or a multirange.
    Bounds(Box<Within>),
}

impl Within {
    /// Whether `f` says yes to one of them in `v`.
    pub(crate) fn any(&self, v: &Value, f: &mut impl FnMut(&Value) -> Result<bool>) -> Result<bool> {
        fn bounds(w: &Within, r: &crate::types::range::Range, f: &mut impl FnMut(&Value) -> Result<bool>) -> Result<bool> {
            for b in [&r.lower, &r.upper].into_iter().flatten() {
                if w.any(b, f)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        match (self, v) {
            (Within::Itself, v) => return f(v),
            (Within::Items(w), Value::Array(a)) => {
                for x in &a.items {
                    if w.any(x, f)? {
                        return Ok(true);
                    }
                }
            }
            (Within::Fields(fields), Value::Record(r)) => {
                for (i, w) in fields {
                    if let Some(x) = r.get(*i)
                        && w.any(x, f)?
                    {
                        return Ok(true);
                    }
                }
            }
            (Within::Bounds(w), Value::Range(r)) => return bounds(w, r, f),
            (Within::Bounds(w), Value::Multirange(m)) => {
                for r in m.iter() {
                    if bounds(w, r, f)? {
                        return Ok(true);
                    }
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

impl Catalog {
    /// Every table column declared with the domain or one derived from it: (table, column
    /// index). Arrays of it can't be checked.
    pub(crate) fn columns_of_domain(&self, d: &Domain) -> Result<Vec<(Arc<Table>, usize)>> {
        let mut out = Vec::new();
        let stored = self.views.values().filter(|v| v.materialized).filter_map(|v| self.index_table(v.oid));
        for t in self.tables.values().cloned().chain(stored) {
            for (i, c) in t.columns.iter().enumerate() {
                if c.dropped {
                    continue;
                }
                // A composite, range or array (or a domain over one) with the domain inside
                // can't be checked (get_rels_with_domain's find_composite_type_dependencies).
                let derived = c.domain.and_then(|o| self.domain_type(o));
                let inside = match derived {
                    Some((cd, _)) if self.domain_derives(cd, d.oid) => false,
                    Some((cd, _)) => self.type_has_domain(&cd.base, d.oid, 0),
                    None => self.type_has_domain(&c.ty, d.oid, 0),
                };
                if inside {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!(
                            "cannot alter type \"{}\" because column \"{}.{}\" uses it",
                            d.name, t.name, c.name
                        ),
                    ));
                }
                let Some((cd, array)) = derived else {
                    continue;
                };
                if c.generated.is_some() || !self.domain_derives(cd, d.oid) {
                    continue;
                }
                if array {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!(
                            "cannot alter type \"{}\" because column \"{}.{}\" uses it",
                            d.name, t.name, c.name
                        ),
                    ));
                }
                out.push((t.clone(), i));
            }
        }
        out.sort_by_key(|(t, i)| (t.oid, *i));
        Ok(out)
    }

    /// Where a value of type `ty`, declared as `domain` (or an array of one), has values of domain `of` or one derived from it.
    pub(crate) fn within(&self, ty: &crate::types::DataType, domain: Option<u32>, of: u32, depth: usize) -> Option<Within> {
        use crate::types::DataType as T;
        if depth > 16 {
            return None;
        }
        if let Some((d, array)) = domain.and_then(|o| self.domain_type(o)) {
            let one = match self.domain_derives(d, of) {
                true => Within::Itself,
                false => self.within(&d.base, self.domain_array_base(d), of, depth + 1)?,
            };
            return Some(if array { Within::Items(Box::new(one)) } else { one });
        }
        match ty {
            T::Array(e) => Some(Within::Items(Box::new(self.within(e, None, of, depth + 1)?))),
            T::Range(r) | T::Multirange(r) => Some(Within::Bounds(Box::new(self.within(&r.subtype, r.subtype_domain, of, depth + 1)?))),
            T::Row(r) => {
                let domains = self.row_field_domains(r);
                let field = |i: usize| domains.as_ref().and_then(|d| d.get(i).copied().flatten());
                let fields: Vec<_> = r.fields.iter().enumerate().filter_map(|(i, (_, f))| Some((i, self.within(f, field(i), of, depth + 1)?))).collect();
                (!fields.is_empty()).then_some(Within::Fields(fields))
            }
            _ => None,
        }
    }

    /// Whether type `ty` has a value of domain `of` (or one derived from it) inside: a
    /// composite's field, a range's subtype, an array's element, through domains too.
    fn type_has_domain(&self, ty: &crate::types::DataType, of: u32, depth: usize) -> bool {
        use crate::types::DataType as T;
        if depth > 16 {
            return false;
        }
        let derives = |o: u32| {
            self
                .domain_type(o)
                .is_some_and(|(x, _)| self.domain_derives(x, of))
        };
        let via_domain = |o: u32| {
            self
                .domain_type(o)
                .is_some_and(|(x, _)| self.type_has_domain(&x.base, of, depth + 1))
        };
        match ty {
            T::Array(e) => self.type_has_domain(e, of, depth + 1),
            T::Range(rt) | T::Multirange(rt) => {
                rt.subtype_domain.is_some_and(|o| derives(o) || via_domain(o))
                    || self.type_has_domain(&rt.subtype, of, depth + 1)
            }
            T::Row(rt) if rt.oid != 0 => {
                self
                    .composite_domains
                    .get(&rt.oid)
                    .is_some_and(|m| m.values().any(|&o| derives(o) || via_domain(o)))
                    || rt.fields.iter().any(|(_, f)| self.type_has_domain(f, of, depth + 1))
            }
            _ => false,
        }
    }
}
