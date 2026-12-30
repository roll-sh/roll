//! One bucket for each name, for as long as a request runs.
//!
//! Requests name buckets, and everything in the store that takes a name finds the bucket by it
//! ([`crate::store::find_bucket`]). A request keeps to the bucket that it finds first by a name, in its reads and inside its
//! writes: the id is compared each time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;

tokio::task_local! {
    /// The buckets a request found: ids by name.
    static FOUND: RefCell<HashMap<String, String>>;
}

/// Run `f`, a request: each name it uses stays the bucket's that it finds first. Within another request, that one's names hold.
/// A task that `f` spawns isn't followed: [`carried`] is for those.
pub async fn one_bucket_a_name<F: Future>(f: F) -> F::Output {
    carried(f).await
}

/// `f`, to be spawned: the names that this request found so far hold in it.
pub fn carried<F: Future>(f: F) -> impl Future<Output = F::Output> {
    let found = FOUND.try_with(|f| f.borrow().clone()).unwrap_or_default();
    FOUND.scope(RefCell::new(found), f)
}

/// [`one_bucket_a_name`], where `name` is the bucket `id`'s from the start.
pub async fn with_bucket<F: Future>(name: &str, id: &str, f: F) -> F::Output {
    let mut found = FOUND.try_with(|f| f.borrow().clone()).unwrap_or_default();
    found.insert(name.to_string(), id.to_string());
    FOUND.scope(RefCell::new(found), f).await
}

/// Whether `name` is the bucket `id`'s for this request, as it is from now on if nothing was found by it yet.
pub(crate) fn is(name: &str, id: &str) -> bool {
    FOUND
        .try_with(|f| {
            let mut f = f.borrow_mut();
            match f.get(name) {
                Some(first) => first == id,
                None => {
                    f.insert(name.to_string(), id.to_string());
                    true
                }
            }
        })
        .unwrap_or(true)
}

/// This request made the bucket `id`, called `name`: that's the one it means from now on.
pub(crate) fn made(name: &str, id: &str) {
    let _ = FOUND.try_with(|f| f.borrow_mut().insert(name.to_string(), id.to_string()));
}

/// The id of the bucket that `name` is for this request, if it found one by it.
pub fn found(name: &str) -> Option<String> {
    FOUND.try_with(|f| f.borrow().get(name).cloned()).ok().flatten()
}
