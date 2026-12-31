//! How much room a JSON text needs once it's decoded.

/// What `json` takes as a `serde_json::Value`, by its bytes alone and never too little (measured, with what an allocator adds): an
/// object has room for eleven fields from its first on; a list doubles, and has its old room beside the new while it does; a string is
/// a piece of its own. What stands inside a string is text.
pub fn takes(json: &[u8]) -> usize {
    let (mut takes, mut at) = (json.len(), 0);
    while at < json.len() {
        match json[at] {
            b'"' => {
                takes += 32;
                at += 1;
                while at < json.len() && json[at] != b'"' {
                    at += 1 + usize::from(json[at] == b'\\');
                }
            }
            b'{' => takes += 700,
            b'[' => takes += 150,
            b',' | b':' => takes += 100,
            _ => {}
        }
        at += 1;
    }
    takes
}

#[cfg(test)]
mod tests {
    use super::takes;

    #[test]
    fn what_stands_in_a_string_is_text() {
        // A long text takes its length, whatever is in it; it ends at the first quote with an even number of backslashes before it.
        for text in ["x", "{[,:", r#"\""#, r#"\\"#, r#"\\\""#, "é"] {
            let long = text.repeat(1000);
            assert_eq!(takes(format!("\"{long}\"").as_bytes()), long.len() + 2 + 32, "{text}");
            assert_eq!(takes(format!("[\"{long}\",{{}}]").as_bytes()), long.len() + 7 + 32 + 150 + 100 + 700, "{text}");
        }
        assert_eq!(takes(br#"{"a":0,"b":[]}"#), 14 + 700 + 2 * 32 + 3 * 100 + 150);
        assert_eq!((takes(b""), takes(b"\""), takes(b"\"\\")), (0, 33, 34));
    }
}
