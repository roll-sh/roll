//! What a storage credential opens (docs/permissions.md, "Guardrails"). The request that hands it out
//! is about the account as a whole, so no entry that names a bucket or a project matches it: the
//! buckets it opens are asked of the guardrails here, each as its own route is. Which routes hand
//! one out is the catalogue's ([`crate::catalog::opens`]).

use crate::catalog::{self, Row};
use crate::guardrails::{Guard, Never};
use crate::{Access, TrustMemo};
use roll_auth::scope::Target;
use serde_json::Value;
use std::sync::Arc;

/// A credential the answer goes without ([`catalog::Opens::leaves_out`]).
pub(crate) struct LeftOut {
    /// The answer's fields that hold it.
    pub fields: &'static [&'static str],
    /// Which entry holds it back, who can change that, and the way on, in words.
    pub why: String,
}

/// Holds `row`'s request when a guardrail keeps something of a bucket its credential opens
/// ([`Guard::hit`]), or when nobody can tell now ([`Guard::unsure`]). An answer that's worth having
/// without the credential goes on without it: what this returns is taken out
/// ([`crate::guardrails::without`]). `account`: the one the request names
/// ([`crate::evaluate::storage_account`]). `person`: as [`crate::evaluate::target`] takes it.
#[must_use]
pub(crate) async fn check(access: &Arc<Access>, guard: &Guard, row: &'static Row, account: Option<&str>, body: Option<&Value>, person: bool) -> Option<LeftOut> {
    let opens = catalog::opens(row, body.unwrap_or(&Value::Null)).filter(|_| guard.touches(row.product))?;
    let Some(buckets) = opens.buckets else {
        let every = Target::Product { product: row.product.into() };
        // An entry names a bucket of another account with that account before it.
        let here = |id: &str| {
            opens.all_accounts
                || match (id.split_once('/'), account) {
                    (Some((of, _)), Some(account)) => of == account,
                    (Some((of, _)), None) => access.default_account.get().is_some_and(|d| d == of),
                    (None, account) => account.is_none(),
                }
        };
        let about_one = || opens.may.iter().find_map(|a| guard.refuses_any(row.product, *a, here));
        let words = |does: &str, index: usize, n: &Never| format!("{}; a rule in roll's policy {does}, and only whoever holds roll's operator token can change that rule (guardrail never[{index}], {})", opens.every, n.text());
        if opens.leaves_out.is_empty() {
            if !opens.may.iter().any(|a| guard.check(&every, *a))
                && let Some((index, n)) = about_one()
            {
                guard.moved(index, words("refuses this one for everyone", index, n));
            }
            return None;
        }
        let (index, n) = opens.may.iter().find_map(|a| guard.entry(guard.refuses(&every, *a)?)).or_else(about_one)?;
        let reason = n.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default();
        return Some(LeftOut { fields: opens.leaves_out, why: words("keeps it out of this answer", index, n) + &reason });
    };
    let (a, g, product, may, account) = (access.clone(), guard.clone(), row.product, opens.may, account.map(str::to_string));
    let asked = tokio::task::spawn_blocking(move || {
        let mut memo = TrustMemo::default();
        for bucket in buckets {
            let id = account.as_ref().map_or_else(|| bucket.clone(), |of| format!("{of}/{bucket}"));
            let on = Target::One(a.resource_with(person, product, "bucket", &id, &mut memo));
            if may.iter().any(|action| g.check(&on, *action)) {
                return;
            }
        }
    })
    .await;
    if asked.is_err() {
        guard.cant_tell();
    }
    None
}
