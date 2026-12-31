//! A password that a request has to hash or check (a token for a user and their password, a new password) waits for its turn among
//! those that the node checks for strangers. Each hash has a turn of its own: a request that changes many users lets others in between.

use crate::Cluster;
use crate::error::{EsError, EsResult};
use std::any::Any;
use std::future::Future;
use std::pin::Pin;

/// Kept until it's dropped, or the seconds after which to ask again: too many wait.
pub type Turn = Result<Box<dyn Any + Send>, u64>;

/// The node's line of passwords, for one cluster. (Without one, nobody waits.)
pub trait Turns: Send + Sync {
    fn turn(&self) -> Pin<Box<dyn Future<Output = Turn> + Send + '_>>;
}

/// Runs `f`, which hashes one password, once it's its turn, with this thread's other work handed to another.
async fn in_turn<T>(cluster: &Cluster, f: impl FnOnce() -> T) -> EsResult<T> {
    let _turn = match cluster.xpack.password_turns.get() {
        Some(t) => Some(t.turn().await.map_err(|s| EsError::too_many_requests("too many passwords are being checked, try again later").with_header("Retry-After", s.to_string()))?),
        None => None,
    };
    Ok(if crate::rest::can_block_in_place() { tokio::task::block_in_place(f) } else { f() })
}

pub(crate) async fn hash_password(cluster: &Cluster, password: &str) -> EsResult<String> {
    in_turn(cluster, || super::hash_password(password)).await
}

/// Whether `password` is the one `stored` was made from, whichever format that has.
pub(crate) async fn matches(cluster: &Cluster, password: &str, stored: &str) -> EsResult<bool> {
    in_turn(cluster, || super::opensearch::verify_hash(password, stored)).await
}

/// [`super::users::authenticate_password`]. A password that was right before isn't hashed, and doesn't wait.
pub(crate) async fn authenticate_password(cluster: &Cluster, user: &str, password: &str) -> EsResult<Option<super::Principal>> {
    let check = || super::users::authenticate_password(cluster, user, password);
    match super::users::stored_password(cluster, user) {
        Some(h) if !super::users::is_verified(cluster, user, password, &h) => in_turn(cluster, check).await,
        _ => Ok(check()),
    }
}
