//! What stays where it is (docs/permissions.md, "Guardrails"): the policy's entries that name
//! projects or single resources, as a request that moves something meets them. Taking a thing out
//! of what an entry names loosens it, so only the operator's own token does it. rolld's gate asks
//! first and puts them on the request; the product asks again inside the write that moves it, so
//! two requests at once can't slip a thing out between them.

use crate::scope::{Resource, Resources, Rule, Selector, Target};
use std::sync::Arc;

/// One entry that names projects or resources: its index in the policy's `never`, what it names
/// (every action and environment of it), and the entry in words.
#[derive(Clone, Debug)]
pub struct FixedBy {
    pub index: usize,
    pub rule: Rule,
    pub text: String,
}

impl FixedBy {
    /// Why `what` isn't moved.
    pub fn refusal(&self, what: &str) -> String {
        format!("this takes {what} out of what roll's policy protects (guardrail never[{}], {}): only the operator's own token (ROLL_ADMIN_TOKEN) does that", self.index, self.text)
    }
}

/// The entries that hold a request's moves; none for the operator's own token.
#[derive(Clone, Debug, Default)]
pub struct Fixed(Arc<Vec<FixedBy>>);

impl Fixed {
    pub fn new(entries: Vec<FixedBy>) -> Fixed {
        Fixed(Arc::new(entries))
    }

    /// What the gate put on the request.
    pub fn on(ext: &axum::http::Extensions) -> Fixed {
        ext.get::<Fixed>().cloned().unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The first entry about a thing as it is (`was`) that wouldn't be about it any more (`is`).
    pub fn frees(&self, was: &Resource, is: &Resource) -> Option<&FixedBy> {
        let about = |s: &FixedBy, r: &Resource| s.rule.matches(&Target::One(r.clone()));
        self.0.iter().find(|s| about(s, was) && !about(s, is))
    }

    /// [`Fixed::frees`] for a thing that goes from some projects to others.
    pub fn out_of(&self, product: &str, id: &str, was: &[String], is: &[String]) -> Option<&FixedBy> {
        let of = |projects: &[String]| Resource { also_in: projects.to_vec(), ..Resource::new(product, id) };
        self.frees(&of(was), &of(is))
    }

    /// The ids its entries about `product` name one by one.
    pub fn ids<'a>(&'a self, product: &'a str) -> impl Iterator<Item = &'a str> {
        let named = self.0.iter().filter(move |s| s.rule.product == "*" || s.rule.product == product).filter_map(|s| if let Resources::Some(named) = &s.rule.resources { Some(named) } else { None });
        named.flatten().filter_map(|s| if let Selector::Id { id, .. } = s { Some(id.as_str()) } else { None })
    }
}
