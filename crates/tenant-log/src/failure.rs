//! What a failure of object storage was, for whoever logs it.

/// Something that is stored, or that another node sent, has a version that this release doesn't know: a newer one wrote it, on
/// a node that is still there or before a deploy was taken back. It isn't damaged, and here nothing can be done about it: it is
/// neither guessed at nor written over (docs/databases/README.md, "What a release may write").
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{what} was written by a newer release: its version is {version}, and this one knows {knows}")]
pub struct Newer {
    pub what: String,
    pub version: u32,
    /// The last one that is known here.
    pub knows: u32,
}

impl Newer {
    /// `version` is `what`'s. (None in what is stored: it is from before there was one, and that is the first.)
    pub fn check(what: impl Into<String>, version: Option<u32>, knows: u32) -> Result<(), Newer> {
        match version.unwrap_or(1) {
            version if version > knows => Err(Newer { what: what.into(), version, knows }),
            _ => Ok(()),
        }
    }
}

/// Whether that is why.
pub fn is_newer(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Newer>() || matches!(c.downcast_ref::<crate::Error>(), Some(crate::Error::Storage(e)) if is_newer(e)))
}

/// Why storage failed, without anything of a row or a key, and without a credential.
pub fn for_the_log(e: &anyhow::Error) -> String {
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

/// Whether what is stored isn't what it was (an object is missing, a manifest can't be read, the log has a gap), and not only that
/// storage didn't answer, that others were quicker each time, or that a newer release wrote it ([`Newer`]). Then trying again doesn't help, and somebody has to look.
pub fn is_damage(e: &anyhow::Error) -> bool {
    !e.chain().any(passes)
}

fn passes(cause: &(dyn std::error::Error + 'static)) -> bool {
    use crate::Error as L;
    use object_store::Error as E;
    match (cause.downcast_ref::<L>(), cause.downcast_ref::<E>()) {
        // (What is in it isn't among an error's causes itself.)
        (Some(L::Storage(e)), _) => !is_damage(e),
        (Some(L::Fenced(_) | L::Unknown(_)), _) => true,
        _ if cause.is::<Newer>() => true,
        (_, Some(e)) => !matches!(e, E::NotFound { .. } | E::AlreadyExists { .. } | E::Precondition { .. } | E::NotModified { .. }),
        _ => cause.is::<pg_storage::Passing>(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn storage_that_is_away_isnt_damage() {
        let away = || object_store::Error::Generic { store: "S3", source: "503 Slow Down".into() };
        assert!(!is_damage(&Err::<(), _>(away()).context("reading a manifest").unwrap_err()));
        assert!(!is_damage(&anyhow::Error::from(crate::Error::Storage(away().into())).context("opening it")), "as the log says it");
        assert!(is_damage(&crate::Error::Storage(anyhow::anyhow!("the log goes from frame 3 to 5")).into()));
        assert!(!is_damage(&crate::passing("sqlite/a is being opened over and over".into()).into()), "as the log says it");
        assert!(!is_damage(&Err::<(), _>(anyhow::Error::from(pg_storage::Passing("a manifest is being written by another request".into()))).context("taking it").unwrap_err()));
        assert!(is_damage(&anyhow::anyhow!("dblog/t/sqlite/a/o/layer-1 is missing")));
        assert!(is_damage(&object_store::Error::NotFound { path: "a".into(), source: "404".into() }.into()));
        assert!(is_damage(&serde_json::from_str::<u8>("{").unwrap_err().into()));
    }

    #[test]
    fn what_a_newer_release_wrote_isnt_damage() {
        let newer = || anyhow::Error::from(Newer::check("the manifest of mysql/a", Some(3), 2).unwrap_err());
        for e in [newer(), newer().context("opening it"), anyhow::Error::from(crate::Error::Storage(newer())).context("as the log says it")] {
            assert!(is_newer(&e) && !is_damage(&e), "{e:#}");
            assert!(for_the_log(&e).contains("the manifest of mysql/a was written by a newer release: its version is 3, and this one knows 2"), "{}", for_the_log(&e));
        }
        assert!([None, Some(1), Some(2)].into_iter().all(|v| Newer::check("it", v, 2).is_ok()));
        assert!(!is_newer(&anyhow::anyhow!("dblog/t/sqlite/a/o/layer-1 is missing")));
        assert!(!is_newer(&object_store::Error::Generic { store: "S3", source: "503 Slow Down".into() }.into()));
    }
}
