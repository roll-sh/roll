//! What a client said of itself, as roll writes it down: in logs and audit records, which keep nothing of any length a client chose.

/// A request's method: an unusual one is `other`.
pub fn method_name(method: &str) -> &'static str {
    const USUAL: [&str; 10] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE", "LIST"];
    USUAL.into_iter().find(|m| *m == method).unwrap_or("other")
}
