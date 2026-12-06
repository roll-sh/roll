//! Finding a key across projects (docs/secrets.md, "Finding a key"): every project, environment
//! and folder that holds it, among those the caller may read. Names, versions and whether it's
//! linked; never a value. For rotating an organisation-wide key: "where is STRIPE_KEY?".

use code_sql::params;
use crate::access::{Action, Caller, Scope};
use crate::{Error, Result, Secrets, names};
use serde::Serialize;

/// The most places one search answers.
const FOUND_MAX: usize = 500;
/// Rows read a page at a time, and at most this many in all.
const PAGE: i64 = 5000;
const SCANNED_MAX: i64 = 100_000;
/// Projects named in one query: a person's projects, a few hundred at a time.
const PROJECTS_PER_QUERY: usize = 200;
/// Searches one caller may make in a minute, across every node (`read_counts`, as value reads).
pub(crate) const FINDS_PER_MINUTE: i64 = 30;

/// Where a key is set (`GET /v1/secrets/search`).
#[derive(Debug, Serialize)]
pub struct Found {
    /// By project, environment, folder and key.
    pub places: Vec<Place>,
    /// There are more than these: the first [`FOUND_MAX`] places, or what the first
    /// [`SCANNED_MAX`] rows held. Narrow the key (a longer prefix, or the exact key) for the rest.
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct Place {
    pub project: String,
    pub project_name: String,
    pub environment: String,
    pub path: String,
    pub key: String,
    pub version: i64,
    pub updated_at: i64,
    pub linked: bool,
}

/// The first key after every key starting with `prefix` (keys are `[A-Za-z0-9_]`, compared byte by
/// byte on both databases: Postgres's text columns are `COLLATE "C"`), so a prefix is a range on the
/// `secrets_key` index, case-sensitive as keys are.
fn after_prefix(prefix: &str) -> String {
    let mut b = prefix.as_bytes().to_vec();
    if let Some(last) = b.last_mut() {
        *last += 1;
    }
    String::from_utf8(b).expect("an ASCII key plus one is ASCII")
}

impl Secrets {
    /// Where `key` is set (`PREFIX*` for every key starting with `PREFIX`, case-sensitive as keys
    /// are). Personal values aren't places: only shared ones. Only the projects the caller's grant
    /// names are read, and each row is asked again key by key (a token limited to some keys finds
    /// those). Counted against the caller's [`FINDS_PER_MINUTE`].
    pub fn find(&self, key: &str, caller: &Caller) -> Result<Found> {
        let (exact, prefix) = match key.strip_suffix('*') {
            Some(p) => (None, Some(p)),
            None => (Some(key), None),
        };
        let probe = exact.or(prefix).unwrap_or_default();
        if probe.is_empty() || (exact.is_some() && names::key(probe).is_err()) || !probe.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(Error::BadRequest("key is a key's name, or the start of one followed by *".into()));
        }
        self.find_quota(caller)?;
        let mut found = Found { places: vec![], truncated: false };
        // The projects its grant names (a token's one, a person's memberships), before any row is
        // read: other tenants' rows are never scanned, nor crowd its own out of the window.
        let projects: Option<Vec<String>> = caller.grants.projects().map(|p| p.into_iter().collect());
        let chunks: Vec<Option<&[String]>> = match &projects {
            Some(p) => p.chunks(PROJECTS_PER_QUERY).map(Some).collect(),
            None => vec![None],
        };
        // An exact key is the range [key, key]; a prefix, [prefix, after_prefix).
        let (lo, hi, upper) = match exact {
            Some(k) => (k.to_string(), k.to_string(), "<="),
            None => (probe.to_string(), after_prefix(probe), "<"),
        };
        let live = crate::deleted::live("s.project_id");
        type Row = (String, String, i64, String, String, i64, i64, Option<String>, String);
        let mut rows_of: Vec<(i64, Place)> = vec![];
        let mut names_of = std::collections::HashMap::new();
        let mut scanned = 0;
        'chunks: for chunk in chunks {
            // In an index's order, a page at a time after the last row read (keyset, never OFFSET:
            // each page reads only its own rows): the caller's projects through `secrets_project_key`,
            // or every project (the operator) through `secrets_key`.
            let (only, order) = match chunk {
                Some(p) => (format!(" AND s.project_id IN ({})", vec!["?"; p.len()].join(", ")), "s.project_id, s.key, s.id"),
                None => (String::new(), "s.key, s.project_id, s.id"),
            };
            let page_sql = |after: bool| {
                format!(
                    "SELECT s.project_id, e.slug, e.position, s.path, s.key, s.version, s.updated_at, s.link, s.id FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL
                     WHERE s.owner = '' AND s.key >= ? AND s.key {upper} ?{only} AND {live}{} ORDER BY {order} LIMIT ?",
                    if after { format!(" AND ({order}) > (?, ?, ?)") } else { String::new() }
                )
            };
            let mut after: Option<[String; 3]> = None;
            loop {
                // Every project at once: the next page starts its range at the last key read.
                let from = match (&after, chunk) {
                    (Some(a), None) => a[0].clone(),
                    _ => lo.clone(),
                };
                let mut args = vec![code_sql::Value::Text(from), code_sql::Value::Text(hi.clone())];
                args.extend(chunk.into_iter().flatten().map(|p| code_sql::Value::Text(p.clone())));
                args.extend(after.iter().flatten().map(|v| code_sql::Value::Text(v.clone())));
                args.push(code_sql::Value::Int(PAGE));
                let sql = page_sql(after.is_some());
                let rows: Vec<Row> = self.db.read(|c| Ok::<_, Error>(c.query(&sql, &args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)))?))?;
                let full = rows.len() as i64 == PAGE;
                scanned += rows.len() as i64;
                after = rows.last().map(|r| match chunk {
                    Some(_) => [r.0.clone(), r.4.clone(), r.8.clone()],
                    None => [r.4.clone(), r.0.clone(), r.8.clone()],
                });
                for (project, env, position, path, key, version, updated_at, link, _) in rows {
                    // Key by key: a token limited to some keys finds those (`access::reaches`).
                    if !caller.allows(Action::Read, &Scope::at(&project, &env, &path).key(&key)) {
                        continue;
                    }
                    if rows_of.len() >= FOUND_MAX {
                        found.truncated = true;
                        break 'chunks;
                    }
                    let project_name = names_of.entry(project.clone()).or_insert_with(|| self.workspace.get(roll_workspace::Scope::All, &project).map(|p| p.name).unwrap_or_else(|_| project.clone())).clone();
                    rows_of.push((position, Place { project, project_name, environment: env, path, key, version, updated_at, linked: link.is_some() }));
                }
                if !full {
                    break;
                }
                if scanned >= SCANNED_MAX {
                    found.truncated = true;
                    break 'chunks;
                }
            }
        }
        rows_of.sort_by(|(pa, a), (pb, b)| (&a.project, pa, &a.path, &a.key).cmp(&(&b.project, pb, &b.path, &b.key)));
        found.places = rows_of.into_iter().map(|(_, p)| p).collect();
        Ok(found)
    }

    /// Count one search for `caller`; past [`FINDS_PER_MINUTE`] in this minute, refused (429). Each
    /// reads an index range per project it names, so a loop of them is told to slow down. roll's
    /// own runtimes aren't held to it.
    fn find_quota(&self, caller: &Caller) -> Result<()> {
        if caller.runtime {
            return Ok(());
        }
        let minute = self.db.now_ms()? / 60_000;
        let who = format!("find:{}", caller.did());
        let n: i64 = self.db.write(|c| {
            c.query_row(
                "INSERT INTO read_counts (principal, minute, n) VALUES (?, ?, 1) ON CONFLICT (principal, minute) DO UPDATE SET n = read_counts.n + 1 RETURNING n",
                params![who, minute],
                |r| r.get(0),
            )
        })?;
        if n > FINDS_PER_MINUTE {
            return Err(Error::TooMany(format!("more than {FINDS_PER_MINUTE} searches for a key a minute: slow down")));
        }
        Ok(())
    }

    /// Of `keys`, the ones a standard environment of `project` doesn't define, with those
    /// environments (roll code's notice that a change starts reading one: names only). Defined
    /// means set in any of its folders, or reaching its root through an import or its base.
    pub fn keys_missing(&self, project: &str, keys: &[String]) -> Result<Vec<(String, Vec<String>)>> {
        let operator = Caller::operator();
        let envs: Vec<crate::envs::EnvRow> = self.db.read(|c| crate::envs::all(c, project))?.into_iter().filter(|e| e.kind == crate::envs::Kind::Standard).collect();
        let mut missing: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for e in &envs {
            let mut have: std::collections::HashSet<String> = self.db.read(|c| c.query("SELECT DISTINCT key FROM secrets WHERE env_id = ? AND owner = ''", [&e.id], |r| r.get::<_, String>(0)))?.into_iter().collect();
            have.extend(self.view(project, &e.slug, "/", &operator, true, Action::Read)?.into_iter().map(|x| x.row.key));
            for k in keys.iter().filter(|k| !have.contains(*k)) {
                missing.entry(k.clone()).or_default().push(e.slug.clone());
            }
        }
        Ok(missing.into_iter().collect())
    }

    /// A local copy (a `.env` file's entries) against a folder, by fingerprint: which keys it adds,
    /// changes or keeps the same, and which it lacks. Names only; it needs `reveal` (comparing is
    /// a way to test a guess) and is audited. A value with references, or a link's, can't be
    /// compared with a copy: those are listed apart.
    pub fn compare_file(&self, project: &str, slug: &str, path: &str, entries: &[crate::dotenv::Entry], caller: &Caller) -> Result<FileDiff> {
        let path = names::path(path)?;
        caller.need(Action::Reveal, &Scope::at(project, slug, &path))?;
        let dek = self.project(project)?;
        let have: std::collections::BTreeMap<String, crate::read::Entry> = self.view(project, slug, &path, caller, true, Action::Reveal)?.into_iter().filter(|e| e.row.owner.is_empty()).map(|e| (e.row.key.clone(), e)).collect();
        let mut d = FileDiff::default();
        let local: std::collections::BTreeMap<&str, &crate::dotenv::Entry> = entries.iter().map(|e| (e.key.as_str(), e)).collect();
        for (key, e) in &local {
            match have.get(*key) {
                None => d.added.push(key.to_string()),
                // Never a test of a guess against a sensitive value.
                Some(x) if !caller.sees(project, slug, &path, &x.row.tags) => {}
                Some(x) if x.row.link.is_some() => d.linked.push(key.to_string()),
                Some(x) if x.row.refs.as_ref().is_some_and(|r| !r.is_empty()) => d.references.push(key.to_string()),
                Some(x) if dek.fingerprint(e.value.expose()) == x.row.fp => d.same.push(key.to_string()),
                Some(_) => d.changed.push(key.to_string()),
            }
        }
        d.missing = have.keys().filter(|k| !local.contains_key(k.as_str())).cloned().collect();
        let keys: Vec<String> = local.keys().map(|k| k.to_string()).collect();
        self.audit_now(project, caller, "secrets.compare", Some(slug), Some(&path), &keys, &format!("compared a local copy of {} keys", keys.len()));
        Ok(d)
    }
}

/// A local copy against a folder (`POST …/environments/{env}/diff`): names only.
#[derive(Debug, Default, Serialize)]
pub struct FileDiff {
    /// In the file, not in the folder.
    pub added: Vec<String>,
    /// In both, with a different value.
    pub changed: Vec<String>,
    pub same: Vec<String>,
    /// In the folder, not in the file.
    pub missing: Vec<String>,
    /// Values with references and links' values, which a copy can't be compared with.
    pub references: Vec<String>,
    pub linked: Vec<String>,
}
