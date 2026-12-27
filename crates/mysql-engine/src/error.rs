//! Other crates' errors as a client sees them.

use mysql_types::Error;

pub fn from_store(e: kv_store::Error) -> Error {
    use kv_store::Error as E;
    match e {
        E::LockWaitTimeout => Error::new(1205, e.to_string()),
        E::Deadlock => Error::new(1213, e.to_string()),
        E::NoWait => Error::new(3572, e.to_string()),
        E::TooManyLocks => Error::new(1206, e.to_string()),
        E::NoMemory(full) => crate::kept::no_memory(full),
        E::TooLarge(_) => Error::new(1197, e.to_string()),
        E::NoRoom => Error::new(1021, e.to_string()),
        // The transaction was idle for too long.
        E::Ended(_) => Error::new(4031, "The client was disconnected by the server because of inactivity. See wait_timeout and interactive_timeout for configuring this behavior."),
        E::Finished => Error::new(1105, e.to_string()),
        E::Busy(_) => Error::new(1205, e.to_string()),
        // Of a COMMIT nobody knows here whether it was stored: never say that it failed.
        E::Gone(_) | E::Log(_) => Error::new(1053, "Server shutdown in progress: the database is moving, and what was just being committed may or may not be stored"),
        // What storage says names objects and hosts: that's for our log, not for a client.
        E::Storage(e) => {
            tracing::warn!(error = for_the_log(&e), "mysql: a statement ends with 1030: storage failed under it");
            Error::new(1030, "Got error 168 - 'Unknown (generic) error from engine' from storage engine")
        }
    }
}

/// Why storage failed, without anything of a row or a key, and without a credential.
fn for_the_log(e: &anyhow::Error) -> String {
    let mut out = String::new();
    for cause in e.chain() {
        let mut said = match cause.downcast_ref::<serde_json::Error>() {
            // It quotes what it can't read, in a damaged manifest a table's first key, say.
            Some(j) => format!("JSON that can't be read ({:?}, line {}, column {})", j.classify(), j.line(), j.column()),
            None => cause.to_string(),
        };
        // `object_store` has storage's whole answer in its error, and S3 repeats a token there that it refuses.
        if let Some((before, answer)) = said.split_once("Server returned ") {
            let status = answer.split_once("status code: ").map_or("an error", |(_, s)| s.split(':').next().unwrap_or_default());
            let code = answer.split_once("<Code>").and_then(|(_, c)| c.split_once("</Code>")).map_or("", |(c, _)| c);
            said = format!("{before}storage answered {status} {code}").trim_end().into();
        }
        // (Most of what has a cause says that one too.)
        if !out.contains(&said) {
            out += if out.is_empty() { "" } else { ": " };
            out += &said;
        }
    }
    out
}

pub fn from_parser(e: mysql_parser::ParseError) -> Error {
    Error::new(e.code, e.message)
}

/// The same for a client's own text: two errors name a function with the current database, which the
/// parser doesn't know.
pub fn from_parser_in(e: mysql_parser::ParseError, database: Option<&str>) -> Error {
    let mut e = from_parser(e);
    if let (1320 | 1630, Some(d), Some(at)) = (e.code, database, e.message.find("FUNCTION ")) {
        let at = at + "FUNCTION ".len();
        let name = e.message[at..].split(' ').next().unwrap_or_default();
        if !name.contains('.') {
            e.message.insert_str(at, &format!("{d}."));
        }
    }
    e
}

#[cfg(test)]
mod tests {
    use super::for_the_log;
    use anyhow::Context;

    #[test]
    fn roll_s_log_has_no_keys_and_no_credentials() {
        #[derive(Debug, serde::Deserialize)]
        struct Table {
            #[allow(dead_code)]
            rows: u64,
        }
        let quoted = serde_json::from_str::<Table>(r#"{"rows": "a customer's key"}"#).unwrap_err();
        assert!(quoted.to_string().contains("a customer's key"), "{quoted}");
        let said = for_the_log(&Err::<(), _>(quoted).context("the database's manifest").unwrap_err());
        assert_eq!(said, "the database's manifest: JSON that can't be read (Data, line 1, column 27)");

        // As object_store 0.14 says it, with S3's answer to an old session.
        let s3 = "Generic S3 error: Error performing GET https://s3.eu-central-1.amazonaws.com/bucket/dblog/t/mysql/b/o/table-1 in 12ms - Server returned non-2xx status code: 400 Bad Request: <?xml version=\"1.0\"?><Error><Code>ExpiredToken</Code><Message>The provided token has expired.</Message><Token-0>FwoGZXIvYXdzEJr</Token-0></Error>";
        let said = for_the_log(&anyhow::anyhow!(s3).context("a block of dblog/t/mysql/b/o/table-1"));
        assert_eq!(said, "a block of dblog/t/mysql/b/o/table-1: Generic S3 error: Error performing GET https://s3.eu-central-1.amazonaws.com/bucket/dblog/t/mysql/b/o/table-1 in 12ms - storage answered 400 Bad Request ExpiredToken");
        assert_eq!(for_the_log(&anyhow::anyhow!("Server returned error response: <Error><Code>SlowDown</Code></Error>")), "storage answered an error SlowDown");
        assert_eq!(for_the_log(&anyhow::anyhow!("the object dblog/t/mysql/a/o/table-2 is gone")), "the object dblog/t/mysql/a/o/table-2 is gone");
    }
}
