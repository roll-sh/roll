//! Where the values of a domain are stored.

use super::{Catalog, Domain, Table};
use crate::error::{Error, Result, code};
use std::sync::Arc;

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
