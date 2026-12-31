//! Whose a vhost is ([`Broker::whose`](crate::Broker::whose)): what is shared out between customers goes by it.

use std::sync::Arc;

/// Whose a vhost is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whose {
    /// Its customer's: the account that pays for it.
    Account(Arc<str>),
    /// Of whoever runs this server.
    Operators,
    /// It couldn't be found out.
    Unknown,
}
