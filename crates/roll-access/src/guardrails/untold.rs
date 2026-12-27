//! Guardrails limited to what roll can't tell (docs/permissions.md, "Guardrails"): an environment or
//! a folder of a product whose requests say none, or one preview by its own name. A new one is
//! refused; one saved before holds whatever it might be about, and says so.

use super::Never;
use crate::catalog::{self, EnvFrom, Row};
use roll_auth::scope::{PREVIEW, Rule, env_covers, names_one_preview};
use std::borrow::Cow;
use std::sync::LazyLock;

/// The products whose requests say which environment they're about, and which folder: read off the
/// catalogue, so a new route changes it by itself.
struct Told {
    environments: Vec<&'static str>,
    folders: Vec<&'static str>,
}

static TOLD: LazyLock<Told> = LazyLock::new(|| {
    let those = |says: fn(&Row) -> bool| {
        let mut products: Vec<&'static str> = catalog::rows().iter().filter(|r| says(r)).map(|r| r.product).collect();
        products.sort_unstable();
        products.dedup();
        products
    };
    Told { environments: those(|r| !matches!(r.env, EnvFrom::None)), folders: those(|r| r.path_query.is_some() || r.path_body.is_some()) }
});

/// An entry's `rule` as it holds requests about `product`: where they don't say what it's limited to,
/// any of them may be about it, so it holds as if it weren't limited. What can't be told is refused.
pub(super) fn held<'a>(rule: &'a Rule, product: &str) -> Cow<'a, Rule> {
    let (environments, paths) = (rule.environments.is_some() && !TOLD.environments.contains(&product), rule.paths.is_some() && !TOLD.folders.contains(&product));
    let previews = names_previews(rule.environments.as_deref());
    if !environments && !paths && !previews {
        return Cow::Borrowed(rule);
    }
    let mut r = rule.clone();
    if environments {
        r.environments = None;
    } else if previews {
        r.environments.get_or_insert_default().push(PREVIEW.into());
    }
    if paths {
        r.paths = None;
    }
    Cow::Owned(r)
}

/// Whether a preview is named by its own name and nothing else there covers previews: a request says
/// only that it's about one.
fn names_previews(environments: Option<&[String]>) -> bool {
    environments.is_some_and(|l| l.iter().any(|e| names_one_preview(e)) && !l.iter().any(|e| env_covers(e, PREVIEW)))
}

/// "apps, previews and secrets".
fn listed(names: &[&str]) -> String {
    match names {
        [first @ .., last] if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        names => names.concat(),
    }
}

impl Never {
    /// What it's limited to that requests about its product don't say (`environment` or `folder`),
    /// and the products whose requests do.
    fn untold(&self) -> Option<(&'static str, String)> {
        let not_in = |told: &[&'static str]| !told.contains(&self.product.as_str());
        if self.environments.is_some() && not_in(&TOLD.environments) {
            return Some(("environment", listed(&TOLD.environments)));
        }
        (self.paths.is_some() && not_in(&TOLD.folders)).then(|| ("folder", listed(&TOLD.folders)))
    }

    /// Why one like it isn't saved.
    pub(crate) fn untold_problem(&self, at: &str) -> Option<String> {
        let (what, told) = self.untold()?;
        let field = if what == "folder" { "paths" } else { "environments" };
        Some(if self.product == "*" {
            format!("{at}: roll can tell the {what} only in {told}: write one entry for each product, with {field} only on {told}, and name the project or the resources on the others")
        } else {
            format!("{at}: roll can't tell the {what} of anything in {} (only in {told}): leave {field} out and name the project or the resources instead", self.product)
        })
    }

    /// What it holds beyond what it says, in words for whoever it refuses.
    pub fn holds_more(&self) -> Option<String> {
        let untold = self.untold().map(|(what, told)| {
            if self.product == "*" {
                format!("roll can tell the {what} only in {told}, so everywhere else this guardrail holds whatever the {what}")
            } else {
                format!("roll can't tell the {what} of anything in {}, so this guardrail holds whatever the {what}: whoever keeps roll's policy can name the project or the resources instead", self.product)
            }
        });
        let previews = (names_previews(self.environments.as_deref()) && (self.product == "*" || TOLD.environments.contains(&self.product.as_str())))
            .then(|| format!("roll knows every preview's environment as {PREVIEW}, so this guardrail holds in every preview"));
        let more: Vec<String> = untold.into_iter().chain(previews).collect();
        (!more.is_empty()).then(|| more.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which products' requests say their environment or folder. One gained here changes where the
    /// policy page offers an environment (`hasEnvironments` in apps/dashboard/src/lib/access-api.ts)
    /// and what docs/permissions.md, "Guardrails", names.
    #[test]
    fn only_these_products_say_where_a_request_is() {
        assert_eq!((listed(&TOLD.environments), listed(&TOLD.folders)), ("apps, previews and secrets".to_string(), "secrets".to_string()));
    }
}
