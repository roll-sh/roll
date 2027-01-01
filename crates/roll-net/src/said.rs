//! What a client said of itself, as roll writes it down: in logs and audit records, which keep nothing of any length a client chose.

/// A request's method: an unusual one is `other`.
pub fn method_name(method: &str) -> &'static str {
    const USUAL: [&str; 10] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE", "LIST"];
    USUAL.into_iter().find(|m| *m == method).unwrap_or("other")
}

/// A request's method for the owner of what it asked, whose clients may have methods of their own (`PROPFIND`): its first 16 characters.
pub fn method_start(method: &str) -> String {
    method.chars().take(16).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_method_is_written_down_in_short() {
        assert_eq!(["GET", "LIST", "get", "PROPFIND"].map(method_name), ["GET", "LIST", "other", "other"]);
        assert_eq!((method_start("PROPFIND"), method_start(&"é".repeat(1000))), ("PROPFIND".into(), "é".repeat(16)));
    }
}
