//! How many of the stored policies, and of the records they are in, this version can't read, said once in a process: a line for each
//! kind of them, with nothing of what they say nor whose they are. Documents are counted by their text: the same one at ten users is one.

use crate::policy::Policy;
use s3_store::config::kind;
use s3_store::{AccessPointKind, Account, PublicAccessBlock, Store, StoreError, iam};
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use std::sync::{Arc, Once};
use std::time::Duration;

/// Those of a kind that can't be read, and all of them. `None`: they couldn't be looked at.
type Counted = Option<(usize, usize)>;

/// An account's records of `kind` one by one, each with its account, and how many of how many can't be read.
struct Records<T>(Vec<(String, T)>, Counted);

fn records<T: DeserializeOwned>(store: &Store, accounts: &[Account], kind: &str) -> Records<T> {
    let (mut read, mut all) = (Vec::new(), 0);
    for a in accounts {
        let Ok(found) = store.iam_read(|t| t.list::<serde_json::Value>(&a.id, kind)) else { return Records(read, None) };
        all += found.len();
        read.extend(found.into_iter().filter_map(|v| Some((a.id.clone(), serde_json::from_value(v).ok()?))));
    }
    let unreadable = all - read.len();
    Records(read, Some((unreadable, all)))
}

/// Different documents of a kind, and whether all of them were found.
fn documents(found: impl FnOnce(&mut BTreeSet<String>) -> Result<(), StoreError>, reads: impl Fn(&str) -> bool) -> Counted {
    let mut docs = BTreeSet::new();
    found(&mut docs).ok()?;
    Some((docs.iter().filter(|d| !reads(d)).count(), docs.len()))
}

/// Look at every kind by itself: one that can't be read hides no other. (A session's policy is in its token: [`session`].)
fn count(store: &Store) -> Vec<(&'static str, Counted)> {
    let Ok(accounts) = store.accounts() else { return vec![("accounts", None)] };
    let Records(users, user_records) = records::<iam::User>(store, &accounts, iam::kind::USER);
    let Records(groups, group_records) = records::<iam::Group>(store, &accounts, iam::kind::GROUP);
    let Records(managed, managed_records) = records::<iam::ManagedPolicy>(store, &accounts, iam::kind::POLICY);
    let roles: Result<Vec<_>, _> = accounts.iter().map(|a| store.roles_in(&a.id)).collect();
    let roles: Option<Vec<_>> = roles.ok().map(|r| r.into_iter().flatten().collect());
    let each_role = || roles.iter().flatten();
    let with_roles = |c: Counted| roles.as_ref().and(c);
    let identity = documents(
        |docs| {
            docs.extend(users.iter().flat_map(|(_, u)| u.policies.values().cloned()));
            docs.extend(groups.iter().flat_map(|(_, g)| g.policies.values().cloned()));
            docs.extend(managed.iter().filter_map(|(_, p)| p.document().map(str::to_string)));
            docs.extend(each_role().flat_map(|r| r.iam.policies.values().cloned()));
            Ok(())
        },
        crate::identity::reads,
    );
    let boundary = documents(
        |docs| {
            docs.extend(each_role().filter_map(|r| r.policy.clone()));
            let bounds = users.iter().filter_map(|(a, u)| Some((a, u.boundary.as_ref()?))).chain(each_role().filter_map(|r| Some((&r.account, r.iam.boundary.as_ref()?))));
            // (One whose record can't be read is counted with those.)
            docs.extend(bounds.filter_map(|(a, arn)| crate::identity::managed_document(store, a, arn).ok().flatten()));
            Ok(())
        },
        crate::identity::reads,
    );
    let trust = documents(
        |docs| {
            docs.extend(each_role().filter_map(|r| r.iam.trust_policy.clone()));
            Ok(())
        },
        |d| Policy::parse_trust(d.as_bytes(), crate::iam::MAX_TRUST_POLICY_BYTES).is_ok(),
    );
    let points = documents(
        |docs| {
            for a in &accounts {
                for k in [AccessPointKind::Standard, AccessPointKind::ObjectLambda] {
                    docs.extend(store.access_points(&a.id, k, None, None, i64::MAX as usize)?.into_iter().filter_map(|p| p.policy));
                }
            }
            Ok(())
        },
        crate::accesspoint::reads_policy,
    );
    let of_buckets = |kind: &str, reads: &dyn Fn(&str) -> bool| {
        documents(
            |docs| {
                for b in store.buckets()? {
                    docs.extend(store.bucket_settings(&b.id)?.remove(kind));
                }
                Ok(())
            },
            reads,
        )
    };
    vec![
        ("user records", user_records),
        ("group records", group_records),
        ("managed policy records", managed_records),
        ("identity", with_roles(identity)),
        ("boundary", with_roles(boundary)),
        ("trust", with_roles(trust)),
        ("bucket", of_buckets(kind::POLICY, &|d| Policy::load(d.as_bytes()).is_ok())),
        ("access point", points),
        ("public access block", of_buckets(kind::PUBLIC_ACCESS_BLOCK, &|d| serde_json::from_str::<PublicAccessBlock>(d).is_ok())),
    ]
}

/// After a takeover the requests that waited for it come first.
const LATER: Duration = Duration::from_secs(60);

/// Say it, once in the process, if `store` is still open by then.
pub(crate) fn say(store: &Arc<Store>) {
    static SAID: Once = Once::new();
    let store = Arc::downgrade(store);
    tokio::spawn(async move {
        tokio::time::sleep(LATER).await;
        let Some(store) = store.upgrade() else { return };
        let _ = tokio::task::spawn_blocking(move || {
            SAID.call_once(|| {
                for (kind, counted) in count(&store) {
                    match counted {
                        Some((0, all)) => tracing::info!(kind, all, "storage: every stored one of this kind can be read"),
                        Some((unreadable, all)) => tracing::warn!(kind, unreadable, all, "storage: stored ones of this kind can't be read by this version"),
                        None => tracing::warn!(kind, "storage: the stored ones of this kind couldn't be looked at"),
                    }
                }
            });
        })
        .await;
    });
}

/// A session's policy, which is in its token, can't be read: said for the first one.
pub(crate) fn session() {
    static SAID: Once = Once::new();
    SAID.call_once(|| tracing::warn!(kind = "session", "storage: a session's policy can't be read by this version"));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Of each kind one that can be read and one that can't, put in past every check.
    #[tokio::test]
    async fn what_cant_be_read_is_counted_by_kind() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(s3_store::StoreConfig::new(dir.path().join("meta")).manual(), s3_store::test_backend("stored").await).await.unwrap();
        let acct = s.default_account_id();
        let identity = r#"{"Statement":{"Effect":"Allow","Action":"s3:*","Resource":"*"}}"#;
        let (broken, point) = (r#"{"Statement":{"Effect":"Deny","Action":"s3:Frobnicate","Resource":"*"}}"#, r#"{"Statement":{"Effect":"Deny","Action":"s3:DeleteAccessPoint","Resource":"*"}}"#);
        let a = acct.clone();
        s.iam_write(move |t| {
            let policies = [("a", identity), ("b", broken), ("c", point)].map(|(n, d)| (n.to_string(), d.to_string())).into();
            t.put(&a, iam::kind::USER, "alice", &iam::User { name: "alice".into(), policies, ..Default::default() })
        })
        .await
        .unwrap();
        s.create_bucket("doors", Default::default()).await.unwrap();
        s.set_bucket_config("doors", kind::POLICY, "", Some(broken), None).await.unwrap();
        s.set_bucket_config("doors", kind::PUBLIC_ACCESS_BLOCK, "", Some("not one"), None).await.unwrap();
        // A record that isn't one hides nothing else.
        let a = acct.clone();
        s.iam_write(move |t| t.put(&a, iam::kind::USER, "bob", &1)).await.unwrap();
        let said: Vec<_> = count(&s).into_iter().filter(|(_, c)| *c != Some((0, 0))).collect();
        assert_eq!(said, [("user records", Some((1, 2))), ("identity", Some((1, 3))), ("bucket", Some((1, 1))), ("public access block", Some((1, 1)))]);
    }
}
