//! Reading (docs/secrets.md, "References", "Imports", "Compare and promote"): a folder's
//! effective secrets are its own, then its imports', then its base environment's; values are
//! decrypted, links read or issued, and references resolved here.

use crate::access::{Action, Caller, Scope};
use crate::crypto::{Dek, value_aad};
use crate::envs::{self, Branch, EnvRow, Kind};
use crate::links::{Link, Mode};
use crate::refs::{self, Part};
use crate::write::{Item, ItemAction, SecretType};
use crate::{Error, Result, Secrets, Value, from_json, json, names};
use code_sql::{Conn, params, OptionalExtension};
use serde::Serialize;
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// How deep references and imports are followed.
pub const DEPTH: usize = 8;

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub id: String,
    /// Its project: the one asked about, or another that shares the folder (exports.rs).
    pub project_id: String,
    pub env_id: String,
    pub path: String,
    pub key: String,
    pub owner: String,
    pub version: i64,
    pub value: Option<Vec<u8>>,
    pub fp: String,
    pub comment: String,
    pub tags: Vec<String>,
    pub link: Option<Link>,
    pub updated_at: i64,
    pub updated_by: String,
    /// The references in the value, as written (`None`: a row from before they were kept).
    pub refs: Option<Vec<String>>,
    pub expires_at: Option<i64>,
    /// Why its value is easy to guess (strength.rs), if it is.
    pub weak: Option<String>,
    /// Who wrote its link (`updated_by` for a row from before it was kept): whose rights a CA's
    /// link issues under ([`Secrets::link_needs`]).
    pub linked_by: String,
}

impl Row {
    /// The references in its value, decrypting only a row from before they were kept.
    pub(crate) fn references(&self, dek: &Dek, project: &str) -> Vec<String> {
        match (&self.refs, &self.value) {
            (Some(r), _) => r.clone(),
            (None, Some(ct)) => dek.open(&value_aad(project, &self.id, self.version), ct).map(|v| refs::refs(v.expose()).iter().map(refs::Ref::display).collect()).unwrap_or_default(),
            (None, None) => vec![],
        }
    }
}

const ROW_COLUMNS: &str = "id, env_id, path, key, owner, version, value, fp, comment, tags, link, updated_at, updated_by, refs, project_id, expires_at, weak, COALESCE(linked_by, updated_by)";
/// [`ROW_COLUMNS`] as a digest reads them: what goes into its hash (key, id, version, link, the
/// references), the tags (whether a key is sensitive, for its [`Stamps`]), and the value only of a
/// row from before references were kept, and a link's writer (whether it still may: a lapsed live
/// link moves the digest, `Secrets::live_mark`). The rest are blank.
const DIGEST_COLUMNS: &str = "id, env_id, path, key, owner, version, CASE WHEN refs IS NULL THEN value END, '', '', tags, link, updated_at, '', refs, project_id, expires_at, NULL, CASE WHEN link IS NULL THEN '' ELSE COALESCE(linked_by, updated_by) END";

/// An environment's own shared keys as a digest reads them: their references, never a value but a
/// row's from before those were kept ([`Row::references`]).
pub(crate) fn own_references(c: &Conn<'_>, env_id: &str) -> code_sql::Result<Vec<Row>> {
    c.query(&format!("SELECT {DIGEST_COLUMNS} FROM secrets WHERE env_id = ? AND owner = ''"), [env_id], row)
}

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        env_id: r.get(1)?,
        path: r.get(2)?,
        key: r.get(3)?,
        owner: r.get(4)?,
        version: r.get(5)?,
        value: r.get(6)?,
        fp: r.get(7)?,
        comment: r.get(8)?,
        tags: from_json(&r.get::<_, String>(9)?),
        link: r.get::<_, Option<String>>(10)?.and_then(|s| serde_json::from_str(&s).ok()),
        updated_at: r.get(11)?,
        updated_by: r.get(12)?,
        refs: r.get::<_, Option<String>>(13)?.and_then(|s| serde_json::from_str(&s).ok()),
        project_id: r.get(14)?,
        expires_at: r.get(15)?,
        weak: r.get(16)?,
        linked_by: r.get(17)?,
    })
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    Own,
    Import {
        environment: String,
        path: String,
        /// Another project that shares the folder.
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    Base { environment: String },
}

/// A read for one request ([`Secrets::use_once`]): the request's caller, the product's use (its
/// fixed id, and the tag that opts a key in for it), its purpose, and the fixed host the value
/// goes to, if the product named one.
#[derive(Clone, Copy)]
pub(crate) struct Once<'a> {
    pub by: &'a Caller,
    pub use_id: &'static str,
    pub opt_in: &'a str,
    pub purpose: &'a str,
    pub to: Option<&'static str>,
}

/// Where a key's value is stored: the row a read found, which may be a base's or an import's.
pub(crate) struct Stored {
    pub id: String,
    pub project: String,
    /// The slug of its environment.
    pub environment: String,
    pub path: String,
    pub version: i64,
    /// The value's fingerprint: a different value is a different seed, a new comment isn't.
    pub fp: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub row: Row,
    /// The slug of the environment the row is in.
    pub env: String,
    pub source: Source,
    /// A personal value of the caller replaces a shared one.
    pub overridden: bool,
    /// Why its value isn't handed out to anyone: it came through an import into an environment
    /// that asks for approved reveals, with no record of that import (gated_links.rs).
    pub unlinked: Option<String>,
}

/// A secret as the API shows it, without its value.
#[derive(Clone, Debug, Serialize)]
pub struct Secret {
    pub id: String,
    pub key: String,
    pub path: String,
    #[serde(rename = "type")]
    pub kind: SecretType,
    pub version: i64,
    pub comment: String,
    pub tags: Vec<String>,
    pub link: Option<Link>,
    pub fp: String,
    /// The references in its value (`staging.DB_URL`).
    pub references: Vec<String>,
    pub updated_at: i64,
    pub updated_by: String,
    pub source: Source,
    pub overridden: bool,
    /// When the value stops working outside roll (ms), if someone said.
    pub expires_at: Option<i64>,
    /// Why its value is easy to guess: only for a caller who may reveal it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weak: Option<String>,
    /// That it's a decoy (docs/secrets.md, "Decoys"): only for the project's admins, signed in or
    /// the operator ([`Caller::sees_decoys`]). Absent for everyone else, tokens too, as on any other
    /// key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoy: Option<crate::Decoy>,
    /// The hosts its value may be sent to through a placeholder (docs/secrets.md, "Using a key
    /// without seeing it").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hosts: Option<crate::placeholders::Hosts>,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Problem {
    pub key: String,
    pub problem: String,
}

/// Resolved values (`…/values`, `…/resolve`).
#[derive(Debug, Serialize)]
pub struct Values {
    /// Never a key that doesn't resolve: it's in `problems` with why, so no reader takes an empty
    /// text (or a `${…}` left as written) for its value. One saved empty is here, empty.
    pub values: BTreeMap<String, Value>,
    /// Why each of those is left out; and the keys whose value is here but breaks their type rule.
    pub problems: Vec<Problem>,
    pub leases: Vec<String>,
    /// When each of `leases` ends (ms), as the lease list's `expires_at` says: a consumer renews
    /// before then without asking. Absent with no leases.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub lease_ends: BTreeMap<String, i64>,
    /// Keys whose value is a dynamic link's short-lived credential (it ends with its lease: a
    /// consumer that can't renew it, such as a service that scales to zero, should refuse them).
    pub dynamic: Vec<String>,
    /// Sensitive keys left out (only roll's runtimes and syncs read them).
    pub withheld: Vec<String>,
    /// Keys [`Secrets::values_without_bound`] left out because they're bound to hosts: for roll's
    /// own runtimes, which name them and never take another folder's key of the same name instead.
    #[serde(skip)]
    pub bound: Vec<String>,
    /// Sensitive keys whose values are here (a runtime's read): it uses them and never shows them.
    pub sensitive: Vec<String>,
    /// Keys whose value comes from a link to a resource (any mode): a consumer that reaches
    /// resources another way (a container on a private network) knows which addresses to rewrite.
    pub linked: Vec<String>,
    /// `linked`'s keys with what each links: the provider's kind and the resource. A consumer
    /// that replaces some resources with its own (roll apps' environments with data of their own)
    /// leaves out only the keys that reach those. Names only, never a value.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Linked>,
    /// The keys that aren't credentials: plain keys (tagged `plain`, configuration such as `PORT`)
    /// and, of `linked`, those whose link field isn't one (a host, a port, a user name, a
    /// database). A consumer that hides secret values in logs (roll apps) may show these. Every
    /// other value here is a secret, whatever its name or other tags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plain: Vec<String>,
    /// Keys linked to a resource the ephemeral environment's preview branched: left out of
    /// `values` (no value of the parent's leaves roll secrets), for roll previews to set from its
    /// branch by `field`.
    pub followed: Vec<Followed>,
    /// Keys bound to hosts, answered as placeholders (`rlph_…` in `values`) for a resolve that
    /// asked for them: roll's egress proxy swaps each for the value, for those hosts only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub placeholders: Vec<crate::placeholders::Placeholder>,
}

/// The changed keys a delta read answers one by one ([`Secrets::view_key`]); past it, the folder is
/// read once.
const DELTA_BY_KEY: usize = 64;

/// What a watcher says it holds (`POST …/values/delta`): the digest, basis and stamps of its last
/// answer. Untrusted: checked for shape only, and bounded by the request's bytes.
#[derive(Debug, Default, serde::Deserialize)]
pub struct Held {
    #[serde(default)]
    pub digest: String,
    #[serde(default)]
    pub basis: String,
    /// By key: the stamp its value was answered with.
    #[serde(default)]
    pub stamps: HashMap<String, String>,
}

impl Held {
    /// 400 unless every part is the shape roll answers: a digest and basis of hex, keys that are
    /// keys, stamps of 16 hex digits.
    pub(crate) fn check(&self) -> Result<()> {
        let hex = |s: &str, n: usize| s.len() <= n && s.bytes().all(|b| b.is_ascii_hexdigit());
        if !hex(&self.digest, 64) || !hex(&self.basis, 64) {
            return Err(Error::BadRequest("digest and basis are as an answer gave them".into()));
        }
        for (k, v) in &self.stamps {
            names::key(k)?;
            if v.len() != 16 || !hex(v, 16) {
                return Err(Error::BadRequest(format!("{k}'s stamp is as an answer gave it (16 hex digits)")));
            }
        }
        Ok(())
    }
}

/// A delta read's answer ([`Secrets::values_delta`]). `delta: false` is the full set, as
/// `…/values?digest=1` answers it, with every key's stamp. `delta: true` has in `values` only the
/// keys that changed since the answer held, in `removed` the names held that the folder no longer
/// answers, and in `stamps` the changed keys' new stamps; every other list is the folder's whole.
#[derive(Debug, Serialize)]
pub struct Delta {
    pub delta: bool,
    pub digest: String,
    /// What a later delta sends back; absent where the folder's stamps couldn't be worked out (the
    /// next read is the full set again).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
    #[serde(flatten)]
    pub values: Values,
    pub removed: Vec<String>,
    pub stamps: BTreeMap<String, String>,
}

/// A key whose value comes from a link (`Values.links`).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Linked {
    pub name: String,
    /// The link provider's resource kind (`postgres`, `bucket`, `search`…).
    pub kind: String,
    /// The resource (the link's `ref`).
    pub r#ref: String,
}

impl Linked {
    fn of(name: &str, l: &Link) -> Linked {
        Linked { name: name.to_string(), kind: l.kind.clone(), r#ref: l.r#ref.clone() }
    }
}

/// A key left out because it links a resource the environment's preview branched.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Followed {
    /// The variable as the answer would have named it.
    pub name: String,
    pub kind: String,
    /// The branched resource (the link's `ref`).
    pub parent: String,
    /// The provider field the key is linked to (`url`, `password`, `role_url`…).
    pub field: String,
}

impl Secrets {
    /// Whether a link's field is plain connection detail (its provider says it isn't a
    /// credential). A kind or field roll doesn't know counts as a credential.
    fn plain_field(&self, l: &Link) -> bool {
        self.links.get(&l.kind).ok().and_then(|p| p.fields().iter().find(|f| f.field == l.field).map(|f| !f.secret)).unwrap_or(false)
    }
}

/// Whether `l` names one of `branches`' parents: its value is the parent's, never the preview's.
fn follows(branches: &[Branch], l: &Link) -> bool {
    branches.iter().any(|b| b.kind == l.kind && b.parent == l.r#ref)
}

/// What a followed key answers instead of a value, where one was asked for.
fn followed_problem(l: &Link) -> String {
    format!("links {} {}, which this preview branched: roll previews sets it from its branch", l.kind, l.r#ref)
}

#[derive(Debug, Serialize)]
pub struct Cell {
    pub fp: String,
    pub version: i64,
    pub updated_at: i64,
    /// Who set it as it is now; absent for one another project shares, whose people are its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
    pub link: Option<Link>,
    pub reference: bool,
    pub source: &'static str,
    pub comment: bool,
    pub personal: bool,
    /// The typed-key rule its stored value breaks (`PORT must be a port (1–65535)`), for a caller
    /// who may reveal it; a value with a reference is checked when it's resolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub misfit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct GridRow {
    pub key: String,
    pub cells: BTreeMap<String, Option<Cell>>,
    /// `missing` (some environment here doesn't have it), `different`, `same`, or `hidden`: every
    /// one has it, and the caller may not see enough of the values to be told which.
    pub status: &'static str,
    /// Every standard environment must define it (`…/required`).
    pub required: bool,
}

#[derive(Debug, Serialize)]
pub struct Grid {
    pub path: String,
    pub environments: Vec<String>,
    pub rows: Vec<GridRow>,
    pub folders: Vec<String>,
    pub previews: i64,
}

/// Every folder's grid at once ([`Secrets::grids`]).
#[derive(Debug, Serialize)]
pub struct Grids {
    pub grids: Vec<Grid>,
    /// It stopped at [`GRIDS_MAX`] folders or [`GRID_ROWS_MAX`] keys: there are more.
    pub truncated: bool,
}

/// The most folders, and about the most keys, one [`Grids`] holds.
const GRIDS_MAX: usize = 100;
const GRID_ROWS_MAX: usize = 5_000;

#[derive(Debug, Serialize)]
pub struct Version {
    pub version: i64,
    pub seq: i64,
    pub op: String,
    pub what: Vec<String>,
    pub fp: Option<String>,
    pub comment: String,
    pub tags: Vec<String>,
    pub link: Option<Link>,
    pub at: i64,
    pub by: String,
    /// Its value was purged (it can't be revealed or rolled back to).
    pub purged: bool,
    pub expires_at: Option<i64>,
}

/// One folder's grid ([`Secrets::grid`]); `all`: the project's environments, `required`: its
/// required keys.
#[allow(clippy::too_many_arguments)]
fn grid_in(c: &Conn<'_>, project: &str, path: &str, caller: &Caller, dek: &Dek, dead: &crate::exports::Dead, all: &[EnvRow], required: &[crate::Required]) -> Result<Grid> {
    let owner = caller.owner();
    let previews = all.iter().filter(|e| e.kind == Kind::Ephemeral).count() as i64;
    let envs: Vec<&EnvRow> = all.iter().filter(|e| e.kind == Kind::Standard && caller.allows(Action::Read, &Scope::at(project, &e.slug, path))).collect();
    let mut views = vec![];
    let mut folders = BTreeSet::new();
    for e in &envs {
        let through = |x: &str, p: &str| caller.allows(Action::Read, &Scope::at(project, x, p));
        views.push(view_in(c, e, path, owner, &through, None, caller.grants.untrusted(), ROW_COLUMNS, None, 0, &mut HashSet::new(), dead)?);
        for f in c.query("SELECT path FROM folders WHERE env_id = ?", [&e.id], |r| r.get::<_, String>(0))? {
            if f != path && names::parents(&f).last().is_some_and(|p| p == path) {
                folders.insert(f);
            }
        }
    }
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for v in &views {
        keys.extend(v.iter().map(|e| e.row.key.clone()));
    }
    let all_required: Vec<&crate::Required> = required.iter().filter(|r| r.path == path).collect();
    let required: BTreeSet<String> = all_required.iter().map(|r| r.key.clone()).collect();
    let typed: HashMap<&str, crate::required::Rule<'_>> = all_required.iter().filter(|r| r.kind.is_some() || r.pattern.is_some()).map(|r| (r.key.as_str(), r.rule())).collect();
    // Each environment's entries by key: a row looks each environment up once, not by scanning.
    let by_key: Vec<HashMap<&str, &Entry>> = views.iter().map(|v| v.iter().map(|e| (e.row.key.as_str(), e)).collect()).collect();
    keys.extend(required.iter().cloned());
    let rows = keys
        .into_iter()
        .map(|key| {
            let mut cells = BTreeMap::new();
            for (env, view) in envs.iter().zip(&by_key) {
                let found = view.get(key.as_str()).copied();
                let cell = found.map(|e| {
                    // A row another project shares: its fingerprint is that project's, and its
                    // value its key's, so neither shows here.
                    let reveal = e.row.project_id == project && caller.sees(project, &e.env, &e.row.path, &e.row.tags);
                    let refs = e.row.references(dek, project);
                    let misfit = match (typed.get(key.as_str()), &e.row.value) {
                        (Some(r), Some(ct)) if reveal && e.row.link.is_none() && refs.is_empty() => {
                            dek.open(&value_aad(project, &e.row.id, e.row.version), ct).ok().and_then(|v| r.misfit(v.expose()))
                        }
                        _ => None,
                    };
                    Cell {
                        fp: if reveal { e.row.fp.clone() } else { String::new() },
                        version: e.row.version,
                        updated_at: e.row.updated_at,
                        updated_by: (e.row.project_id == project).then(|| e.row.updated_by.clone()),
                        link: e.row.link.clone(),
                        reference: !refs.is_empty(),
                        source: match e.source {
                            Source::Own => "own",
                            Source::Import { .. } => "import",
                            Source::Base { .. } => "base",
                        },
                        comment: !e.row.comment.is_empty(),
                        personal: !e.row.owner.is_empty(),
                        misfit,
                        expires_at: e.row.expires_at,
                    }
                });
                cells.insert(env.slug.clone(), cell);
            }
            let present: Vec<&Cell> = cells.values().flatten().collect();
            // Compared by what the caller may see: two values they see that differ do differ, and
            // beside one they don't, nothing else is said (a sensitive value's too: a guess
            // written in another environment would show "same").
            let seen: BTreeSet<&str> = present.iter().map(|c| c.fp.as_str()).filter(|fp| !fp.is_empty()).collect();
            let status = if present.len() < cells.len() {
                "missing"
            } else if seen.len() > 1 {
                "different"
            } else if present.len() > 1 && present.iter().any(|c| c.fp.is_empty()) {
                "hidden"
            } else {
                "same"
            };
            GridRow { required: required.contains(&key), key, cells, status }
        })
        .collect();
    Ok(Grid { path: path.to_string(), environments: envs.into_iter().map(|e| e.slug.clone()).collect(), rows, folders: folders.into_iter().collect(), previews })
}

/// Whether entries of another environment's folder may show through an import or a base.
type Through<'a> = &'a dyn Fn(&str, &str) -> bool;

/// For a read of values: whether the caller reads past a freeze at (project, environment,
/// folder) ([`Caller::passes_freeze`], `cutoff.rs`). `None`: names only, which a freeze doesn't
/// stop.
type Pass<'a> = Option<&'a dyn Fn(&str, &str, &str) -> bool>;

/// 423 `frozen` when `env`'s `path` is frozen and the caller can't read past it.
fn unfrozen(c: &Conn<'_>, env: &EnvRow, path: &str, pass: Pass<'_>) -> Result<()> {
    if let Some(pass) = pass
        && let Some(why) = crate::cutoff::frozen(c, &env.id, path)?
        && !pass(&env.project_id, &env.slug, path)
    {
        return Err(Error::Frozen(format!("{}:{path} is frozen ({why}): only its admins read it until one unfreezes it", env.slug)));
    }
    Ok(())
}

/// The effective entries of `env`/`path` for `owner` (a person, [`Caller::owner`]; `None`: shared
/// values only). Imports
/// and the base count only where `through(environment, path)` allows: a caller never reads an
/// environment through another that it couldn't read itself. `cols`: [`ROW_COLUMNS`], or
/// [`DIGEST_COLUMNS`] for a digest. `only`: just that key's entry (each folder read by its key,
/// so one key of a large folder is a few indexed rows): the same entry the whole view has for it.
#[allow(clippy::too_many_arguments)]
fn view_in(c: &Conn<'_>, env: &EnvRow, path: &str, owner: Option<&str>, through: Through<'_>, pass: Pass<'_>, untrusted: bool, cols: &str, only: Option<&str>, depth: usize, seen: &mut HashSet<(String, String)>, dead: &crate::exports::Dead) -> Result<Vec<Entry>> {
    if depth > DEPTH || !seen.insert((env.id.clone(), path.to_string())) {
        return Ok(vec![]);
    }
    // A frozen folder's values aren't read here, nor through an import or a base.
    unfrozen(c, env, path, pass)?;
    let personal = owner.unwrap_or("");
    let rows = match only {
        None => c.query(&format!("SELECT {cols} FROM secrets WHERE env_id = ? AND path = ? AND (owner = '' OR owner = ?) ORDER BY key, owner"), [&env.id, path, personal], row)?,
        Some(k) => c.query(&format!("SELECT {cols} FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND (owner = '' OR owner = ?) ORDER BY key, owner"), [env.id.as_str(), path, k, personal], row)?,
    };
    let mut out: Vec<Entry> = vec![];
    for mut r in rows {
        if !r.owner.is_empty() {
            if let Some(shared) = out.iter_mut().find(|e| e.row.key == r.key) {
                // The shared key's `no-inherit` holds for a person's value over it too.
                if names::no_inherit(&shared.row.tags) && !names::no_inherit(&r.tags) {
                    r.tags.push(names::NO_INHERIT.to_string());
                }
                *shared = Entry { row: r, env: env.slug.clone(), source: Source::Own, overridden: true, unlinked: None };
                continue;
            }
            out.push(Entry { row: r, env: env.slug.clone(), source: Source::Own, overridden: false, unlinked: None });
        } else {
            out.push(Entry { row: r, env: env.slug.clone(), source: Source::Own, overridden: false, unlinked: None });
        }
    }
    let mut have: HashSet<String> = out.iter().map(|e| e.row.key.clone()).collect();
    // A protected folder's imports whose maker may no longer decide them count for nothing.
    let imports = if dead.imports.contains(&(env.id.clone(), path.to_string())) { vec![] } else { envs::imports_of(c, &env.id, path)? };
    for imp in imports {
        let entries = match &imp.project {
            None => {
                let Ok(from) = envs::by_slug(c, &env.project_id, &imp.environment) else { continue };
                if !through(&from.slug, &imp.path) {
                    continue;
                }
                let mut entries = view_in(c, &from, &imp.path, owner, through, pass, untrusted, cols, only, depth + 1, seen, dead)?;
                // Into an environment that asks for approved reveals, only a recorded import hands
                // its values out, to anyone (gated_links.rs).
                if from.id != env.id && from.protected && from.reveal_approval {
                    let link = crate::gated_links::Link::import(env, path, &from, &imp.path);
                    if !crate::gated_links::recorded(c, &link)? {
                        let why = link.unrecorded(&env.slug, &from.slug);
                        for e in &mut entries {
                            e.unlinked.get_or_insert_with(|| why.clone());
                        }
                    } else if !entries.is_empty() {
                        dead.used(crate::gated_links::IMPORT, &link.id(), &from.id, &from.project_id);
                    }
                }
                entries
            }
            // Another project's folder, while it's shared with this one: its own stored values
            // (no personal ones, nothing it imports, no reference or live link, which would
            // resolve against that project). The share stands in for the caller's access there.
            Some(p) => {
                let Ok(from) = envs::by_slug(c, p, &imp.environment) else { continue };
                // An untrusted consumer never reads a protected environment, shared or not.
                if (untrusted && from.protected) || !crate::exports::exported(c, &from.id, &imp.path, &env.project_id, dead)? {
                    continue;
                }
                dead.used("export", &crate::lasting::export_id(&env.project_id, &imp.path), &from.id, &from.project_id);
                unfrozen(c, &from, &imp.path, pass)?;
                let rows = match only {
                    None => c.query(&format!("SELECT {cols} FROM secrets WHERE env_id = ? AND path = ? AND owner = '' ORDER BY key"), [&from.id, &imp.path], row)?,
                    Some(k) => c.query(&format!("SELECT {cols} FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = '' ORDER BY key"), [from.id.as_str(), imp.path.as_str(), k], row)?,
                };
                rows.into_iter()
                    .filter(|r| r.refs.as_ref().is_some_and(|x| x.is_empty()) && r.link.as_ref().is_none_or(|l| l.mode == Mode::Managed))
                    .map(|r| Entry { row: r, env: from.slug.clone(), source: Source::Own, overridden: false, unlinked: None })
                    .collect()
            }
        };
        for mut e in entries {
            if have.insert(e.row.key.clone()) {
                if e.source == Source::Own {
                    e.source = Source::Import { environment: imp.environment.clone(), path: imp.path.clone(), project: imp.project.clone() };
                }
                out.push(e);
            }
        }
    }
    if let Some(base) = &env.base_id {
        let base = envs::by_id(c, base)?;
        let inherited = if through(&base.slug, path) { view_in(c, &base, path, owner, through, pass, untrusted, cols, only, depth + 1, seen, dead)? } else { vec![] };
        // A `no-inherit` key stays in the base: left out here, before anything reads, issues or
        // decrypts it, so values, resolves, digests, listings, syncs and exports agree.
        for mut e in inherited.into_iter().filter(|e| !names::no_inherit(&e.row.tags)) {
            if have.insert(e.row.key.clone()) {
                if e.source == Source::Own {
                    e.source = Source::Base { environment: base.slug.clone() };
                }
                out.push(e);
            }
        }
    }
    out.sort_by(|a, b| a.row.key.cmp(&b.row.key));
    Ok(out)
}

/// `entries` without what a guardrail keeps of another project's shared folder: the share stands in
/// for the caller's grants there ([`view_in`]), never for roll's policy.
fn unguarded(caller: &Caller, action: Action, project: &str, mut entries: Vec<Entry>) -> Vec<Entry> {
    if caller.grants.guarded().is_some() {
        entries.retain(|e| e.row.project_id == project || caller.lists(action, &Scope::at(&e.row.project_id, &e.env, &e.row.path).key(&e.row.key)));
    }
    entries
}

/// [`view_in`] for a digest, of `names` alone where they're given: each key's entry read by its
/// key, in key order, so a key-scoped digest reads a few indexed rows per key it could reach and
/// nothing of the folder's other keys. An entry no one is handed (`unlinked`: through an import
/// into an environment that asks for approved reveals, with no record) is left out, so a poller
/// never sees its version move.
#[allow(clippy::too_many_arguments)]
fn digest_view(c: &Conn<'_>, env: &EnvRow, path: &str, owner: Option<&str>, through: Through<'_>, pass: Pass<'_>, untrusted: bool, names: Option<&BTreeSet<String>>, dead: &crate::exports::Dead) -> Result<Vec<Entry>> {
    let mut out = match names {
        None => view_in(c, env, path, owner, through, pass, untrusted, DIGEST_COLUMNS, None, 0, &mut HashSet::new(), dead)?,
        Some(names) => {
            let mut out = vec![];
            for k in names {
                out.extend(view_in(c, env, path, owner, through, pass, untrusted, DIGEST_COLUMNS, Some(k), 0, &mut HashSet::new(), dead)?);
            }
            out
        }
    };
    out.retain(|e| e.unlinked.is_none());
    Ok(out)
}

/// What a folder's digest can't vouch for ([`Secrets::digest_of`]).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Unvouched {
    /// A read would issue a dynamic credential.
    pub dynamic: bool,
}

/// How long a live link's fingerprint is reused before its product is asked again.
const LIVE_FP_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// Live links' values as last read, by project, link and options, kept only as fingerprints
/// (never the value): a digest asks each product at most every [`LIVE_FP_TTL`], however many
/// watches, syncs and caches poll it. With each, the resource's generation this node last stored
/// it in `live_fingerprints` at (leak matching's), so it's written only when it changes.
#[derive(Default)]
pub(crate) struct LiveFps(std::sync::Mutex<HashMap<String, LiveFp>>);

/// When it was read (`None`: expired), the fingerprint, and the generation it's stored at.
type LiveFp = (Option<std::time::Instant>, String, Option<i64>);

/// A folder's digest as computed, with what it depended on beyond [`digest_state`].
pub(crate) struct Digested {
    digest: String,
    unvouched: Unvouched,
    /// Every permission asked of the caller (action, environment, folder), with its answer.
    asked: BTreeMap<(Action, String, String), bool>,
    /// Every frozen folder it read past (project, environment, folder): the caller passed each
    /// freeze ([`Caller::passes_freeze`]).
    passed: BTreeSet<(String, String, String)>,
    /// Every live link stamped, with who wrote it, its generation and its mark then
    /// ([`Secrets::live_mark`]).
    live: Vec<(Link, String, i64, String)>,
    /// Whether it may be reused: nothing it read failed.
    keep: bool,
    /// Each key's stamp, for a watcher's delta read; `None` where it couldn't be proven exact.
    stamps: Option<Stamps>,
}

/// A folder's keys as a delta read compares them (docs/secrets.md, "Delta reads"): for each key
/// the folder's view has, a stamp that moves whenever the value a read answers for it would (its
/// row's id and version, its source, its link, a live link's generation and value fingerprint,
/// and the same of every key its references reach, or why one doesn't resolve), and what it
/// carries. Taken from rows, never from a value: a version moves with every write.
pub(crate) struct Stamps {
    /// Sorted by key.
    keys: Vec<KeyStamp>,
    /// What else the answer depends on, the same for every reader of the digest: every permission
    /// it asked and freeze it read past, with their answers, whose own values it holds, whether
    /// the caller is untrusted, the folder's required and typed keys, and the freezes of the
    /// project and what it imports. A reader's basis adds whether it's a runtime ([`Stamps::basis`]).
    basis: [u8; 32],
}

struct KeyStamp {
    key: Box<str>,
    stamp: u64,
    flags: u8,
    /// What its link links (kind, resource), for [`Values::links`]: only a linked key's.
    link: Option<Box<(Box<str>, Box<str>)>>,
}

/// A key's own value is sensitive.
const SENSITIVE: u8 = 1;
/// Its value holds a sensitive one (itself, or through a reference).
const TAINTED: u8 = 2;
/// Its link's field isn't a credential.
const PLAIN: u8 = 8;
/// A dynamic link's: never in a delta (a read that issues gets the full set).
const DYNAMIC: u8 = 16;
/// A live link's value, or one a reference to one reaches: read again in every delta, as a full
/// read would.
const VOLATILE: u8 = 32;

/// The most keys the stamps kept on a node hold together. Past it a new digest keeps none, and its
/// readers' delta reads answer the full set.
const STAMPS_KEPT_MAX: usize = 2_000_000;
static STAMPS_KEPT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Stamps {
    /// `keys` (sorted), unless the node already keeps [`STAMPS_KEPT_MAX`].
    fn new(keys: Vec<KeyStamp>, basis: [u8; 32]) -> Option<Stamps> {
        use std::sync::atomic::Ordering::Relaxed;
        let n = keys.len();
        STAMPS_KEPT.try_update(Relaxed, Relaxed, |kept| (kept + n <= STAMPS_KEPT_MAX).then_some(kept + n)).ok()?;
        Some(Stamps { keys, basis })
    }

    fn get(&self, key: &str) -> Option<&KeyStamp> {
        self.keys.binary_search_by(|k| (*k.key).cmp(key)).ok().map(|i| &self.keys[i])
    }

    /// The basis a reader's delta compares: the digest's, and whether the reader is a runtime (it
    /// reads sensitive keys).
    fn basis(&self, caller: &Caller) -> String {
        use roll_crypto::sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(self.basis);
        h.update([caller.runtime as u8]);
        h.finalize()[..16].iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl Drop for Stamps {
    fn drop(&mut self) {
        STAMPS_KEPT.fetch_sub(self.keys.len(), std::sync::atomic::Ordering::Relaxed);
    }
}

fn hex16(n: u64) -> String {
    format!("{n:016x}")
}

/// A key's stamp as [`StampWalk`] works it out, and what its references carry into it.
#[derive(Clone, Copy)]
struct Node {
    stamp: u64,
    volatile: bool,
    tainted: bool,
}

/// Each key's [`Stamps`] entry, from the rows a digest read: its line in the digest (row id,
/// version, source, link, a live link's generation and fingerprint) and, in order, each of its
/// references' stamps or why it reaches nothing (no access, nothing there). Inexact (`exact`
/// false, and then no key gets one) at anything a resolve could answer otherwise: a followed key,
/// a cycle, a chain past [`DEPTH`], a folder the digest didn't read.
struct StampWalk<'a> {
    project: &'a str,
    dek: &'a Dek,
    views: &'a HashMap<(String, String), std::rc::Rc<Vec<Entry>>>,
    lines: &'a HashMap<String, String>,
    branches: &'a [Branch],
    /// Whether the caller may reveal a reference's folder (as a resolve asks).
    reveal: &'a dyn Fn(&str, &str) -> bool,
    /// References (row id, as displayed) into an environment that asks for approved reveals with
    /// no record: they hand nothing out.
    unlinked: &'a HashSet<(String, String)>,
    /// By row id.
    memo: HashMap<String, Node>,
    on_path: Vec<String>,
    exact: bool,
}

impl StampWalk<'_> {
    fn node(&mut self, e: &Entry, depth: usize) -> Option<Node> {
        use roll_crypto::sha2::{Digest, Sha256};
        if !self.exact || e.row.link.as_ref().is_some_and(|l| follows(self.branches, l)) {
            self.exact = false;
            return None;
        }
        if let Some(n) = self.memo.get(&e.row.id) {
            return Some(*n);
        }
        let Some(line) = self.lines.get(&e.row.id).filter(|_| depth <= DEPTH && !self.on_path.contains(&e.row.id)) else {
            self.exact = false;
            return None;
        };
        let mut h = Sha256::new();
        h.update(line);
        let mut n = Node { stamp: 0, volatile: e.row.link.as_ref().is_some_and(|l| l.mode == Mode::Live), tainted: names::sensitive(&e.row.tags) };
        self.on_path.push(e.row.id.clone());
        for display in e.row.references(self.dek, self.project) {
            let Some(r) = refs::refs(&format!("${{{display}}}")).into_iter().next() else { continue };
            let (env, at) = match &r.env {
                None => (e.env.clone(), e.row.path.clone()),
                Some(x) => (x.clone(), r.path.clone()),
            };
            if !(self.reveal)(&env, &at) {
                h.update(format!("noaccess\0{display}\n"));
                continue;
            }
            if self.unlinked.contains(&(e.row.id.clone(), display.clone())) {
                h.update(format!("unlinked\0{display}\n"));
                continue;
            }
            let Some(view) = self.views.get(&(env, at)) else {
                self.exact = false;
                break;
            };
            match view.binary_search_by(|t| t.row.key.as_str().cmp(&r.key)) {
                Ok(i) => {
                    let Some(to) = self.node(&view[i], depth + 1) else { break };
                    h.update(format!("ref\0{display}\0{}\n", hex16(to.stamp)));
                    n.volatile |= to.volatile;
                    n.tainted |= to.tainted;
                }
                Err(_) => h.update(format!("missing\0{display}\n")),
            }
        }
        self.on_path.pop();
        if !self.exact {
            return None;
        }
        n.stamp = u64::from_be_bytes(h.finalize()[..8].try_into().expect("8 bytes"));
        self.memo.insert(e.row.id.clone(), n);
        Some(n)
    }
}

/// What a digest is of, as far as callers differ before their answers to [`Digested::asked`]:
/// project, environment, folder, the person whose own values it holds (`""` for anyone else: a
/// token, a workload, a service) and whether the caller is untrusted.
type View = (String, String, String, String, bool);

/// A reader's digest: by its view and the reader (the principal).
type DigestKey = (View, String);

/// Digests as last computed on this node, each with the [`digest_state`] it was computed from:
/// what turns a poll of 9,900 keys that finds nothing changed into one read. Only ever reused
/// while the database says the same (every node's writes move it at once) and `still` holds, so
/// no node's memory decides whether a folder changed.
#[derive(Default)]
pub(crate) struct Digests {
    cache: std::sync::Mutex<DigestCache>,
    /// Each view being computed on this node, by whoever has no digest of its state to take: the
    /// readers after a change wait for one computation rather than all computing it.
    flights: std::sync::Mutex<HashMap<View, std::sync::Arc<std::sync::Mutex<()>>>>,
}

/// The most digests a node keeps. Past it the least recently used one goes, so readers polling
/// many folders only push out what nobody polled since, never every poller's at once.
const DIGESTS_MAX: usize = 10_000;

/// The most digests a node keeps for one reader (a principal). Past it that reader's own least
/// recently used goes, so one reader cycling through more folders than [`DIGESTS_MAX`] within
/// another poller's interval only ever pushes out its own.
const READER_MAX: usize = 500;

/// The most digests of one view's newest state a node offers its other readers, one for each set
/// of answers. Past it the oldest goes: a reader whose answers match none computes its own.
const VIEW_ANSWERS_MAX: usize = 8;

/// Digests by key, each with when it was last used, the keys in that order (an LRU), each
/// reader's uses (its own LRU), and each view's digests of its newest state for its other readers.
#[derive(Default)]
pub(crate) struct DigestCache {
    by_key: HashMap<DigestKey, (u64, String, std::sync::Arc<Digested>)>,
    by_use: BTreeMap<u64, DigestKey>,
    by_reader: HashMap<String, BTreeSet<u64>>,
    by_view: HashMap<View, Shared>,
    next: u64,
}

/// A view's digests of one state (the newest kept), each computed for some reader, while any
/// reader keeps a digest of the view (`readers`): another reader takes one only where it gets the
/// same answers ([`Secrets::still`]), so different permissions never share a digest.
#[derive(Default)]
struct Shared {
    state: String,
    digests: Vec<std::sync::Arc<Digested>>,
    readers: usize,
}

impl DigestCache {
    /// A new use of `key`, in place of its last one (`was`).
    fn stamp(&mut self, key: &DigestKey, was: Option<u64>) -> u64 {
        let now = self.next;
        self.next += 1;
        let uses = self.by_reader.entry(key.1.clone()).or_default();
        if let Some(was) = was {
            self.by_use.remove(&was);
            uses.remove(&was);
        }
        uses.insert(now);
        self.by_use.insert(now, key.clone());
        now
    }

    /// `key`'s entry as just used.
    fn touch(&mut self, key: &DigestKey) -> Option<&(u64, String, std::sync::Arc<Digested>)> {
        let was = self.by_key.get(key)?.0;
        let now = self.stamp(key, Some(was));
        let e = self.by_key.get_mut(key)?;
        e.0 = now;
        Some(e)
    }

    /// Drop the entry last used at `used`.
    fn evict(&mut self, used: u64) {
        let Some(key) = self.by_use.remove(&used) else { return };
        if let Some(uses) = self.by_reader.get_mut(&key.1) {
            uses.remove(&used);
            if uses.is_empty() {
                self.by_reader.remove(&key.1);
            }
        }
        self.by_key.remove(&key);
        if let Some(shared) = self.by_view.get_mut(&key.0) {
            shared.readers -= 1;
            if shared.readers == 0 {
                self.by_view.remove(&key.0);
            }
        }
    }
}

impl Digests {
    fn get(&self, key: &DigestKey, state: &str) -> Option<std::sync::Arc<Digested>> {
        let mut m = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        m.touch(key).filter(|(_, s, _)| s == state).map(|(_, _, d)| d.clone())
    }

    /// The view's digests of `state` that other readers computed (each for its own answers).
    fn shared(&self, view: &View, state: &str) -> Vec<std::sync::Arc<Digested>> {
        let m = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        m.by_view.get(view).filter(|s| s.state == state).map(|s| s.digests.clone()).unwrap_or_default()
    }

    /// The lock of `view`'s computation on this node, as [`Flight`]: held while computing it.
    fn flight(&self, view: &View) -> Flight<'_> {
        let lock = self.flights.lock().unwrap_or_else(|e| e.into_inner()).entry(view.clone()).or_default().clone();
        Flight { digests: self, view: view.clone(), lock }
    }

    fn put(&self, key: DigestKey, state: String, d: std::sync::Arc<Digested>) {
        let mut m = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let was = m.by_key.get(&key).map(|e| e.0);
        let used = m.stamp(&key, was);
        let reader = key.1.clone();
        let shared = m.by_view.entry(key.0.clone()).or_default();
        if was.is_none() {
            shared.readers += 1;
        }
        if shared.state != state {
            shared.state = state.clone();
            shared.digests.clear();
        }
        if !shared.digests.iter().any(|s| std::sync::Arc::ptr_eq(s, &d)) {
            shared.digests.push(d.clone());
            if shared.digests.len() > VIEW_ANSWERS_MAX {
                shared.digests.remove(0);
            }
        }
        m.by_key.insert(key, (used, state, d));
        // The reader's own oldest first, then the node's.
        while let Some(oldest) = m.by_reader.get(&reader).filter(|u| u.len() > READER_MAX).and_then(|u| u.first().copied()) {
            m.evict(oldest);
        }
        while m.by_key.len() > DIGESTS_MAX {
            let Some(oldest) = m.by_use.first_key_value().map(|(u, _)| *u) else { break };
            m.evict(oldest);
        }
    }
}

/// A view's computation lock ([`Digests::flight`]), dropped from the node's map once nobody holds
/// or waits on it.
struct Flight<'a> {
    digests: &'a Digests,
    view: View,
    lock: std::sync::Arc<std::sync::Mutex<()>>,
}

impl Flight<'_> {
    fn hold(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut flights = self.digests.flights.lock().unwrap_or_else(|e| e.into_inner());
        // The map's and this one's: nobody else holds or waits on it.
        if std::sync::Arc::strong_count(&self.lock) == 2 {
            flights.remove(&self.view);
        }
    }
}

/// What another reader's digest of the same view and state is to a caller ([`Secrets::reuse`]).
enum Reuse {
    /// One it gets the same answers for, now its own too.
    Took(std::sync::Arc<Digested>),
    /// None of this state yet.
    Nothing,
    /// Only digests of other answers than this caller's.
    Others,
}

/// What every digest of `project`'s folders is computed from in the database, as one hash: its
/// change number (every write of a stored value takes one: `write::apply`), its environments, their
/// imports, its required keys, and for each folder another project shares into it, that project's
/// change number and whether it still shares it.
fn digest_state(c: &Conn<'_>, project: &str, dead: &crate::exports::Dead) -> Result<String> {
    use roll_crypto::sha2::{Digest, Sha256};
    let seq = |p: &str| c.query_row("SELECT seq FROM projects WHERE project_id = ?", [p], |r| r.get::<_, i64>(0)).optional();
    let mut h = Sha256::new();
    h.update(format!("{:?}\n", seq(project)?));
    for e in envs::all(c, project)? {
        h.update(format!("{:?}\n", (e.id, e.slug, e.kind, e.base_id, e.protected, e.trusted, e.branches)));
    }
    // Each import as (the project it's from, its environment and folder, the whole row).
    let imports = c.query(
        "SELECT i.env_id, i.path, i.position, i.from_env_id, i.from_path, f.project_id, f.slug, f.protected FROM imports i
         JOIN environments e ON e.id = i.env_id LEFT JOIN environments f ON f.id = i.from_env_id AND f.forgotten_at IS NULL WHERE e.project_id = ? ORDER BY i.env_id, i.path, i.position",
        [project],
        |r| {
            let (from, at, of): (String, String, Option<String>) = (r.get(3)?, r.get(4)?, r.get(5)?);
            let (env, path): (String, String) = (r.get(0)?, r.get(1)?);
            let row = format!("{:?}", (&env, &path, r.get::<_, i64>(2)?, &from, &at, &of, r.get::<_, Option<String>>(6)?, r.get::<_, Option<i64>>(7)?));
            Ok((of, from, at, format!("{row}\0{}", dead.imports.contains(&(env, path)))))
        },
    )?;
    for (of, from, at, row) in imports {
        if let Some(other) = of.as_deref().filter(|p| *p != project) {
            h.update(format!("{:?}\0{}\n", seq(other)?, crate::exports::exported(c, &from, &at, project, dead)?));
        }
        h.update(format!("{row}\n"));
    }
    h.update(format!("{:?}\n", crate::required::of(c, project)?));
    // Freezes (cutoff.rs) of the project's folders and the folders it imports: a digest read
    // answers 423 past one, so a freeze or an unfreeze is a new state.
    let freezes: Vec<(String, String)> = c.query(
        "SELECT z.env_id, z.path FROM freezes z WHERE z.env_id IN (SELECT id FROM environments WHERE project_id = ?)
         OR z.env_id IN (SELECT i.from_env_id FROM imports i JOIN environments e ON e.id = i.env_id WHERE e.project_id = ?) ORDER BY z.env_id, z.path",
        [project, project],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    h.update(format!("{freezes:?}\n"));
    Ok(h.finalize()[..16].iter().map(|b| format!("{b:02x}")).collect())
}

/// How many times roll rotated a live link's resource (`source_changed`).
pub(crate) fn generation(c: &Conn<'_>, l: &Link) -> Result<i64> {
    Ok(c.query_row("SELECT generation FROM source_generations WHERE kind = ? AND ref = ?", [&l.kind, &l.r#ref], |r| r.get(0)).optional()?.unwrap_or(0))
}

impl Secrets {
    /// A product gave `kind ref` another credential itself (a password reset): every folder that
    /// links it live moves its digest now, on every node, instead of within [`LIVE_FP_TTL`]. A leak
    /// of the one before is over.
    pub fn source_changed(&self, kind: &str, r#ref: &str) -> Result<()> {
        self.source_moves(kind, r#ref, true)
    }

    /// [`Secrets::source_changed`] when its credential may be the one it had (a restore, a rotation
    /// that failed midway): a leak of it stays open.
    pub fn source_may_have_changed(&self, kind: &str, r#ref: &str) -> Result<()> {
        self.source_moves(kind, r#ref, false)
    }

    fn source_moves(&self, kind: &str, r#ref: &str, new: bool) -> Result<()> {
        let prefix = format!("\0{kind}\0{ref}\0", ref = r#ref);
        for (_, v) in self.live_fps.0.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().filter(|(k, _)| k.contains(&prefix)) {
            v.0 = None;
        }
        self.db.write(|c| {
            if !new {
                crate::leak_alerts::carry(c, kind, r#ref)?;
            }
            c.execute(
                "INSERT INTO source_generations (kind, ref, generation) VALUES (?, ?, 1) ON CONFLICT (kind, ref) DO UPDATE SET generation = source_generations.generation + 1",
                [kind, r#ref],
            )?;
            // The syncs of projects that link it check their digests next.
            Ok::<_, Error>(crate::syncs::due_for_source(c, kind, r#ref)?)
        })?;
        Ok(())
    }

    /// Expire every live link's fingerprint (tests: the next digest asks the products; their last
    /// fingerprints stay for one that doesn't answer).
    #[doc(hidden)]
    pub fn forget_live_fingerprints(&self) {
        for v in self.live_fps.0.lock().unwrap_or_else(|e| e.into_inner()).values_mut() {
            v.0 = None;
        }
    }

    /// The fingerprint of a live link's value as its product answers now (or a marker when it's
    /// not this project's any more, or doesn't answer).
    /// `members`: the project's linkable resources, `None` when they couldn't be read (then nothing
    /// counts as gone: a passing error mustn't move every digest).
    /// `generation`: the resource's, read before its product is asked. A fingerprint read anew is
    /// stored with it for leak matching when this node hasn't stored that one yet: read first, a
    /// rotation in between leaves the new value under the old generation, which matching skips,
    /// never the old value under the new one.
    /// A live link's mark in a digest: `lapsed` once whoever wrote it may no longer do what it
    /// reads ([`Secrets::linker_reaches`]: a read refuses it then, so its digest moves and a
    /// watcher, `roll run --watch` or a sync, sees the change, and the resource isn't read on their
    /// behalf); else its value's fingerprint ([`Secrets::live_fp`]).
    #[allow(clippy::too_many_arguments)]
    fn live_mark(&self, project: &str, dek: &Dek, l: &Link, by: &str, generation: i64, members: Option<&BTreeSet<(String, String)>>, reads: &mut crate::links::ReadMemo) -> Result<String> {
        if !self.linker_reaches(by, l)? {
            return Ok("lapsed".into());
        }
        Ok(self.live_fp(project, dek, l, generation, members, reads))
    }

    fn live_fp(&self, project: &str, dek: &Dek, l: &Link, generation: i64, members: Option<&BTreeSet<(String, String)>>, reads: &mut crate::links::ReadMemo) -> String {
        if members.is_some_and(|m| !m.contains(&(l.kind.clone(), l.r#ref.clone()))) {
            return "gone".into();
        }
        let key = format!("{project}\0{}\0{}\0{}\0{}", l.kind, l.r#ref, l.field, json(&l.options));
        let now = std::time::Instant::now();
        let lock = || self.live_fps.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((Some(at), fp, _)) = lock().get(&key)
            && now.duration_since(*at) < LIVE_FP_TTL
        {
            return fp.clone();
        }
        let fp = match self.provider_for(&l.kind, &l.r#ref).and_then(|p| p.read_in(&l.r#ref, &l.field, l, reads)) {
            Ok(v) => dek.fingerprint(v.expose()),
            // A product that doesn't answer for a moment (an owner handing over, a timeout) leaves
            // the digest as it was: flipping it would redeploy apps and push syncs twice. Its
            // last fingerprint stays, however old, and the next digest asks again.
            Err(_) => return lock().get(&key).map(|(_, fp, _)| fp.clone()).unwrap_or_else(|| "unreadable".into()),
        };
        let stored = lock().get(&key).and_then(|(_, was, at)| at.filter(|_| *was == fp));
        let mut kept = stored.filter(|g| *g == generation);
        if kept.is_none() {
            match self.db.write(|c| {
                c.execute(
                    "INSERT INTO live_fingerprints (project_id, kind, ref, field, options, generation, fp) VALUES (?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT (project_id, kind, ref, field, options) DO UPDATE SET generation = excluded.generation, fp = excluded.fp
                     WHERE live_fingerprints.generation <= excluded.generation",
                    code_sql::params![project, l.kind, l.r#ref, l.field, json(&l.options), generation, fp],
                )
            }) {
                Ok(_) => kept = Some(generation),
                // Only leak matching reads it: the digest goes on.
                Err(e) => tracing::warn!(%project, kind = %l.kind, r#ref = %l.r#ref, "keeping a live link's fingerprint for leak matching failed: {e}"),
            }
        }
        let mut m = lock();
        if m.len() >= 10_000 {
            m.retain(|_, (at, _, _)| at.is_some_and(|at| now.duration_since(at) < LIVE_FP_TTL));
            if m.len() >= 10_000 {
                m.clear();
            }
        }
        m.insert(key, (Some(now), fp.clone(), kept));
        fp
    }
}

/// Value reads a principal may make in a minute across every node unless the operator says otherwise
/// (`ROLL_SECRETS_READS_PER_MINUTE`), as Vault's rate-limit quotas: a token or a person in a loop is
/// told to slow down (429) before it decrypts, audits and issues without end. roll's own runtimes
/// (apps, previews, checks, syncs, workload identities' logins) and the operator aren't held to it.
pub(crate) const READS_PER_MINUTE: u32 = 600;

impl Secrets {
    /// How many reads of values a principal may make in a minute on this node; 0: no limit.
    pub fn set_reads_per_minute(&self, n: u32) {
        self.reads_per_minute.store(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// Count one read of values for `caller`; past the limit in this minute, refused.
    pub(crate) fn read_quota(&self, caller: &Caller) -> Result<()> {
        let max = self.reads_per_minute.load(std::sync::atomic::Ordering::Relaxed);
        if max == 0 || caller.runtime || caller.principal == "operator" {
            return Ok(());
        }
        let minute = self.db.now_ms()? / 60_000;
        // A read region's replica takes no count: each node counts its own (per region, as the
        // design has it, and here per node too).
        if self.db.is_read_only() {
            let mut counts = self.region_reads.lock().unwrap_or_else(|e| e.into_inner());
            if counts.0 != minute {
                *counts = (minute, Default::default());
            }
            let n = counts.1.entry(caller.principal.clone()).or_default();
            *n = n.saturating_add(1);
            if *n > max {
                return Err(Error::TooMany(format!("more than {max} reads of values a minute: slow down, or cache them (watches follow the digest)")));
            }
            return Ok(());
        }
        // Counted in the database every node shares, so a fleet allows the limit, not N times it.
        let n: i64 = self.db.write(|c| {
            c.query_row(
                "INSERT INTO read_counts (principal, minute, n) VALUES (?, ?, 1) ON CONFLICT (principal, minute) DO UPDATE SET n = read_counts.n + 1 RETURNING n",
                params![caller.principal, minute],
                |r| r.get(0),
            )
        })?;
        if n > max as i64 {
            return Err(Error::TooMany(format!("more than {max} reads of values a minute: slow down, or cache them (watches follow the digest)")));
        }
        Ok(())
    }

    /// Minutes of read counts that have passed (the sweeper).
    pub(crate) fn forget_read_counts(&self) -> Result<()> {
        let minute = self.db.now_ms()? / 60_000;
        self.db.write(|c| c.execute("DELETE FROM read_counts WHERE minute < ?", [minute - 1]))?;
        Ok(())
    }
}

/// Reads of values per principal and minute, for the read quota.
pub(crate) const READS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS read_counts (
    principal TEXT NOT NULL,
    minute INTEGER NOT NULL,
    n INTEGER NOT NULL,
    PRIMARY KEY (principal, minute)
) WITHOUT ROWID;
";

/// Whether a caller whose rule reaches only some keys may `action` `e` of `slug:path`'s view: its
/// key there, and, through an import or the base, in the folder it comes from too (another
/// project's share stands in for access there).
fn keeps(caller: &Caller, action: Action, project: &str, slug: &str, path: &str, e: &Entry) -> bool {
    let k = e.row.key.as_str();
    caller.allows(action, &Scope::at(project, slug, path).key(k)) && (e.row.project_id != project || (e.env == slug && e.row.path == path) || caller.allows(action, &Scope::at(project, &e.env, &e.row.path).key(k)))
}

impl Secrets {
    /// The effective entries of a folder; `shared` leaves out the caller's personal values.
    /// Imports and the base show through only where the caller may `action` them.
    pub(crate) fn view(&self, project: &str, slug: &str, path: &str, caller: &Caller, shared: bool, action: Action) -> Result<Vec<Entry>> {
        self.view_of(project, slug, path, caller, shared, action, None)
    }

    /// [`Secrets::view`] of one key: its effective entry, if any (a few indexed rows, however
    /// large the folder).
    pub(crate) fn view_key(&self, project: &str, slug: &str, path: &str, key: &str, caller: &Caller) -> Result<Option<Entry>> {
        Ok(self.view_of(project, slug, path, caller, false, Action::Reveal, Some(key))?.into_iter().find(|e| e.row.key == key))
    }

    #[allow(clippy::too_many_arguments)]
    fn view_of(&self, project: &str, slug: &str, path: &str, caller: &Caller, shared: bool, action: Action, only: Option<&str>) -> Result<Vec<Entry>> {
        let owner = caller.owner().filter(|_| !shared);
        // Key by key: what a rule limited to some keys reaches is kept below.
        let through = |e: &str, p: &str| caller.allows(action, &Scope::at(project, e, p).by_key());
        let passes = |p: &str, e: &str, at: &str| caller.passes_freeze(p, e, at);
        let pass: Pass<'_> = (action == Action::Reveal).then_some(&passes);
        let dead = self.dead(project)?;
        let entries = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            view_in(c, &env, path, owner, &through, pass, caller.grants.untrusted(), ROW_COLUMNS, only, 0, &mut HashSet::new(), &dead)
        })?;
        // Every value a reveal hands out comes from here: a session's step-up is asked of the
        // folder's environment and of each one a value shows through from (an import, the base,
        // another project's share, a reference's folder), so none reveals a guarded value.
        if action == Action::Reveal {
            caller.need_fresh(project, Some(slug), "revealing values")?;
            let mut from: Vec<(&str, &str)> = entries.iter().map(|e| (e.row.project_id.as_str(), e.env.as_str())).filter(|&(p, e)| (p, e) != (project, slug)).collect();
            from.sort_unstable();
            from.dedup();
            for (p, e) in from {
                caller.need_fresh(p, Some(e), "revealing values that come from another environment")?;
            }
        }
        let entries = unguarded(caller, action, project, entries);
        if !caller.grants.limits_keys() {
            return Ok(entries);
        }
        Ok(entries.into_iter().filter(|e| keeps(caller, action, project, slug, path, e)).collect())
    }

    /// Refused when a guardrail keeps from `caller` any value a reader of `slug:path`'s `keys` (every
    /// key when none) gets: the folder's own, an import's, the base's, or what one references,
    /// however far. For what sends values on later as its maker (a sync), when no guardrail is
    /// asked any more.
    pub(crate) fn kept_values(&self, project: &str, slug: &str, path: &str, keys: Option<&[String]>, caller: &Caller) -> Result<()> {
        if caller.grants.guarded().is_none() {
            return Ok(());
        }
        let here = Scope::at(project, slug, path);
        match keys {
            None => caller.kept(Action::Reveal, &here)?,
            Some(ks) => ks.iter().try_for_each(|k| caller.kept(Action::Reveal, &here.key(k)))?,
        }
        let dek = self.project(project)?;
        let dead = self.dead(project)?;
        // Whatever shows through, whoever may read it: it's what the reader later gets.
        let any = |_: &str, _: &str| true;
        let view = |env: &str, at: &str, only: Option<&str>| {
            let found = self.db.read(|c| view_in(c, &envs::by_slug(c, project, env)?, at, None, &any, None, false, ROW_COLUMNS, only, 0, &mut HashSet::new(), &dead));
            match found {
                // A reference to an environment that isn't there reaches nothing.
                Err(Error::NotFound(_)) => Ok(vec![]),
                found => found,
            }
        };
        let mut todo = view(slug, path, None)?;
        todo.retain(|e| keys.is_none_or(|ks| ks.contains(&e.row.key)));
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(e) = todo.pop() {
            if !seen.insert(e.row.id.clone()) {
                continue;
            }
            caller.kept(Action::Reveal, &Scope::at(&e.row.project_id, &e.env, &e.row.path).key(&e.row.key))?;
            for display in e.row.references(&dek, project) {
                let Some(r) = refs::refs(&format!("${{{display}}}")).into_iter().next() else { continue };
                let (env, at) = match &r.env {
                    None => (e.env.as_str(), e.row.path.as_str()),
                    Some(x) => (x.as_str(), r.path.as_str()),
                };
                caller.kept(Action::Reveal, &Scope::at(project, env, at).key(&r.key))?;
                todo.extend(view(env, at, Some(&r.key))?);
            }
        }
        Ok(())
    }

    /// [`Secrets::kept_values`] of every folder of `base`: what an environment made on it shows.
    pub(crate) fn kept_base(&self, project: &str, base: &str, caller: &Caller) -> Result<()> {
        if caller.grants.guarded().is_none() {
            return Ok(());
        }
        caller.kept_base(project, base)?;
        let folders: Vec<String> = self.db.read(|c| {
            let env = envs::by_slug(c, project, base)?;
            Ok::<_, Error>(c.query("SELECT path FROM secrets WHERE env_id = ? UNION SELECT path FROM imports WHERE env_id = ?", [&env.id, &env.id], |r| r.get::<_, String>(0))?)
        })?;
        folders.iter().try_for_each(|f| self.kept_values(project, base, f, None, caller))
    }

    /// `e` as the API shows it. Its fingerprint only to a caller who may reveal it: a writer
    /// could otherwise test guesses against values it can't read.
    fn secret_of(&self, dek: &Dek, project: &str, e: Entry, caller: &Caller) -> Secret {
        let reveal = caller.sees(project, &e.env, &e.row.path, &e.row.tags);
        let fp = if reveal { e.row.fp.clone() } else { String::new() };
        let references = e.row.references(dek, project);
        // Configuration (`names::PLAIN`) is never weak.
        let plain = names::plain(&e.row.tags);
        Secret {
            id: e.row.id,
            key: e.row.key,
            path: e.row.path,
            kind: if e.row.owner.is_empty() { SecretType::Shared } else { SecretType::Personal },
            version: e.row.version,
            comment: e.row.comment,
            tags: e.row.tags,
            link: e.row.link,
            fp,
            references,
            updated_at: e.row.updated_at,
            updated_by: e.row.updated_by,
            source: e.source,
            overridden: e.overridden,
            expires_at: e.row.expires_at,
            weak: if reveal && !plain { e.row.weak } else { None },
            decoy: None,
            hosts: None,
        }
    }

    /// The project's admins see which of `list` are decoys.
    fn mark_decoys(&self, project: &str, list: &mut [Secret], caller: &Caller) -> Result<()> {
        if !list.is_empty() {
            let bound = self.bindings(project)?;
            for s in list.iter_mut() {
                s.hosts = bound.get(&s.id).cloned();
            }
        }
        if list.is_empty() || !self.sees_decoys(project, caller) {
            return Ok(());
        }
        let decoys = self.decoys_of(project)?;
        for s in list.iter_mut() {
            s.decoy = decoys.get(&s.id).cloned();
        }
        Ok(())
    }

    /// A folder's effective secrets, without values.
    pub fn secrets(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<Vec<Secret>> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, slug, &path).by_key())?;
        let dek = self.project(project)?;
        let mut entries = self.view(project, slug, &path, caller, false, Action::Read)?;
        // The caller's own overrides come with the shared rows they replace (`overridden`), just
        // before them: its comment, tags and version stay in sight and editable (Infisical's
        // personal-override view).
        if entries.iter().any(|e| !e.row.owner.is_empty()) {
            let mut shared: HashMap<String, Entry> = self.view(project, slug, &path, caller, true, Action::Read)?.into_iter().map(|e| (e.row.key.clone(), e)).collect();
            entries = entries
                .into_iter()
                .flat_map(|mut e| {
                    let under = if e.row.owner.is_empty() { None } else { shared.remove(&e.row.key) };
                    e.overridden = false;
                    under.map(|s| Entry { overridden: true, ..s }).into_iter().chain([e])
                })
                .collect();
        }
        let mut list: Vec<Secret> = entries.into_iter().map(|e| self.secret_of(&dek, project, e, caller)).collect();
        self.mark_decoys(project, &mut list, caller)?;
        Ok(list)
    }

    /// One effective secret, without its value. `kind`: the shared one or the caller's personal
    /// one (default: whichever the caller reads).
    pub fn secret(&self, project: &str, slug: &str, path: &str, key: &str, kind: Option<SecretType>, caller: &Caller) -> Result<Secret> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, slug, &path).key(key))?;
        let dek = self.project(project)?;
        let entries = self.view(project, slug, &path, caller, kind == Some(SecretType::Shared), Action::Read)?;
        let e = entries.into_iter().find(|e| e.row.key == key).ok_or_else(|| Error::NotFound(format!("no secret {key} in {slug}:{path}")))?;
        if kind == Some(SecretType::Personal) && e.row.owner.is_empty() {
            return Err(Error::NotFound(format!("no personal value of {key} in {slug}:{path}")));
        }
        let mut one = [self.secret_of(&dek, project, e, caller)];
        self.mark_decoys(project, &mut one, caller)?;
        let [one] = one;
        Ok(one)
    }

    /// One secret's value, resolved unless `resolve` is false. Audited. One that doesn't resolve is
    /// an error naming it and why, never an empty text; one saved empty is its value.
    pub fn reveal(&self, project: &str, slug: &str, path: &str, key: &str, resolve: bool, caller: &Caller) -> Result<Value> {
        let path = names::path(path)?;
        // Its approved reveal is used last, once the value is there to hand out (`entry_value`):
        // a 429, a sensitive key or a missing one leaves it unused.
        caller.need_unspent(Action::Reveal, &Scope::at(project, slug, &path).key(key))?;
        self.read_quota(caller)?;
        let narrowed = self.caller_for(project, slug, caller)?;
        let (v, problems, leases) = self.reveal_entry(project, slug, &path, key, resolve, &narrowed)?;
        if let Some(p) = problems.first() {
            // No value handed out, so nothing the read issued may outlive it.
            for lease in &leases {
                self.revoke_leases_where("id = ?", lease);
            }
            return Err(Error::Conflict("unresolved", format!("{key} didn't resolve: {}", p.problem)));
        }
        self.audit_read(project, &narrowed, "secrets.reveal", Some(slug), Some(&path), &[key.to_string()], &format!("revealed {key}{}", lease_note(&leases)))?;
        Ok(v)
    }

    /// One secret's value for a reveal-like read, unaudited (the caller audits it): `caller` is
    /// already narrowed ([`Secrets::caller_for`]) and `path` normalized. A sensitive key is a
    /// runtime's only. Also answers the leases the read issued.
    pub(crate) fn reveal_entry(&self, project: &str, slug: &str, path: &str, key: &str, resolve: bool, caller: &Caller) -> Result<(Value, Vec<Problem>, Vec<String>)> {
        self.entry_value(project, slug, path, key, resolve, caller, Action::Reveal).map(|(_, v, problems, leases)| (v, problems, leases))
    }

    /// [`Secrets::reveal_entry`] over the keys `action` reaches, with the row's id (where the
    /// value is stored, which may be a base or another project's folder). Anything but `Reveal` is
    /// for a check that never hands the value out (a TOTP verify answers only whether a code
    /// matches), so a sensitive key's value is used there too.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn entry_value(&self, project: &str, slug: &str, path: &str, key: &str, resolve: bool, caller: &Caller, action: Action) -> Result<(Stored, Value, Vec<Problem>, Vec<String>)> {
        let dek = self.project(project)?;
        crate::metrics::Counters::add(&self.counters.reads, 1);
        let entries = self.view(project, slug, path, caller, false, action)?;
        let Some(e) = entries.iter().find(|e| e.row.key == key) else {
            // Another place's key that shows through here, which a guardrail keeps: said in its words.
            let behind = if caller.grants.guarded().is_some() { self.view(project, slug, path, caller, false, Action::Read)? } else { vec![] };
            if let Some(e) = behind.iter().find(|e| e.row.key == key) {
                caller.kept(action, &Scope::at(&e.row.project_id, &e.env, &e.row.path).key(key))?;
            }
            return Err(Error::NotFound(format!("no secret {key} in {slug}:{path}")));
        };
        if action == Action::Reveal && names::sensitive(&e.row.tags) && !caller.runtime {
            return Err(Error::Forbidden(format!("{key} is sensitive: its value reaches only roll's runtimes and syncs, never a person or a token")));
        }
        let mut r = Resolver::new(self, project, slug, &dek, caller, resolve, &caller.principal)?;
        r.reveals = action == Action::Reveal;
        if let Some(l) = r.followed(e) {
            return Err(Error::Conflict("followed", format!("{key} {}", followed_problem(&l))));
        }
        if let Some(p) = r.approval_needed(e)? {
            return Err(Error::RevealApprovalRequired(p));
        }
        let (v, problem) = r.entry(e);
        let leases = r.finish(slug)?;
        let stored = Stored { id: e.row.id.clone(), project: e.row.project_id.clone(), environment: e.env.clone(), path: e.row.path.clone(), version: e.row.version, fp: e.row.fp.clone() };
        Ok((stored, v, problem.into_iter().map(|p| Problem { key: key.into(), problem: p }).collect(), leases))
    }

    /// Where `key` comes from for another roll product (`consumers.rs`), and the caller it reads
    /// as, deciding everything but the value (so the digest gives the answer the resolve would):
    /// `caller` (a runtime consumer), or with `untrusted` the caller checks, sandboxes and
    /// previews resolve as (`Secrets::untrusted`, not a runtime), narrowed again for an untrusted
    /// ephemeral environment (`caller_for`). What only a protected environment holds is refused as
    /// protected, a sensitive key for a reader that isn't a runtime, and a dynamic credential.
    /// With `placeholders`, a key bound to hosts is answered with its binding, sensitive or not:
    /// the resolve then gives a placeholder. `opt_in`: a one-off read for a fixed host
    /// ([`Secrets::use_once`]) also reads a sensitive key that carries this tag (its folder admin's
    /// opt-in for that use), unless the resource is an untrusted copy.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn consumer_entry(&self, project: &str, slug: &str, path: &str, key: &str, caller: &Caller, untrusted: bool, placeholders: bool, opt_in: Option<&str>) -> std::result::Result<(Caller, Entry, Option<crate::placeholders::Hosts>), crate::consumers::Refusal> {
        use crate::consumers::Refusal;
        let missing = |e: Error| match e {
            Error::NotFound(m) => Refusal::NoSuchKey(m),
            e => Refusal::Failed(e),
        };
        let reader = if untrusted { self.untrusted(project, caller)?.not_runtime() } else { caller.clone() };
        let narrowed = self.caller_for(project, slug, &reader).map_err(missing)?;
        let why = if untrusted { format!("{} is an untrusted copy", caller.principal.split(" (").next().unwrap_or_default()) } else { format!("{slug} is an ephemeral environment that isn't trusted") };
        // Read as whoever chose the reference (`Secrets::resolve_as`): never a runtime.
        let not_runtime = match &caller.maker {
            Some(maker) if !caller.runtime => format!("{maker} chose the reference, and a person's or a token's choice never reads a sensitive key (an operator-written target does)"),
            _ => why.clone(),
        };
        if !narrowed.allows(Action::Reveal, &Scope::at(project, slug, path).key(key)) {
            return Err(Refusal::Protected(format!("{slug} is a protected environment, and {why}")));
        }
        let entries = self.view(project, slug, path, &narrowed, false, Action::Reveal).map_err(missing)?;
        let Some(e) = entries.into_iter().find(|e| e.row.key == key) else {
            // Set, but only through a protected environment this reader may not read.
            let through_protected = self.view(project, slug, path, caller, false, Action::Reveal).is_ok_and(|all| all.iter().any(|e| e.row.key == key));
            return Err(if through_protected {
                Refusal::Protected(format!("{key} in {slug} comes from a protected environment, and {why}"))
            } else {
                Refusal::NoSuchKey(format!("no secret {key} in {slug}:{path}"))
            });
        };
        let dynamic = e.row.link.as_ref().is_some_and(|l| l.mode == Mode::Dynamic);
        // A sensitive key's placeholder only for a reader that could read it, or by the binding's
        // opt-in; never for a value holding a reference.
        let bound = if placeholders && !dynamic { self.binding(&e.row.id)?.filter(|b| b.admits(&e.row.tags, narrowed.runtime)) } else { None };
        if bound.is_some() {
            let dek = self.project(project)?;
            if crate::placeholders::holds_reference(&dek, &e.row.project_id, &e.row.id, e.row.version, e.row.refs.as_deref(), e.row.value.as_deref()) {
                return Err(Refusal::Unusable(format!("{key} holds a ${{…}} reference: a placeholder stands only for a literal value")));
            }
        }
        let opted = opt_in.filter(|_| !untrusted);
        if bound.is_none() && names::sensitive(&e.row.tags) && !narrowed.runtime && !opted.is_some_and(|t| e.row.tags.iter().any(|x| x == t)) {
            if let Some(t) = opted {
                return Err(Refusal::Unusable(format!("{key} is sensitive, and its folder's admin hasn't opted it in for this use (the tag {t})")));
            }
            let why = if untrusted || caller.runtime { why } else { not_runtime };
            return Err(Refusal::Unusable(format!("{key} is sensitive, and {why}: only a trusted runtime reads it")));
        }
        if dynamic {
            return Err(Refusal::Unusable(format!("{key} is a dynamic credential, which ends with its lease: link it as managed or live for another product")));
        }
        Ok((narrowed, e, bound))
    }

    /// One key's value for another roll product, read as [`Secrets::consumer_entry`] decides:
    /// audited as `secrets.resolve` by `caller` (the resource asking), no dynamic credential.
    /// A key bound to hosts, for a resource that asks for placeholders, is answered as one; for a
    /// reference a person chose ([`Secrets::resolve_as`]), its swaps re-check that person. `once`:
    /// a read for one request ([`Secrets::use_once`]), audited as `secrets.use` by that request's
    /// caller, for its purpose, instead.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_one(&self, project: &str, slug: &str, path: &str, key: &str, caller: &Caller, untrusted: bool, resource: &crate::consumers::ResourceRef, once: Option<Once<'_>>) -> std::result::Result<crate::consumers::Resolved, crate::consumers::Refusal> {
        use crate::consumers::{Refusal, Resolved};
        let (narrowed, e, bound) = self.consumer_entry(project, slug, path, key, caller, untrusted, resource.wants_placeholders(), once.and_then(|o| o.to.map(|_| o.opt_in)))?;
        let consumer = &caller.principal;
        let chosen = caller.maker.as_ref().map(|m| format!(", for {m} (who chose it)")).unwrap_or_default();
        if let Some(b) = bound {
            let env_id = self.db.read(|c| envs::by_slug(c, project, slug))?.id;
            let how = crate::placeholders::Issue { consumer, issued_by: consumer, maker: caller.maker.as_deref(), resource: Some(resource), untrusted, minutes: None };
            let (token, p) = self.issue_placeholders(project, &env_id, path, &[(key.to_string(), e.row.id.clone(), b)], &how)?.pop().ok_or_else(|| Refusal::Failed(Error::Internal("no placeholder was issued".into())))?;
            self.audit_now(project, &narrowed, "secrets.resolve", Some(slug), Some(path), &[key.to_string()], &format!("resolved {key} for {consumer}{chosen} as a placeholder"));
            return Ok(Resolved { value: token, version: e.row.version, expires_at: e.row.expires_at, placeholder: Some(p) });
        }
        let dek = self.project(project)?;
        let mut r = Resolver::new(self, project, slug, &dek, &narrowed, true, consumer)?;
        r.no_dynamic = true;
        r.withhold_bound = resource.wants_placeholders();
        // Past `consumer_entry`, a sensitive key a reader that isn't a runtime asked for was opted in.
        r.opted_in = once.is_some() && names::sensitive(&e.row.tags) && !narrowed.runtime;
        let (value, problem) = r.entry(&e);
        let through = r.through_bound(&e).map(str::to_string);
        r.finish(slug)?;
        if let Some(b) = through {
            return Err(Refusal::Unusable(format!("{key} references {b}, which is bound to hosts: bind {key} to them too, or reference it differently")));
        }
        if let Some(p) = problem {
            return Err(Refusal::Unusable(format!("{key} doesn't resolve: {p}")));
        }
        let audited = match once {
            Some(Once { by, use_id, purpose, to, .. }) => {
                let to = match to {
                    Some(t) if names::sensitive(&e.row.tags) => format!(", a sensitive key, opted in for {use_id}, sent only to {t}"),
                    Some(t) => format!(", sent only to {t}"),
                    None => String::new(),
                };
                self.audit_read(project, by, "secrets.use", Some(slug), Some(path), &[key.to_string()], &format!("used {key} once for {} ({purpose}), as {}{to}", resource.consumer(), by.made_by()))
            }
            None => self.audit_read(project, &narrowed, "secrets.resolve", Some(slug), Some(path), &[key.to_string()], &format!("resolved {key} for {consumer}{chosen}")),
        };
        audited.map_err(Refusal::Failed)?;
        Ok(Resolved { value, version: e.row.version, expires_at: e.row.expires_at, placeholder: None })
    }

    /// Every effective value of a folder (`…/values`, `roll run`, an app's start). Audited as
    /// `action` by `consumer`.
    pub fn values(&self, project: &str, slug: &str, path: &str, resolve: bool, consumer: Option<&str>, caller: &Caller) -> Result<Values> {
        self.values_for(project, slug, path, resolve, consumer, true, caller)
    }

    /// [`Secrets::values`], with `dynamic: false` for a reader that can't renew a lease (External
    /// Secrets Operator, a cron): a dynamic key is left out (and named in `dynamic`) instead of
    /// issuing a fresh credential each read.
    #[allow(clippy::too_many_arguments)]
    pub fn values_for(&self, project: &str, slug: &str, path: &str, resolve: bool, consumer: Option<&str>, dynamic: bool, caller: &Caller) -> Result<Values> {
        self.values_inner(project, slug, path, resolve, consumer, dynamic, Bound::Values, caller)
    }

    /// [`Secrets::values_for`] (resolved) for `consumer`, with every key bound to hosts left out
    /// before anything of it is decrypted or audited, and so is any key whose value references one
    /// (a problem naming both, and in `withheld`): a consumer whose placeholders can't be issued
    /// (its maker can't reveal there any more) still never gets a bound key's value.
    pub fn values_without_bound(&self, project: &str, slug: &str, path: &str, consumer: &str, dynamic: bool, caller: &Caller) -> Result<Values> {
        self.values_inner(project, slug, path, true, Some(consumer), dynamic, Bound::Withheld, caller)
    }

    /// A folder as `consumer`'s runtime reads it (shared values only, never the caller's personal
    /// ones), with `caller`'s rights: what another product may show `caller` of the values it gave
    /// `consumer` (roll apps' reveal, shell and job output). Its base, imports and references read
    /// only as far as `caller` may reveal; what stays out is missing or a problem. `runtime`: a
    /// sensitive value too (a shell sees the container's environment). No dynamic credential is
    /// issued. Audited as an export by `<consumer> (shown to <caller>)`.
    pub fn values_seen_by(&self, project: &str, slug: &str, path: &str, consumer: &str, runtime: bool, caller: &Caller) -> Result<Values> {
        // Named for both, with a `:` so it reads no person's own overrides (`Caller::personal`).
        // Shown in the person's own request: their step-up and approved reveals still ask.
        let mut seen = caller.clone().shown_as(format!("{consumer} (shown to {})", caller.made_by()));
        seen.runtime = runtime;
        self.values_inner(project, slug, path, true, None, false, Bound::Values, &seen)
    }

    /// [`Secrets::values_for`] (resolved) for `consumer`, with every key bound to hosts answered
    /// as a placeholder (docs/secrets.md, "Using a key without seeing it"). Not a sensitive key's
    /// for a reader that couldn't read it, unless its binding opts in; not a key whose value holds
    /// a reference (left out, as a problem). A key whose value references a bound key is left out
    /// too, as a problem naming both: a reference never carries a bound key's value. An in-process
    /// consumer (`sandbox:…`, `preview:…`) names who made it in `ask.maker`: its placeholders swap
    /// only while they may reveal here.
    #[allow(clippy::too_many_arguments)]
    pub fn values_with_placeholders(&self, project: &str, slug: &str, path: &str, consumer: &str, dynamic: bool, ask: crate::placeholders::Ask<'_>, caller: &Caller) -> Result<Values> {
        if caller.principal.starts_with("identity:") {
            return Err(Error::BadRequest("a workload identity's login can't take placeholders: they'd outlive its token".into()));
        }
        let in_process = caller.principal != "operator" && !caller.principal.starts_with("token:") && !crate::access::is_person(&caller.principal);
        match ask.maker {
            None if in_process => return Err(Error::BadRequest(format!("{} is an in-process consumer: name who made it (a sandbox's secrets_by, a preview rule's writer) to take placeholders", caller.principal))),
            Some(m) => {
                let at = names::path(path)?;
                self.maker_may(m, project, slug, &at, caller.grants.untrusted()).map_err(|r| match r {
                    crate::proxy::Refusal::MakerUnreachable(m) => Error::MakerUnreachable(m),
                    r => Error::Forbidden(r.to_string()),
                })?;
            }
            None => {}
        }
        self.values_inner(project, slug, path, true, Some(consumer), dynamic, Bound::Placeholders(ask), caller)
    }

    #[allow(clippy::too_many_arguments)]
    fn values_inner(&self, project: &str, slug: &str, path: &str, resolve: bool, consumer: Option<&str>, dynamic: bool, how: Bound<'_>, caller: &Caller) -> Result<Values> {
        let ph = match how {
            Bound::Placeholders(ask) => Some(ask),
            _ => None,
        };
        let path = names::path(path)?;
        let at = Scope::at(project, slug, &path).by_key();
        caller.need_unspent(Action::Reveal, &at)?;
        self.read_quota(caller)?;
        // The folder's approved reveal, used once the quota let the read through: each value's
        // check below then finds it used by this call.
        caller.spend_reveal(&at)?;
        let (narrowed, unheld) = self.narrowed_for(project, slug, caller)?;
        let asked = caller;
        let caller = &narrowed;
        let dek = self.project(project)?;
        crate::metrics::Counters::add(&self.counters.reads, 1);
        let entries = self.view(project, slug, &path, caller, false, Action::Reveal)?;
        let who = consumer.unwrap_or(&caller.principal).to_string();
        let mut r = Resolver::new(self, project, slug, &dek, caller, resolve, &who)?;
        // Code nobody vetted (a check, a sandbox, an untrusted preview) never gets a dynamic
        // credential, whatever it asks: a GitHub App token, an AWS session or a database login
        // would act for the project until its lease ends.
        // Left out and named in `dynamic` (not a problem) for code nobody vetted too.
        let dynamic = dynamic && !caller.grants.untrusted();
        r.no_dynamic = r.no_dynamic || !dynamic;
        // A bound key's value never leaves through a reference to it either.
        r.withhold_bound = !matches!(how, Bound::Values);
        let mut values = BTreeMap::new();
        let mut problems = vec![];
        let mut withheld = vec![];
        let mut bound_out = vec![];
        let mut sensitive = vec![];
        // Set, but not in this answer (withheld, or dynamic under `dynamic=false`): not missing.
        let mut left_out = vec![];
        let mut followed = vec![];
        let bound = match how {
            Bound::Values => HashMap::new(),
            _ => self.bindings(project)?,
        };
        let mut to_issue = vec![];
        for e in &entries {
            // First: nothing of the parent's is read, issued or decrypted for it.
            if let Some(l) = r.followed(e) {
                followed.push(Followed { name: e.row.key.clone(), kind: l.kind, parent: l.r#ref, field: l.field });
                left_out.push(e.row.key.clone());
                continue;
            }
            // A sharing project's key has its binding there.
            if matches!(how, Bound::Withheld) && (bound.contains_key(&e.row.id) || (e.row.project_id != project && !matches!(self.binding(&e.row.id), Ok(None)))) {
                bound_out.push(e.row.key.clone());
                left_out.push(e.row.key.clone());
                continue;
            }
            // Bound to hosts: a placeholder, nothing decrypted here. A sensitive key's only for a
            // reader that could read it or by the binding's opt-in (else withheld below); never a
            // value holding a reference, which would carry another key's value to the hosts.
            let bound_here = bound.get(&e.row.id).filter(|b| e.row.link.as_ref().is_none_or(|l| l.mode != Mode::Dynamic) && b.admits(&e.row.tags, caller.runtime));
            if let Some(b) = bound_here {
                if crate::placeholders::holds_reference(&dek, &e.row.project_id, &e.row.id, e.row.version, e.row.refs.as_deref(), e.row.value.as_deref()) {
                    problems.push(Problem { key: e.row.key.clone(), problem: "holds a ${…} reference: a placeholder stands only for a literal value".into() });
                    left_out.push(e.row.key.clone());
                } else {
                    to_issue.push((e.row.key.clone(), e.row.id.clone(), b.clone()));
                }
                continue;
            }
            if names::sensitive(&e.row.tags) && !caller.runtime {
                withheld.push(e.row.key.clone());
                left_out.push(e.row.key.clone());
                continue;
            }
            if !dynamic && e.row.link.as_ref().is_some_and(|l| l.mode == Mode::Dynamic) {
                left_out.push(e.row.key.clone());
                continue;
            }
            // Where it lives asks for approved reveals, and none covers it: left out, saying why.
            if let Some(p) = r.approval_needed(e)? {
                problems.push(Problem { key: e.row.key.clone(), problem: p });
                left_out.push(e.row.key.clone());
                continue;
            }
            let (v, problem) = r.entry(e);
            if let Some(b) = r.through_bound(e) {
                problems.push(Problem { key: e.row.key.clone(), problem: format!("references {b}, which is bound to hosts: bind {} to them too, or reference it differently", e.row.key) });
                left_out.push(e.row.key.clone());
                // Held back on purpose, like the key it references: its reader tells it from a failure.
                if matches!(how, Bound::Withheld) {
                    withheld.push(e.row.key.clone());
                }
                continue;
            }
            if let Some(p) = problem {
                problems.push(Problem { key: e.row.key.clone(), problem: p });
                left_out.push(e.row.key.clone());
                continue;
            }
            if r.tainted(e) {
                sensitive.push(e.row.key.clone());
            }
            values.insert(e.row.key.clone(), v);
        }
        let lease_ends = r.finish_with_ends(slug)?;
        let leases: Vec<String> = lease_ends.keys().cloned().collect();
        let mut placeholders = vec![];
        if !to_issue.is_empty() {
            let env_id = self.db.read(|c| envs::by_slug(c, project, slug))?.id;
            let how = crate::placeholders::Issue { consumer: &who, issued_by: caller.did(), resource: None, untrusted: caller.grants.untrusted(), minutes: ph.as_ref().and_then(|a| a.minutes), maker: ph.as_ref().and_then(|a| a.maker) };
            for (token, p) in self.issue_placeholders(project, &env_id, &path, &to_issue, &how)? {
                values.insert(p.key.clone(), token);
                placeholders.push(p);
            }
        }
        // A trusted ephemeral environment that reads as an untrusted one (nothing holds its base
        // or a reference into an environment that asks for approved reveals): each key that left
        // out says why, to a person or a token (`roll run` stops on it). Names only, read as the
        // caller would have read them. A runtime (roll apps, previews) reads it as an untrusted
        // one, as it was made to, without failing on what that leaves out.
        if let Some(why) = unheld.as_ref().filter(|_| !asked.runtime) {
            let all = self.view(project, slug, &path, asked, false, Action::Read).unwrap_or_default();
            for e in all.iter().filter(|e| !entries.iter().any(|x| x.row.key == e.row.key)) {
                problems.push(Problem { key: e.row.key.clone(), problem: why.clone() });
                left_out.push(e.row.key.clone());
            }
        }
        // What a guardrail keeps from it (through an import, the base, another project's share):
        // left out, in the guardrail's words. Names only.
        if asked.grants.guarded().is_some() {
            for e in self.view(project, slug, &path, asked, false, Action::Read)? {
                if entries.iter().any(|x| x.row.id == e.row.id) {
                    continue;
                }
                if let Err(Error::PolicyNever(why, _)) = asked.kept(Action::Reveal, &Scope::at(&e.row.project_id, &e.env, &e.row.path).key(&e.row.key)) {
                    problems.push(Problem { key: e.row.key.clone(), problem: why });
                    left_out.push(e.row.key);
                }
            }
        }
        let have: Vec<String> = values.keys().cloned().chain(left_out).collect();
        let here = Scope::at(project, slug, &path);
        for m in self.missing_required(project, &path, &have)?.into_iter().filter(|m| crate::access::reaches(caller, Action::Reveal, &here, &m.key)) {
            problems.push(Problem { key: m.key, problem: format!("required, but {slug} doesn't set it") });
        }
        if resolve {
            let typed: Vec<Problem> = self.type_problems(project, &path, &values)?.into_iter().filter(|t| !problems.iter().any(|p| p.key == t.key)).collect();
            problems.extend(typed);
        }
        let action = if consumer.is_some() { "secrets.resolve" } else { "secrets.export" };
        let keys: Vec<String> = values.keys().cloned().collect();
        let as_placeholders = if placeholders.is_empty() { String::new() } else { format!(", {} as placeholders", placeholders.len()) };
        let summary = match consumer {
            Some(c) => format!("resolved {} for {c}{as_placeholders}{}", crate::write::plural(keys.len(), "value"), lease_note(&leases)),
            None => format!("exported {}{}", crate::write::plural(keys.len(), "value"), lease_note(&leases)),
        };
        self.audit_read(project, caller, action, Some(slug), Some(&path), &keys, &summary)?;
        let ours = |e: &&Entry| !followed.iter().any(|f| f.name == e.row.key);
        let dynamic = entries.iter().filter(ours).filter(|e| e.row.link.as_ref().is_some_and(|l| l.mode == Mode::Dynamic)).map(|e| e.row.key.clone()).collect();
        let links: Vec<Linked> = entries.iter().filter(ours).filter_map(|e| e.row.link.as_ref().map(|l| Linked::of(&e.row.key, l))).collect();
        let linked = links.iter().map(|l| l.name.clone()).collect();
        let plain = entries.iter().filter(ours).filter(|e| names::plain(&e.row.tags) || e.row.link.as_ref().is_some_and(|l| self.plain_field(l))).map(|e| e.row.key.clone()).collect();
        Ok(Values { values, problems, leases, lease_ends, dynamic, linked, links, plain, withheld, bound: bound_out, sensitive, followed, placeholders })
    }

    /// A folder's own values as they were after change `seq` (or at time `at`): what was stored
    /// then, as written. References aren't resolved against the past, and a live or dynamic link
    /// had no stored value, so each is a problem; a purged value is one too. Needs `reveal`, and
    /// is audited like an export.
    pub fn values_at(&self, project: &str, slug: &str, path: &str, seq: Option<i64>, at: Option<i64>, caller: &Caller) -> Result<(i64, Values)> {
        let path = names::path(path)?;
        caller.need(Action::Reveal, &Scope::at(project, slug, &path).by_key())?;
        let dek = self.project(project)?;
        let passes = |p: &str, e: &str, at: &str| caller.passes_freeze(p, e, at);
        let (seq, state, branches) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            unfrozen(c, &env, &path, Some(&passes))?;
            let seq = match (seq, at) {
                (Some(s), None) => s,
                (None, Some(at)) => c.query_row("SELECT COALESCE(MAX(seq), 0) FROM changes WHERE project_id = ? AND at <= ?", params![project, at], |r| r.get(0))?,
                _ => return Err(Error::BadRequest("seq (a change) or at (a time), one of them".into())),
            };
            Ok::<_, Error>((seq, crate::write::state_at(c, &env.id, seq)?, env.branches))
        })?;
        let mut values = BTreeMap::new();
        let mut problems = vec![];
        let mut linked = vec![];
        let mut links = vec![];
        let mut plain = vec![];
        let mut withheld = vec![];
        let mut followed = vec![];
        let here = Scope::at(project, slug, &path);
        for v in state.into_iter().filter(|v| v.owner.is_empty() && v.path == path && crate::access::reaches(caller, Action::Reveal, &here, &v.key)) {
            // Written while its key was sensitive, or before it was tagged: out of reach.
            if !caller.runtime && v.closed {
                withheld.push(v.key);
                continue;
            }
            let link: Option<Link> = v.link.as_deref().and_then(|l| serde_json::from_str(l).ok());
            // A managed link's stored value was the parent's then too.
            if let Some(l) = link.as_ref().filter(|l| follows(&branches, l)) {
                followed.push(Followed { name: v.key, kind: l.kind.clone(), parent: l.r#ref.clone(), field: l.field.clone() });
                continue;
            }
            if let Some(l) = &link {
                linked.push(v.key.clone());
                links.push(Linked::of(&v.key, l));
                if self.plain_field(l) {
                    plain.push(v.key.clone());
                }
            }
            if names::plain(&crate::from_json::<Vec<String>>(&v.tags)) && !plain.contains(&v.key) {
                plain.push(v.key.clone());
            }
            match (&v.value, &link) {
                (Some(ct), _) => {
                    let value = dek.open(&value_aad(project, &v.secret_id, v.version), ct)?;
                    if !refs::refs(value.expose()).is_empty() {
                        problems.push(Problem { key: v.key.clone(), problem: "has references: shown as written then, not resolved".into() });
                    }
                    values.insert(v.key, value);
                }
                (None, _) if v.purged => problems.push(Problem { key: v.key, problem: "its value then was purged".into() }),
                (None, Some(l)) => problems.push(Problem { key: v.key, problem: format!("a {} link: no stored value then", if l.mode == Mode::Dynamic { "dynamic" } else { "live" }) }),
                (None, None) => problems.push(Problem { key: v.key, problem: "no stored value then".into() }),
            }
        }
        let keys: Vec<String> = values.keys().cloned().collect();
        self.audit_read(project, caller, "secrets.export", Some(slug), Some(&path), &keys, &format!("exported {} as of change #{seq}", crate::write::plural(keys.len(), "value")))?;
        Ok((seq, Values { values, problems, leases: vec![], lease_ends: BTreeMap::new(), dynamic: vec![], linked, links, plain, withheld, bound: vec![], sensitive: vec![], followed, placeholders: vec![] }))
    }

    /// What moves when the project's values may have: its change counter and its resources'
    /// rotation generations (a long-polled digest is worked out again only when this moves).
    pub(crate) fn change_marker(&self, project: &str) -> Result<(i64, i64)> {
        self.db.read(|c| {
            let seq: i64 = c.query_row("SELECT seq FROM projects WHERE project_id = ?", [project], |r| r.get(0)).optional()?.unwrap_or(0);
            let generations: i64 = c.query_row("SELECT COALESCE(SUM(generation), 0) FROM source_generations", (), |r| r.get(0))?;
            Ok::<_, Error>((seq, generations))
        })
    }

    /// A digest of a folder's effective secrets (keys, where they come from, versions,
    /// fingerprints, links): it changes when what `values` would return changes, except a live
    /// link's resource rotating. Decrypts nothing, issues nothing, isn't audited: what
    /// `roll run --watch` polls.
    pub fn digest(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<String> {
        Ok(self.digest_of(project, slug, path, caller)?.0)
    }

    /// The digest, and what it can't vouch for: whether reading the folder would issue a dynamic
    /// credential (one of its keys, or a key a reference reaches, links dynamically: the digest
    /// doesn't move when its lease ends). A live link counts its value's fingerprint as its product answers (at most [`LIVE_FP_TTL`] old), so the digest moves
    /// however the credential changed: roll rotating it, a password reset through the product, SQL.
    pub(crate) fn digest_of(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<(String, Unvouched)> {
        let d = self.digested(project, slug, path, caller)?;
        Ok((d.digest.clone(), d.unvouched))
    }

    /// [`Secrets::digest_of`], as computed: with its stamps.
    fn digested(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<std::sync::Arc<Digested>> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, slug, &path).by_key())?;
        // As the values are read: an untrusted ephemeral environment's digest leaves its protected
        // base out, so a deploy compares like with like.
        let narrowed = self.caller_for(project, slug, caller)?;
        let caller = &narrowed;
        let dek = self.project(project)?;
        // A rule limited to some keys: a digest of those keys alone, worked out for this caller
        // each time, never kept beside or taken from another reader's. Where its rules name every
        // key (`key_names`), only those keys' rows are read: 0.15 ms for three keys, not 0.9 ms
        // for a 220-key folder or 11 ms for 2,200.
        // So is one a guardrail holds: what it may reveal isn't what its name says.
        if caller.grants.limits_keys() || caller.grants.guarded().is_some() {
            return Ok(std::sync::Arc::new(self.compute_digest(project, slug, &path, &dek, caller)?));
        }
        // Read first: a digest computed after it reflects at least this state, so one kept with it
        // is never newer than what it vouches for.
        let dead = self.dead(project)?;
        let state = self.db.read(|c| digest_state(c, project, &dead))?;
        let person = caller.owner().unwrap_or_default().to_string();
        let key = ((project.to_string(), slug.to_string(), path.clone(), person, caller.grants.untrusted()), caller.principal.clone());
        if let Some(d) = self.digests.get(&key, &state)
            && self.still(project, &dek, &d, caller)?
        {
            return Ok(d);
        }
        // The first digest after a change: computed once for every reader of the view who gets
        // the same answers (a rollout's pods), one at a time while none of this state is kept.
        let flight = self.digests.flight(&key.0);
        let mut held = None;
        loop {
            match self.reuse(project, &dek, &key, &state, caller)? {
                Reuse::Took(out) => return Ok(out),
                Reuse::Nothing if held.is_none() => held = Some(flight.hold()),
                // The one computing it kept nothing: this one computes it, still holding.
                Reuse::Nothing => break,
                // Others' answers only: computed beside theirs, not after them.
                Reuse::Others => {
                    held = None;
                    break;
                }
            }
        }
        let d = std::sync::Arc::new(self.compute_digest(project, slug, &path, &dek, caller)?);
        if d.keep {
            self.digests.put(key, state, d.clone());
        }
        drop(held);
        Ok(d)
    }

    /// Another reader's digest of `key`'s view at `state`, taken where `caller` gets the same
    /// answers to everything it depended on ([`Secrets::still`]).
    fn reuse(&self, project: &str, dek: &Dek, key: &DigestKey, state: &str, caller: &Caller) -> Result<Reuse> {
        let shared = self.digests.shared(&key.0, state);
        if shared.is_empty() {
            return Ok(Reuse::Nothing);
        }
        for d in shared {
            if self.still(project, dek, &d, caller)? {
                self.digests.put(key.clone(), state.to_string(), d.clone());
                return Ok(Reuse::Took(d));
            }
        }
        Ok(Reuse::Others)
    }

    /// Whether a digest computed earlier from the same [`digest_state`] (for this caller or
    /// another of its view) would come out the same now: every permission it asked answers the
    /// same for `caller`, `caller` passes every freeze it read past, and every live link's
    /// generation and fingerprint are as they were (the fingerprint read as a digest reads it).
    fn still(&self, project: &str, dek: &Dek, d: &Digested, caller: &Caller) -> Result<bool> {
        if !d.asked.iter().all(|((action, env, path), ok)| caller.allows(*action, &Scope::at(project, env, path).by_key()) == *ok) {
            return Ok(false);
        }
        if !d.passed.iter().all(|(p, env, path)| caller.passes_freeze(p, env, path)) {
            return Ok(false);
        }
        if d.live.is_empty() {
            return Ok(true);
        }
        let generations = self.db.read(|c| d.live.iter().map(|(l, _, _, _)| generation(c, l)).collect::<Result<Vec<i64>>>())?;
        let members = self.members(project).ok();
        let mut reads = crate::links::ReadMemo::default();
        for ((l, by, generation, fp), now) in d.live.iter().zip(generations) {
            if now != *generation || self.live_mark(project, dek, l, by, now, members.as_ref(), &mut reads)? != *fp {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn compute_digest(&self, project: &str, slug: &str, path: &str, dek: &Dek, caller: &Caller) -> Result<Digested> {
        use roll_crypto::sha2::{Digest, Sha256};
        use std::cell::{Cell, OnceCell, RefCell};
        use std::rc::Rc;
        let owner = caller.owner();
        let untrusted = caller.grants.untrusted();
        let dead = self.dead(project)?;
        // Every permission the digest depends on, with its answer: a kept digest is reused only
        // for a caller who gets the same answers (`still`).
        let asked: RefCell<BTreeMap<(Action, String, String), bool>> = RefCell::default();
        let ask = |action: Action, env: &str, path: &str| *asked.borrow_mut().entry((action, env.to_string(), path.to_string())).or_insert_with(|| caller.allows(action, &Scope::at(project, env, path).by_key()));
        // Read as `values` reads it: imports and the base where the caller may reveal them. Where
        // each one it passed answers reading as it does revealing, that's also the folder as a
        // reference reads it, so a reference into this folder doesn't read it again.
        let same_for_read = Cell::new(true);
        let reveal = |env: &str, path: &str| {
            let reveal = ask(Action::Reveal, env, path);
            if reveal != ask(Action::Read, env, path) {
                same_for_read.set(false);
            }
            reveal
        };
        // A reference's folder is read as the digest reads it (`read`); a resolve reads it as it
        // may reveal it. Where those could differ, the stamps don't vouch for the resolve.
        let refs_same = Cell::new(true);
        let read = |env: &str, path: &str| {
            let read = ask(Action::Read, env, path);
            if read != ask(Action::Reveal, env, path) {
                refs_same.set(false);
            }
            read
        };
        // A frozen folder read past counts too: a digest is shared only with callers who pass it.
        let passed: RefCell<BTreeSet<(String, String, String)>> = RefCell::default();
        let passes = |p: &str, e: &str, at: &str| {
            let ok = caller.passes_freeze(p, e, at);
            if ok {
                passed.borrow_mut().insert((p.to_string(), e.to_string(), at.to_string()));
            }
            ok
        };
        // A rule limited to some keys: only the keys it reaches, here and in each folder a
        // reference reads, so nothing else moves its digest. A key it may read but not reveal
        // leaves the stamps unvouched: a resolve answers it differently.
        let keyed = caller.grants.limits_keys();
        let names = if keyed { caller.grants.key_names().filter(|n| !n.is_empty()) } else { None };
        let (branches, entries) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let entries = digest_view(c, &env, path, owner, &reveal, Some(&passes), untrusted, names.as_ref(), &dead)?;
            Ok::<_, Error>((env.branches, entries))
        })?;
        let reached = |env: &str, at: &str, v: Vec<Entry>| {
            let mut v = unguarded(caller, Action::Reveal, project, v);
            if keyed {
                v.retain(|e| {
                    let read = keeps(caller, Action::Read, project, env, at, e);
                    if read != keeps(caller, Action::Reveal, project, env, at, e) {
                        refs_same.set(false);
                    }
                    read
                });
            }
            v
        };
        let entries = reached(slug, path, entries);
        let reaches = |k: &str| crate::access::reaches(caller, Action::Read, &Scope::at(project, slug, path), k);
        let mut h = Sha256::new();
        let mut dynamic = false;
        let mut live: Vec<(Link, String, i64, String)> = vec![];
        let mut keep = true;
        let members = OnceCell::new();
        // Each row's line in the hash, by row id, worked out once (its stamp reads it again).
        let mut lines: HashMap<String, String> = HashMap::new();
        let mut reads = crate::links::ReadMemo::default();
        // No stored value's fingerprint: a digest is readable without reveal, and a version moves
        // with every value. A live value's goes into the hash, which tells nothing of it.
        let mut line = |e: &Entry| -> Result<String> {
            if let Some(l) = lines.get(&e.row.id) {
                return Ok(l.clone());
            }
            // A followed key is the same stamp each read: its parent is never asked, issued for or
            // counted (its rotations are no change to the preview).
            let l = if e.row.link.as_ref().is_some_and(|l| follows(&branches, l)) {
                format!("{}\0{}\0{}\0{}\0{}\0followed\n", e.row.key, e.env, e.row.id, e.row.version, e.row.link.as_ref().map(json).unwrap_or_default())
            } else {
                if e.row.link.as_ref().is_some_and(|l| l.mode == Mode::Dynamic) {
                    dynamic = true;
                }
                // A live link's value is the resource's credential as it is: it moves when roll
                // rotates it (at once, on every node), and its fingerprint when anything else changes it.
                let (mut rotated, mut now) = (String::new(), String::new());
                if let Some(l) = e.row.link.as_ref().filter(|l| l.mode == Mode::Live) {
                    let generation = self.db.read(|c| generation(c, l))?;
                    // Only once rotated, so a digest taken before there were generations stays the same.
                    if generation > 0 {
                        rotated = format!("\0{generation}");
                    }
                    let fp = self.live_mark(project, dek, l, &e.row.linked_by, generation, members.get_or_init(|| self.members(project).ok()).as_ref(), &mut reads)?;
                    now = format!("\0live:{fp}");
                    live.push((l.clone(), e.row.linked_by.clone(), generation, fp));
                }
                format!("{}\0{}\0{}\0{}\0{}{rotated}{now}\n", e.row.key, e.env, e.row.id, e.row.version, e.row.link.as_ref().map(json).unwrap_or_default())
            };
            lines.insert(e.row.id.clone(), l.clone());
            Ok(l)
        };
        for e in &entries {
            h.update(line(e)?);
        }
        // What references reach, in this environment or another, moves the digest too. A view is
        // sorted by key, each key once.
        let entries = Rc::new(entries);
        let mut views: HashMap<(String, String), Rc<Vec<Entry>>> = HashMap::new();
        if same_for_read.get() {
            views.insert((slug.to_string(), path.to_string()), entries.clone());
        }
        let mut seen: HashSet<String> = HashSet::new();
        // Each other environment a reference names, as the resolver reads it: a reference into one
        // that asks for approved reveals with no record hands nothing out (`Resolver::unlinked`), so
        // it moves nothing here either.
        let mut targets: HashMap<String, Option<EnvRow>> = HashMap::new();
        let mut unlinked: HashSet<(String, String)> = HashSet::new();
        // Whether each link is recorded, read once per digest as the resolver reads it.
        let mut linked: HashMap<crate::gated_links::Link, bool> = HashMap::new();
        let mut todo: Vec<(Rc<Vec<Entry>>, usize, usize)> = (0..entries.len()).map(|i| (entries.clone(), i, 0)).collect();
        while let Some((of, i, depth)) = todo.pop() {
            if depth >= DEPTH {
                continue;
            }
            let e = &of[i];
            for display in e.row.references(dek, project) {
                let Some(r) = refs::refs(&format!("${{{display}}}")).into_iter().next() else { continue };
                let (env, at) = match &r.env {
                    None => (e.env.clone(), e.row.path.clone()),
                    Some(x) => (x.clone(), r.path.clone()),
                };
                if r.env.is_some() && e.row.owner.is_empty() {
                    if !targets.contains_key(&env) {
                        let t = match self.db.read(|c| envs::by_slug(c, project, &env)) {
                            Ok(t) => Some(t),
                            Err(Error::NotFound(_)) => None,
                            Err(err) => return Err(err),
                        };
                        targets.insert(env.clone(), t);
                    }
                    if let Some(to) = targets[&env].as_ref().filter(|t| crate::gated_links::gated(t) && t.id != e.row.env_id) {
                        let link = crate::gated_links::Link { from_env: e.row.env_id.clone(), from_path: e.row.path.clone(), from_key: e.row.key.clone(), to_env: to.id.clone(), to_path: r.path.clone(), to_key: r.key.clone() };
                        let ok = match linked.get(&link) {
                            Some(ok) => *ok,
                            None => {
                                let ok = self.db.read(|c| crate::gated_links::recorded(c, &link))?;
                                linked.insert(link, ok);
                                ok
                            }
                        };
                        if !ok {
                            unlinked.insert((e.row.id.clone(), display.clone()));
                            continue;
                        }
                    }
                }
                if !seen.insert(format!("{env}:{at}:{}", r.key)) || !read(&env, &at) {
                    continue;
                }
                let view = match views.get(&(env.clone(), at.clone())) {
                    Some(v) => v.clone(),
                    None => {
                        let v = match self.db.read(|c| digest_view(c, &envs::by_slug(c, project, &env)?, &at, owner, &read, None, untrusted, names.as_ref(), &dead)) {
                            Ok(v) => reached(&env, &at, v),
                            // A reference to an environment that isn't there reaches nothing.
                            Err(Error::NotFound(_)) => vec![],
                            // Nor does one that couldn't be read this time, and then the digest isn't kept.
                            Err(_) => {
                                keep = false;
                                vec![]
                            }
                        };
                        let v = Rc::new(v);
                        views.insert((env, at), v.clone());
                        v
                    }
                };
                if let Ok(i) = view.binary_search_by(|t| t.row.key.as_str().cmp(&r.key)) {
                    h.update(b"ref\0");
                    h.update(line(&view[i])?);
                    todo.push((view, i, depth + 1));
                }
            }
        }
        let have: Vec<String> = entries.iter().map(|e| e.row.key.clone()).collect();
        let required = self.missing_required(project, path, &have)?;
        for m in required.iter().filter(|m| reaches(&m.key)) {
            h.update(format!("required\0{}\n", m.key));
        }
        let digest = h.finalize()[..16].iter().map(|b| format!("{b:02x}")).collect();
        // Each key's stamp, where every one is exact: the views a resolve reads are the ones read
        // here, nothing followed or cyclic, nothing past the depth, nothing that failed.
        let reveal_ref = |env: &str, at: &str| ask(Action::Reveal, env, at);
        let mut walk = StampWalk { project, dek, views: &views, lines: &lines, branches: &branches, reveal: &reveal_ref, unlinked: &unlinked, memo: HashMap::new(), on_path: vec![], exact: keep };
        let mut keys = Vec::with_capacity(entries.len());
        for e in entries.iter() {
            let Some(n) = walk.node(e, 0) else { break };
            let link = e.row.link.as_ref();
            let flag = |on: bool, f: u8| if on { f } else { 0 };
            let flags = flag(names::sensitive(&e.row.tags), SENSITIVE)
                | flag(n.tainted, TAINTED)
                | flag(link.is_some_and(|l| self.plain_field(l)), PLAIN)
                | flag(link.is_some_and(|l| l.mode == Mode::Dynamic), DYNAMIC)
                | flag(n.volatile, VOLATILE);
            keys.push(KeyStamp { key: e.row.key.as_str().into(), stamp: n.stamp, flags, link: link.map(|l| Box::new((l.kind.as_str().into(), l.r#ref.as_str().into()))) });
        }
        let exact = walk.exact && refs_same.get();
        drop(walk);
        let stamps = if exact {
            let rules: Vec<crate::required::Required> = self.db.read(|c| crate::required::of(c, project))?.into_iter().filter(|r| r.path == path && reaches(&r.key)).collect();
            let freezes: Vec<(String, String)> = self.db.read(|c| {
                c.query(
                    "SELECT z.env_id, z.path FROM freezes z WHERE z.env_id IN (SELECT id FROM environments WHERE project_id = ?)
                     OR z.env_id IN (SELECT i.from_env_id FROM imports i JOIN environments e ON e.id = i.env_id WHERE e.project_id = ?) ORDER BY z.env_id, z.path",
                    [project, project],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })?;
            let mut b = Sha256::new();
            b.update(format!("{:?}\n{:?}\n{owner:?}\n{untrusted}\n{rules:?}\n{freezes:?}", asked.borrow(), passed.borrow()));
            Stamps::new(keys, b.finalize().into())
        } else {
            None
        };
        Ok(Digested { digest, unvouched: Unvouched { dynamic }, asked: asked.into_inner(), passed: passed.into_inner(), live, keep, stamps })
    }

    /// A conditional read (`If-None-Match`): `Some(digest)` when the folder's values are as they
    /// were for `etag`, so nothing is read, issued or audited (a 304). Never when the read would
    /// issue a dynamic credential: the cached one may have ended with its lease. Needs reveal, as
    /// the read does: whether values changed isn't told to whoever couldn't read them.
    pub fn unchanged(&self, project: &str, slug: &str, path: &str, etag: &str, dynamic: bool, caller: &Caller) -> Result<Option<String>> {
        let at = names::path(path)?;
        // A 304 hands nothing out: an approved reveal is asked, never used.
        caller.need_unspent(Action::Reveal, &Scope::at(project, slug, &at).by_key())?;
        let (digest, unvouched) = self.digest_of(project, slug, &at, caller)?;
        if digest != etag || (dynamic && unvouched.dynamic) {
            return Ok(None);
        }
        self.revalidated(project, slug, &at, caller)?;
        Ok(Some(digest))
    }

    /// A read that found the folder unchanged: still read, just not again. At most one row a day
    /// for each caller and folder, so a folder read only through revalidations doesn't look unused
    /// (health, insights, reach). Looked up in a read first: no write once today's row is there.
    /// By the row's actor, `did()`: an admin's session is its person there, not `operator`.
    fn revalidated(&self, project: &str, slug: &str, at: &str, caller: &Caller) -> Result<()> {
        let now = self.db.now_ms()?;
        let seen = |c: &code_sql::Conn<'_>| -> Result<bool> {
            Ok(c.query_row(
                "SELECT id FROM audit WHERE project_id = ? AND actor = ? AND action = 'secrets.revalidate' AND env = ? AND path = ? AND at > ? LIMIT 1",
                code_sql::params![project, caller.did(), slug, at, now - 86_400_000],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .is_some())
        };
        if self.db.read(seen)? {
            return Ok(());
        }
        let entries = self.view(project, slug, at, caller, false, Action::Reveal)?;
        let keys: Vec<String> = entries.iter().map(|e| e.row.key.clone()).collect();
        self.db.write(|c| {
            if !seen(c)? {
                crate::audit::record(c, self.keys()?, project, caller, "secrets.revalidate", Some(slug), Some(at), &keys, &format!("revalidated {} (unchanged since its last read)", crate::write::plural(keys.len(), "value")), now)?;
            }
            Ok::<_, Error>(())
        })?;
        let rows: Vec<(String, String)> = entries.into_iter().map(|e| (e.row.id, e.row.project_id)).collect();
        self.note_read(project, &rows, caller);
        Ok(())
    }

    /// Rows a read gave out (`(id, project)`, a sharing project's too, an import's or a base's),
    /// noted on each as its `last_read_at` and `last_read_by`: the reader, or `project:<id>` for a
    /// reader in another project (who there isn't the row's project's to know). Health's `unread`
    /// and insights' last read come from it, so a key read only through an import, a shared folder
    /// or an ephemeral environment's base is read. At most once a minute a row, looked up in a
    /// read first (a key read again within it costs no write); best effort, as the audit row is.
    pub(crate) fn note_read(&self, project: &str, rows: &[(String, String)], caller: &Caller) {
        if rows.is_empty() {
            return;
        }
        // A read region notes them through its spool, for the home to write.
        if self.db.is_read_only() {
            return self.spool_reads(project, rows, caller.did());
        }
        if let Err(e) = self.note_read_rows(project, rows, caller) {
            tracing::warn!(project, "noting when keys were read failed: {e}");
        }
    }

    fn note_read_rows(&self, project: &str, rows: &[(String, String)], caller: &Caller) -> Result<()> {
        use code_sql::ValueRef::{Int, Text};
        const EVERY_MS: i64 = 60_000;
        const CHUNK: usize = 500;
        let marks = |n: usize| vec!["?"; n].join(", ");
        let now = self.db.now_ms()?;
        let since = now - EVERY_MS;
        let of: BTreeMap<&str, &str> = rows.iter().map(|(id, p)| (id.as_str(), p.as_str())).collect();
        let ids: Vec<&str> = of.keys().copied().collect();
        let mut due: Vec<String> = vec![];
        for chunk in ids.chunks(CHUNK) {
            let args: Vec<code_sql::ValueRef<'_>> = chunk.iter().map(|id| Text(id)).chain([Int(since)]).collect();
            due.extend(self.db.read(|c| c.query(&format!("SELECT id FROM secrets WHERE id IN ({}) AND (last_read_at IS NULL OR last_read_at < ?)", marks(chunk.len())), &args, |r| r.get::<_, String>(0)))?);
        }
        if due.is_empty() {
            return Ok(());
        }
        let elsewhere = format!("project:{project}");
        let (mine, theirs): (Vec<&str>, Vec<&str>) = due.iter().map(String::as_str).partition(|id| of.get(id) == Some(&project));
        self.db.write(|c| {
            for (ids, by) in [(&mine, caller.did()), (&theirs, elsewhere.as_str())] {
                for chunk in ids.chunks(CHUNK) {
                    let args: Vec<code_sql::ValueRef<'_>> = [Int(now), Text(by)].into_iter().chain(chunk.iter().map(|id| Text(id))).chain([Int(since)]).collect();
                    c.execute(&format!("UPDATE secrets SET last_read_at = ?, last_read_by = ? WHERE id IN ({}) AND (last_read_at IS NULL OR last_read_at < ?)", marks(chunk.len())), &args)?;
                }
            }
            Ok::<_, Error>(())
        })
    }

    /// A watcher's read of what changed since the answer it holds (`POST …/values/delta`,
    /// docs/secrets.md "Delta reads"): the keys whose stamp differs from the one it holds (and
    /// every live one), the names it holds that the folder no longer answers, and the folder's new
    /// digest, basis and stamps. The full set, as `…/values?digest=1` answers it with every key's
    /// stamp, whenever the delta can't be proven exact: nothing held, another basis (a permission,
    /// a freeze, a required key moved), stamps that couldn't be worked out, a dynamic credential a
    /// read would issue. Only keys a full read would answer now are ever returned, and those are
    /// audited by name. `held` is the caller's claim, checked for shape ([`Held::check`]) and
    /// trusted for nothing else.
    pub fn values_delta(&self, project: &str, slug: &str, path: &str, held: &Held, dynamic: bool, caller: &Caller) -> Result<Delta> {
        let path = names::path(path)?;
        // Its approved reveal is used only once values are read (below), never for "unchanged".
        caller.need_unspent(Action::Reveal, &Scope::at(project, slug, &path).by_key())?;
        held.check()?;
        let narrowed = self.caller_for(project, slug, caller)?;
        // Taken before anything is read: whatever is read after is at least this new, so a stamp
        // answered is never newer than its value. A caller who may reveal but not read the folder
        // has no digest (as `…/values?digest=1`): the full set, without stamps.
        let d = match self.digested(project, slug, &path, caller) {
            Ok(d) => Some(d),
            Err(Error::Forbidden(_)) => None,
            Err(e) => return Err(e),
        };
        let stamps = d.as_ref().and_then(|d| d.stamps.as_ref());
        let basis = stamps.map(|s| s.basis(&narrowed));
        let delta = stamps.filter(|_| !held.basis.is_empty() && basis.as_deref() == Some(held.basis.as_str()) && !(dynamic && d.as_ref().is_some_and(|d| d.unvouched.dynamic)));
        let (Some(d), Some(stamps)) = (d.as_ref(), delta) else {
            let values = self.values_for(project, slug, &path, true, None, dynamic, caller)?;
            let stamps = match stamps {
                Some(st) => values.values.keys().filter_map(|k| st.get(k).map(|s| (k.clone(), hex16(s.stamp)))).collect(),
                None => BTreeMap::new(),
            };
            let digest = d.as_ref().map(|d| d.digest.clone()).unwrap_or_default();
            return Ok(Delta { delta: false, digest, basis, removed: vec![], stamps, values });
        };
        // What a full read would answer now, and for which keys a value.
        let answered = |k: &KeyStamp| !(k.flags & SENSITIVE != 0 && !narrowed.runtime) && k.flags & DYNAMIC == 0;
        let mut removed: Vec<String> = held.stamps.keys().filter(|k| !stamps.get(k).is_some_and(answered)).cloned().collect();
        let lists = |values: BTreeMap<String, Value>, problems: Vec<Problem>, removed: Vec<String>, sent: BTreeMap<String, String>| {
            let named = |f: u8| stamps.keys.iter().filter(|k| k.flags & f != 0).map(|k| k.key.to_string()).collect::<Vec<_>>();
            let withheld = if narrowed.runtime { vec![] } else { named(SENSITIVE) };
            let sensitive = stamps.keys.iter().filter(|k| k.flags & TAINTED != 0 && answered(k)).map(|k| k.key.to_string()).collect();
            let links: Vec<Linked> = stamps.keys.iter().filter_map(|k| k.link.as_ref().map(|l| Linked { name: k.key.to_string(), kind: l.0.to_string(), r#ref: l.1.to_string() })).collect();
            let linked = links.iter().map(|l| l.name.clone()).collect();
            let v = Values { values, problems, leases: vec![], lease_ends: BTreeMap::new(), dynamic: named(DYNAMIC), withheld, bound: vec![], sensitive, linked, links, plain: named(PLAIN), followed: vec![], placeholders: vec![] };
            Delta { delta: true, digest: d.digest.clone(), basis: basis.clone(), removed, stamps: sent, values: v }
        };
        // The stamp the caller holds for a key, if it's the key's now.
        let holds = |k: &KeyStamp| held.stamps.get(&*k.key).and_then(|h| u64::from_str_radix(h, 16).ok()) == Some(k.stamp);
        // Nothing moved since the answer it holds: as a 304 (a live value as the digest counts it),
        // nothing decrypted or counted.
        if held.digest == d.digest && removed.is_empty() && stamps.keys.iter().filter(|k| answered(k)).all(holds) {
            self.revalidated(project, slug, &path, &narrowed)?;
            return Ok(lists(BTreeMap::new(), vec![], vec![], BTreeMap::new()));
        }
        let changed: Vec<&KeyStamp> = stamps.keys.iter().filter(|k| answered(k) && (k.flags & VOLATILE != 0 || !holds(k))).collect();
        self.read_quota(caller)?;
        caller.spend_reveal(&Scope::at(project, slug, &path).by_key())?;
        let dek = self.project(project)?;
        crate::metrics::Counters::add(&self.counters.reads, 1);
        // Each changed key by itself (a few indexed rows), or the folder once when many changed.
        let entries: Vec<Entry> = if changed.len() <= DELTA_BY_KEY {
            changed.iter().map(|k| self.view_key(project, slug, &path, &k.key, &narrowed)).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect()
        } else {
            let want: HashSet<&str> = changed.iter().map(|k| &*k.key).collect();
            self.view(project, slug, &path, &narrowed, false, Action::Reveal)?.into_iter().filter(|e| want.contains(e.row.key.as_str())).collect()
        };
        let mut r = Resolver::new(self, project, slug, &dek, &narrowed, true, &narrowed.principal)?;
        r.by_key = changed.len() <= DELTA_BY_KEY;
        r.no_dynamic = r.no_dynamic || !dynamic;
        let mut values = BTreeMap::new();
        let mut problems = vec![];
        for e in &entries {
            if let Some(p) = r.approval_needed(e)? {
                problems.push(Problem { key: e.row.key.clone(), problem: p });
                continue;
            }
            let (v, problem) = r.entry(e);
            if let Some(p) = problem {
                problems.push(Problem { key: e.row.key.clone(), problem: p });
                continue;
            }
            values.insert(e.row.key.clone(), v);
        }
        let lease_ends = r.finish_with_ends(slug)?;
        let leases: Vec<String> = lease_ends.keys().cloned().collect();
        // Gone since the stamps were taken: no longer answered.
        removed.extend(changed.iter().filter(|k| !values.contains_key(&*k.key) && held.stamps.contains_key(&*k.key)).map(|k| k.key.to_string()));
        let all: Vec<String> = stamps.keys.iter().map(|k| k.key.to_string()).collect();
        let here = Scope::at(project, slug, &path);
        for m in self.missing_required(project, &path, &all)?.into_iter().filter(|m| crate::access::reaches(&narrowed, Action::Reveal, &here, &m.key)) {
            problems.push(Problem { key: m.key, problem: format!("required, but {slug} doesn't set it") });
        }
        let typed: Vec<Problem> = self.type_problems(project, &path, &values)?.into_iter().filter(|t| !problems.iter().any(|p| p.key == t.key)).collect();
        problems.extend(typed);
        let keys: Vec<String> = values.keys().cloned().collect();
        let gone = if removed.is_empty() { String::new() } else { format!(", {} no longer there", removed.len()) };
        self.audit_read(project, &narrowed, "secrets.export", Some(slug), Some(&path), &keys, &format!("exported {} changed since the reader's last read{gone}{}", crate::write::plural(keys.len(), "value"), lease_note(&leases)))?;
        let sent = changed.iter().filter(|k| values.contains_key(&*k.key)).map(|k| (k.key.to_string(), hex16(k.stamp))).collect();
        let mut out = lists(values, problems, removed, sent);
        out.values.leases = leases;
        out.values.lease_ends = lease_ends;
        Ok(out)
    }

    pub fn versions(&self, project: &str, slug: &str, path: &str, key: &str, kind: Option<SecretType>, caller: &Caller) -> Result<Vec<Version>> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, slug, &path).key(key))?;
        self.project(project)?;
        let owner = self.owner_of(kind, caller)?;
        self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let v = c.query(
                &format!("SELECT version, seq, op, what, fp, comment, tags, link, at, by, purged_at IS NOT NULL, expires_at, {} FROM versions v WHERE env_id = ? AND path = ? AND key = ? AND owner = ? ORDER BY seq DESC LIMIT 500", crate::write::CLOSED),
                [&env.id, &path, key, &owner],
                |r| {
                    let v = Version {
                        version: r.get(0)?,
                        seq: r.get(1)?,
                        op: r.get(2)?,
                        what: r.get::<_, String>(3)?.split(',').map(Into::into).collect(),
                        fp: r.get(4)?,
                        comment: r.get(5)?,
                        tags: from_json(&r.get::<_, String>(6)?),
                        link: r.get::<_, Option<String>>(7)?.and_then(|s| serde_json::from_str(&s).ok()),
                        at: r.get(8)?,
                        by: r.get(9)?,
                        purged: r.get::<_, i64>(10)? != 0,
                        expires_at: r.get(11)?,
                    };
                    Ok((v, r.get::<_, i64>(12)? != 0))
                },
            )?;
            if v.is_empty() {
                return Err(Error::NotFound(format!("no secret {key} in {slug}:{path}")));
            }
            // A move names the folder the key came from only to who may read that folder too. (A whole
            // change takes a read of the whole environment, so there it always does.)
            let moved = |w: String| {
                let elsewhere = w.strip_prefix("moved from ").is_some_and(|from| !caller.allows(Action::Read, &Scope::at(project, slug, from).key(key)));
                if elsewhere { "moved".to_string() } else { w }
            };
            // A version's fingerprint only where the caller may reveal the key, as its row in
            // the list shows one ([`Caller::sees`]). None of a key that's sensitive now, nor of a
            // version written while it was or before (an older one holds the same value).
            let now_sensitive = owner.is_empty() && crate::write::sensitive_now(c, &env.id)?.contains(&(path.clone(), key.to_string()));
            Ok(v.into_iter()
                .map(|(v, closed)| {
                    let shown = caller.sees_key(project, slug, &path, key, now_sensitive || closed);
                    Version { fp: v.fp.filter(|_| shown), what: v.what.into_iter().map(moved).collect(), ..v }
                })
                .collect())
        })
    }

    /// An old version's stored value (unresolved). Audited.
    #[allow(clippy::too_many_arguments)]
    pub fn version_value(&self, project: &str, slug: &str, path: &str, key: &str, version: i64, kind: Option<SecretType>, caller: &Caller) -> Result<Value> {
        let path = names::path(path)?;
        caller.need(Action::Reveal, &Scope::at(project, slug, &path).key(key))?;
        let dek = self.project(project)?;
        let owner = self.owner_of(kind, caller)?;
        let passes = |p: &str, e: &str, at: &str| caller.passes_freeze(p, e, at);
        let (id, ct, link, closed): (String, Option<Vec<u8>>, Option<String>, bool) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            unfrozen(c, &env, &path, Some(&passes))?;
            // Another key moved over this one brought its own numbers: the later of the two.
            c.query_row(
                &format!("SELECT secret_id, value, link, {} FROM versions v WHERE env_id = ? AND path = ? AND key = ? AND owner = ? AND version = ? ORDER BY seq DESC LIMIT 1", crate::write::CLOSED),
                params![env.id, path, key, owner, version],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)),
            )
            .map_err(|e| Error::from(e).or_missing(|| format!("no version {version} of {key}")))
        })?;
        // Written while the key was sensitive, or before it was tagged: tagging one keeps its value,
        // so an older version holds it too, whatever became of the key since.
        if !caller.runtime && closed {
            return Err(Error::Forbidden(format!("version {version} of {key} is sensitive: it reaches no person or token")));
        }
        let v = match (ct, link) {
            (Some(ct), _) => dek.open(&value_aad(project, &id, version), &ct)?,
            (None, Some(l)) => {
                let l: Link = serde_json::from_str(&l).map_err(|_| Error::Internal("a stored link isn't JSON".into()))?;
                Value::new(format!("(linked: {} {} {})", l.kind, l.r#ref, l.field))
            }
            (None, None) => return Err(Error::NotFound(format!("version {version} of {key} is a deletion, or its value was purged"))),
        };
        self.audit_read(project, caller, "secrets.reveal", Some(slug), Some(&path), &[key.to_string()], &format!("revealed version {version} of {key}"))?;
        Ok(v)
    }

    /// The owner whose versions a history reads: nobody's (the shared key's), or the caller's
    /// own person's. A caller with no person has no personal history (400).
    fn owner_of(&self, kind: Option<SecretType>, caller: &Caller) -> Result<String> {
        match kind {
            Some(SecretType::Personal) => caller.need_owner().map(str::to_string),
            _ => Ok(String::new()),
        }
    }

    /// Keys as rows, standard environments as columns (Infisical's overview), with fingerprints.
    pub fn grid(&self, project: &str, path: &str, caller: &Caller) -> Result<Grid> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::project(project))?;
        let (dek, dead) = (self.project(project)?, self.dead(project)?);
        self.db.read(|c| grid_in(c, project, &path, caller, &dek, &dead, &envs::all(c, project)?, &crate::required::of(c, project)?))
    }

    /// The grid of every folder the caller reads where it is, or where a required key waits in it,
    /// parents first; one they'd read only in an environment that doesn't have it isn't named, as
    /// its parent's subfolder either. Looking at names isn't a use of what other projects share.
    pub fn grids(&self, project: &str, caller: &Caller) -> Result<Grids> {
        caller.need(Action::Read, &Scope::project(project))?;
        let (dek, dead) = (self.project(project)?, crate::exports::Dead { uses: None, ..self.dead(project)? });
        self.db.read(|c| {
            let (all, required) = (envs::all(c, project)?, crate::required::of(c, project)?);
            let mut paths: BTreeSet<String> = BTreeSet::new();
            for e in all.iter().filter(|e| e.kind == Kind::Standard) {
                let there: Vec<String> = c.query("SELECT path FROM folders WHERE env_id = ?", [&e.id], |r| r.get(0))?;
                let named = there.into_iter().chain(required.iter().map(|r| r.path.clone())).chain(["/".to_string()]);
                paths.extend(named.filter(|p| caller.allows(Action::Read, &Scope::at(project, &e.slug, p))));
            }
            let mut out = Grids { grids: vec![], truncated: false };
            let mut rows = 0;
            for p in &paths {
                if out.grids.len() == GRIDS_MAX || rows >= GRID_ROWS_MAX {
                    out.truncated = true;
                    break;
                }
                let mut g = grid_in(c, project, p, caller, &dek, &dead, &all, &required)?;
                g.folders.retain(|f| paths.contains(f));
                rows += g.rows.len();
                out.grids.push(g);
            }
            Ok(out)
        })
    }

    /// How many secrets the project has: names, one per folder however many environments set it,
    /// a required one nobody set yet too, over the folders the caller reads. Exactly the rows of
    /// [`Secrets::grids`], without reading each folder.
    pub fn names(&self, project: &str, caller: &Caller) -> Result<usize> {
        caller.need(Action::Read, &Scope::project(project))?;
        let dead = crate::exports::Dead { uses: None, ..self.dead(project)? };
        let owner = caller.owner();
        self.db.read(|c| {
            let all: Vec<EnvRow> = envs::all(c, project)?.into_iter().filter(|e| e.kind == Kind::Standard).collect();
            let mut asked: HashMap<(String, String), bool> = HashMap::new();
            let mut reads = |env: &str, path: &str| *asked.entry((env.to_string(), path.to_string())).or_insert_with(|| caller.allows(Action::Read, &Scope::at(project, env, path)));
            let mut found: HashSet<(String, String)> = HashSet::new();
            for e in &all {
                let own: Vec<(String, String)> = c.query("SELECT path, key FROM secrets WHERE env_id = ? AND (owner = '' OR owner = ?)", [e.id.as_str(), owner.unwrap_or("")], |r| Ok((r.get(0)?, r.get(1)?)))?;
                found.extend(own.into_iter().filter(|(p, _)| reads(&e.slug, p)));
                // What a folder imports shows there too.
                for p in c.query("SELECT DISTINCT path FROM imports WHERE env_id = ?", [&e.id], |r| r.get::<_, String>(0))? {
                    if reads(&e.slug, &p) {
                        let through = |x: &str, at: &str| caller.allows(Action::Read, &Scope::at(project, x, at));
                        let view = view_in(c, e, &p, owner, &through, None, caller.grants.untrusted(), DIGEST_COLUMNS, None, 0, &mut HashSet::new(), &dead)?;
                        found.extend(view.into_iter().map(|x| (p.clone(), x.row.key)));
                    }
                }
            }
            for r in crate::required::of(c, project)? {
                if all.iter().any(|e| reads(&e.slug, &r.path)) {
                    found.insert((r.path, r.key));
                }
            }
            Ok(found.len())
        })
    }

    /// Every key of two environments' folder with whether they match (fingerprints only).
    pub fn compare(&self, project: &str, from: &str, to: &str, path: &str, caller: &Caller) -> Result<serde_json::Value> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, from, &path))?;
        caller.need(Action::Read, &Scope::at(project, to, &path))?;
        self.project(project)?;
        let a = self.view(project, from, &path, caller, true, Action::Read)?;
        let b = self.view(project, to, &path, caller, true, Action::Read)?;
        let keys: BTreeSet<&str> = a.iter().chain(&b).map(|e| e.row.key.as_str()).collect();
        let (ia, ib): (HashMap<&str, &Entry>, HashMap<&str, &Entry>) = (a.iter().map(|e| (e.row.key.as_str(), e)).collect(), b.iter().map(|e| (e.row.key.as_str(), e)).collect());
        let rows: Vec<Json> = keys
            .into_iter()
            .map(|k| {
                let (x, y) = (ia.get(k).copied(), ib.get(k).copied());
                let status = match (x, y) {
                    (Some(x), Some(y)) if !caller.sees(project, &x.env, &x.row.path, &x.row.tags) || !caller.sees(project, &y.env, &y.row.path, &y.row.tags) => "hidden",
                    (Some(x), Some(y)) if x.row.fp == y.row.fp => "same",
                    (Some(_), Some(_)) => "different",
                    (Some(_), None) => "only_from",
                    _ => "only_to",
                };
                serde_json::json!({ "key": k, "status": status, "from": x.map(|e| e.row.version), "to": y.map(|e| e.row.version) })
            })
            .collect();
        Ok(serde_json::json!({ "from": from, "to": to, "path": path, "rows": rows }))
    }

    /// Problems a write would leave: references to keys that don't exist, or to the key itself.
    pub(crate) fn warnings(&self, project: &str, slug: &str, items: &[Item], caller: &Caller) -> Vec<String> {
        let mut out = vec![];
        let mut views: HashMap<(String, String), Vec<String>> = HashMap::new();
        for item in items {
            // A server's credential under a name a framework sends to browsers.
            if let ItemAction::Set { value, link, .. } = &item.action
                && let Some(why) = crate::strength::browser_exposure(&item.key, value.as_ref().map(|v| v.expose()), self.secret_field(link.as_ref().and_then(|l| l.as_ref())).as_deref())
            {
                // What kind of credential it is comes from the value (a rollback or a promote's
                // writer never saw it): only for whoever may reveal it there.
                let why = if caller.allows(Action::Reveal, &Scope::at(project, slug, &item.path)) { why } else { crate::strength::public_without_reveal(&why) };
                out.push(format!("{}: {why}", item.key));
            }
            let ItemAction::Set { value: Some(v), .. } = &item.action else { continue };
            // What a value references is part of the value: a writer who can't reveal it there (a
            // rollback's, a promote's, who never saw it) isn't told.
            if !caller.allows(Action::Reveal, &Scope::at(project, slug, &item.path)) {
                continue;
            }
            for r in refs::refs(v.expose()) {
                let (env, path) = match &r.env {
                    None => (slug.to_string(), item.path.clone()),
                    Some(e) => (e.clone(), r.path.clone()),
                };
                if env == slug && path == item.path && r.key == item.key {
                    out.push(format!("{} references itself", item.key));
                    continue;
                }
                // Only where the caller may look: a warning must not tell whether a key exists in an
                // environment it can't read.
                if !caller.allows(Action::Read, &Scope::at(project, &env, &path)) {
                    continue;
                }
                let keys = views.entry((env.clone(), path.clone())).or_insert_with(|| {
                    let mut k: Vec<String> = self.view(project, &env, &path, caller, true, Action::Read).map(|v| v.into_iter().map(|e| e.row.key).collect()).unwrap_or_default();
                    if env == slug && path == item.path {
                        k.extend(items.iter().filter(|i| matches!(i.action, ItemAction::Set { .. })).map(|i| i.key.clone()));
                    }
                    k
                });
                if !keys.contains(&r.key) {
                    out.push(format!("{} references {}, which doesn't exist", item.key, r.display()));
                }
            }
        }
        out
    }
}

pub(crate) fn lease_note(leases: &[String]) -> String {
    match leases.len() {
        0 => String::new(),
        n => format!(" ({} issued)", crate::write::plural(n, "lease")),
    }
}

/// A dynamic credential issued during one resolve: its parts, its handle, its link, its key, its
/// lease's id (chosen before the issue: a provider can name what it makes after it), and the
/// project and the writer of its link, with whether the resource was at home there before.
type IssuedDynamic = (BTreeMap<String, Value>, Json, Link, (String, String), String, (String, String, bool));

/// Resolves values: decrypts, reads live links, issues dynamic ones (once per credential), and
/// follows references with cycle detection.
/// Why a link whose writer may no longer do what it hands out reads and issues nothing
/// ([`Secrets::linker_reaches`]).
pub(crate) fn lapsed(by: &str, l: &Link) -> String {
    format!("{} {}: {by} linked it and may no longer reach what it hands out there: someone who may links it again", l.kind, l.r#ref)
}

pub(crate) struct Resolver<'a> {
    s: &'a Secrets,
    project: &'a str,
    dek: &'a Dek,
    /// Sharing projects' data keys, by project.
    deks: HashMap<String, Dek>,
    caller: &'a Caller,
    resolve: bool,
    consumer: String,
    envs: HashMap<String, Option<EnvRow>>,
    views: HashMap<(String, String), HashMap<String, Entry>>,
    done: HashMap<String, (Value, Option<String>)>,
    stack: Vec<String>,
    /// Entries whose value holds a sensitive one (itself, or through a reference).
    tainted: std::collections::HashSet<String>,
    /// The project's resources, loaded at the first link.
    members: Option<std::collections::BTreeSet<(String, String)>>,
    /// Dynamic credentials issued during this resolve, by (environment, kind, ref, credential).
    issued: BTreeMap<(String, String, String, String), std::result::Result<IssuedDynamic, String>>,
    /// Each lease issued under an approval with an end (`Secrets::approval_for`, per check): that
    /// approval, the environment, and whether the request's own approval said it (else its audit
    /// row names it, `finish`).
    capped: BTreeMap<String, (crate::access::Approval, String, bool)>,
    /// Refuse dynamic links instead of issuing (syncs: a short-lived credential would expire at
    /// the target; readers that ask for `dynamic=false`).
    pub no_dynamic: bool,
    /// A read region: the read needs something only the home does (a live link, a dynamic
    /// credential), so it finishes with [`code_sql::Error::ReadOnly`] and goes home.
    home: bool,
    /// The read environment's branched resources: a link to one is never followed, however it's
    /// reached (asked for, by reference, through an import or the base).
    branches: Vec<Branch>,
    /// A read whose bound keys never leave as values (placeholders, or left out): a reference to
    /// one doesn't resolve, and every entry it was reached through is [`Resolver::through_bound`].
    pub withhold_bound: bool,
    /// Entries whose value references a key bound to hosts, by id: that key's name.
    through_bound: HashMap<String, String>,
    /// Look a reference's target up by its key (a few indexed rows) instead of reading its whole
    /// folder: for a read of a few keys (a delta).
    pub by_key: bool,
    /// [`Resolver::by_key`]'s lookups, by environment, folder and key.
    keyed: HashMap<(String, String, String), Option<Entry>>,
    /// The entry asked for is a sensitive key opted in for this read's use (`Secrets::use_once`,
    /// checked by `consumer_entry`): it alone is read, never a sensitive key it references.
    pub opted_in: bool,
    /// The rows read (`(id, project)`), referenced ones too: noted on them at `finish`
    /// ([`Secrets::note_read`]).
    read: Vec<(String, String)>,
    /// Whether each link's writer may still do what it hands out of another product's resource
    /// ([`Secrets::linker_reaches`]), by (writer, link): asked once per resolve.
    linkers: HashMap<(String, String), bool>,
    /// What live links' products answered during this resolve.
    reads: crate::links::ReadMemo,
    /// It hands values out (a reveal), so a person's need an approved reveal request where they
    /// live ([`Resolver::approval_needed`]); off for a check that never hands one out.
    pub reveals: bool,
    /// Whether each reference into an environment that asks for approved reveals is recorded
    /// ([`Resolver::unlinked`]): asked once per resolve.
    linked: HashMap<crate::gated_links::Link, bool>,
}

/// How a read answers keys bound to hosts.
#[derive(Clone, Copy)]
enum Bound<'a> {
    /// As values (an export, a trusted runtime's read).
    Values,
    /// As placeholders.
    Placeholders(crate::placeholders::Ask<'a>),
    /// Left out.
    Withheld,
}

impl<'a> Resolver<'a> {
    /// A resolve of `slug`'s values: what it branched comes from it.
    #[allow(clippy::too_many_arguments)]
    pub fn new(s: &'a Secrets, project: &'a str, slug: &str, dek: &'a Dek, caller: &'a Caller, resolve: bool, consumer: &str) -> Result<Self> {
        // Code nobody vetted never gets a dynamic credential, whichever read it makes (values, a
        // resolve, one key's reveal).
        let no_dynamic = caller.grants.untrusted();
        let branches = s.db.read(|c| envs::by_slug(c, project, slug))?.branches;
        Ok(Resolver { s, project, dek, caller, resolve, consumer: consumer.into(), envs: HashMap::new(), views: HashMap::new(), done: HashMap::new(), stack: vec![], tainted: Default::default(), members: None, issued: BTreeMap::new(), capped: BTreeMap::new(), no_dynamic, home: false, deks: HashMap::new(), branches, withhold_bound: false, through_bound: HashMap::new(), by_key: false, keyed: HashMap::new(), opted_in: false, read: Vec::new(), reads: Default::default(), linkers: HashMap::new(), reveals: true, linked: HashMap::new() })
    }

    /// `e`'s link, when it names a resource the read environment branched.
    pub(crate) fn followed(&self, e: &Entry) -> Option<Link> {
        e.row.link.as_ref().filter(|l| follows(&self.branches, l)).cloned()
    }

    fn env(&mut self, slug: &str) -> Option<EnvRow> {
        if !self.envs.contains_key(slug) {
            let e = self.s.db.read(|c| envs::by_slug(c, self.project, slug)).ok();
            self.envs.insert(slug.into(), e);
        }
        self.envs[slug].clone()
    }

    fn lookup(&mut self, env: &str, path: &str, key: &str) -> std::result::Result<Entry, String> {
        if self.by_key {
            let k = (env.to_string(), path.to_string(), key.to_string());
            if !self.keyed.contains_key(&k) {
                let e = self.s.view_key(self.project, env, path, key, self.caller).map_err(|e| e.to_string())?;
                self.keyed.insert(k.clone(), e);
            }
            return self.keyed[&k].clone().ok_or_else(|| "doesn't exist".to_string());
        }
        let k = (env.to_string(), path.to_string());
        if !self.views.contains_key(&k) {
            let v = self.s.view(self.project, env, path, self.caller, false, Action::Reveal).map_err(|e| e.to_string())?.into_iter().map(|e| (e.row.key.clone(), e)).collect();
            self.views.insert(k.clone(), v);
        }
        self.views[&k].get(key).cloned().ok_or_else(|| "doesn't exist".to_string())
    }

    /// Why `e`'s value isn't handed out to this caller yet: it lives in an environment that asks
    /// for approved reveals, and the caller is a person with no approved reveal request covering it
    /// (docs/secrets.md, "Approved reveals"). Asked of every value a reveal hands out, wherever it
    /// lives: the folder read, an import, the base, a reference's target, another project's share.
    /// Anything else that failed is an error, never a problem: in a read region, using an
    /// approval is a write, and its `ReadOnly` sends the request home.
    pub(crate) fn approval_needed(&self, e: &Entry) -> Result<Option<String>> {
        let Some(g) = self.caller.reveal_gate().filter(|_| self.reveals) else { return Ok(None) };
        match g.pass_at(self.caller, &e.row.project_id, &e.env, Some(&e.row.path), Some(&e.row.key), crate::reveal_requests::Spend::Use) {
            Ok(()) => Ok(None),
            Err(Error::RevealApprovalRequired(p)) => Ok(Some(p)),
            Err(err) => Err(err),
        }
    }

    /// Whether `e`'s value holds a sensitive one (after [`Resolver::entry`]).
    pub(crate) fn tainted(&self, e: &Entry) -> bool {
        self.tainted.contains(&format!("{}:{}:{}", e.row.env_id, e.row.path, e.row.key))
    }

    /// The key bound to hosts that `e`'s value references, itself or through others (after
    /// [`Resolver::entry`], with `withhold_bound`).
    pub(crate) fn through_bound(&self, e: &Entry) -> Option<&str> {
        self.through_bound.get(&format!("{}:{}:{}", e.row.env_id, e.row.path, e.row.key)).map(String::as_str)
    }

    /// An entry's value and the first problem resolving it. With a problem the value is nobody's to
    /// use: empty, or the text with the reference unresolved.
    pub fn entry(&mut self, e: &Entry) -> (Value, Option<String>) {
        // Every value goes through here: a followed link is neither read, issued nor decrypted.
        if let Some(l) = self.followed(e) {
            return (Value::default(), Some(followed_problem(&l)));
        }
        // Nor one an unrecorded import into an environment that asks for approved reveals brought.
        if let Some(why) = &e.unlinked {
            return (Value::default(), Some(why.clone()));
        }
        self.read.push((e.row.id.clone(), e.row.project_id.clone()));
        // By the environment's id, not its slug: a folder another project shares may have the same
        // slug and path as one of this project's.
        let id = format!("{}:{}:{}", e.row.env_id, e.row.path, e.row.key);
        // A sensitive value taints whatever resolves through it, cached or not.
        if names::sensitive(&e.row.tags) || self.tainted.contains(&id) {
            let chain: Vec<String> = self.stack.iter().cloned().chain([id.clone()]).collect();
            self.tainted.extend(chain);
        }
        // Reached through a reference in a read that never gives out a bound key's value: never
        // decrypted, and whatever references it (now or from the cache) says so. A binding that
        // can't be read counts as one.
        if self.withhold_bound {
            let bound = match self.through_bound.get(&id) {
                Some(b) => Some(b.clone()),
                None if !self.stack.is_empty() && !matches!(self.s.binding(&e.row.id), Ok(None)) => Some(e.row.key.clone()),
                None => None,
            };
            if let Some(b) = bound {
                for s in &self.stack {
                    self.through_bound.entry(s.clone()).or_insert_with(|| b.clone());
                }
                if !self.stack.is_empty() {
                    return (Value::default(), Some(format!("{b} is bound to hosts: a reference never carries its value")));
                }
            }
        }
        if let Some(d) = self.done.get(&id) {
            return d.clone();
        }
        // A reference can't carry a sensitive value to someone who couldn't read it directly.
        if names::sensitive(&e.row.tags) && !self.caller.runtime && !(self.opted_in && self.stack.is_empty()) {
            return (Value::default(), Some(format!("{} is sensitive: only roll's runtimes and syncs read it", e.row.key)));
        }
        if let Some(at) = self.stack.iter().position(|s| *s == id) {
            let mut chain: Vec<String> = self.stack[at..].iter().map(|s| s.rsplit(':').next().unwrap_or_default().to_string()).collect();
            chain.push(e.row.key.clone());
            return (Value::default(), Some(format!("cycle: {}", chain.join(" → "))));
        }
        if self.stack.len() >= DEPTH {
            return (Value::default(), Some(format!("references are nested more than {DEPTH} deep")));
        }
        match self.approval_needed(e) {
            Ok(None) => {}
            Ok(Some(p)) => return (Value::default(), Some(p)),
            // A read region can't use an approval: the request goes home (`finish`).
            Err(err) => {
                if matches!(err, Error::Db(code_sql::Error::ReadOnly(_))) {
                    self.home = true;
                }
                return (Value::default(), Some(err.to_string()));
            }
        }
        let raw = match self.raw(e) {
            Ok(v) => v,
            Err(p) => return (Value::default(), Some(p)),
        };
        let out = if self.resolve && e.row.link.as_ref().is_none_or(|l| l.mode == Mode::Managed) {
            self.stack.push(id.clone());
            let r = self.text(e, &raw);
            self.stack.pop();
            r
        } else {
            (raw, None)
        };
        self.done.insert(id, out.clone());
        out
    }

    fn raw(&mut self, e: &Entry) -> std::result::Result<Value, String> {
        if let Some(l) = e.row.link.as_ref().filter(|l| l.mode != Mode::Managed) {
            if self.members.is_none() {
                self.members = Some(self.s.members(self.project).map_err(|e| e.to_string())?);
            }
            if !self.members.as_ref().is_some_and(|m| m.contains(&(l.kind.clone(), l.r#ref.clone()))) {
                return Err(format!("{} {} isn't in this project any more", l.kind, l.r#ref));
            }
        }
        // A link that hands out another product's resource (a database's owner URL, a bucket's
        // key) reads or issues only while whoever wrote it may still do that on the resource, as
        // they are now: never as the operator for someone who's left or been narrowed.
        if let Some(l) = e.row.link.as_ref().filter(|l| l.mode != Mode::Managed) {
            let memo = (e.row.linked_by.clone(), json(l));
            let ok = match self.linkers.get(&memo) {
                Some(ok) => *ok,
                None => {
                    let ok = self.s.linker_reaches(&e.row.linked_by, l).map_err(|err| err.to_string())?;
                    self.linkers.insert(memo, ok);
                    ok
                }
            };
            if !ok {
                return Err(lapsed(&e.row.linked_by, l));
            }
        }
        match &e.row.link {
            // A read region's replica neither reads a live link (its product runs at the home) nor
            // issues a credential (the lease record is the home's): the read goes home.
            Some(l) if (l.mode == Mode::Live || (l.mode == Mode::Dynamic && !self.no_dynamic)) && self.s.db.is_read_only() => {
                self.home = true;
                Err(format!("{} {} is read at the home region", l.kind, l.r#ref))
            }
            Some(l) if l.mode == Mode::Live => {
                let p = self.s.provider_for(&l.kind, &l.r#ref).map_err(|e| e.to_string())?;
                p.read_in(&l.r#ref, &l.field, l, &mut self.reads).map_err(|err| format!("{} {}: {err}", l.kind, l.r#ref))
            }
            Some(l) if l.mode == Mode::Dynamic && self.no_dynamic => Err(format!("{} {} is dynamic: short-lived credentials aren't issued to a sync or a read with dynamic=false", l.kind, l.r#ref)),
            Some(l) if l.mode == Mode::Dynamic => {
                // A link that asks more than writing the key (a CA's) issues only while whoever
                // wrote it still reaches that, as they are now.
                let needs = self.s.link_needs(&e.row.project_id, &e.env, l).map_err(|err| format!("{} {}: {err}", l.kind, l.r#ref))?;
                if !needs.is_empty() && !self.s.maker_reaches(&e.row.linked_by, &needs).map_err(|err| err.to_string())? {
                    return Err(format!("{} {}: {} wrote this link and may no longer link it: someone who may links it again", l.kind, l.r#ref, e.row.linked_by));
                }
                let cred = self.s.links.credential(l).unwrap_or("default").to_string();
                let group = (e.row.env_id.clone(), l.kind.clone(), l.r#ref.clone(), format!("{cred}:{}", json(&l.options)));
                if !self.issued.contains_key(&group) {
                    let label = format!("roll secrets {} {} for {}", e.env, e.row.key, self.consumer);
                    let lease = names::new_id("lse", 16);
                    // Issued under an approval that ends (an elevation's `until`, decided for this
                    // key's own environment): no longer than it, down to the shortest a provider
                    // issues; roll revokes it at `until` (`finish`).
                    let cap = self.s.approval_for(self.caller, Action::Reveal, &Scope::at(&e.row.project_id, &e.env, &e.row.path)).map_err(|err| err.to_string())?;
                    let ttl = match cap.as_ref().and_then(|a| a.until) {
                        Some(u) => l.ttl_minutes().min(((u - code_sql::now_ms()).max(0) as u64).div_ceil(60_000)).max(crate::links::TTL_MIN),
                        None => l.ttl_minutes(),
                    };
                    if let Some(a) = cap {
                        let own = self.caller.approval.as_ref().is_some_and(|c| c.id == a.id);
                        self.capped.insert(lease.clone(), (a, e.env.clone(), own));
                    }
                    let homed = self.s.home_of(&l.kind, &l.r#ref).map_err(|err| err.to_string())?.as_deref() == Some(e.row.project_id.as_str());
                    let r = self
                        .s
                        .provider_for(&l.kind, &l.r#ref)
                        .and_then(|p| p.issue_lease(&l.r#ref, &cred, l, &label, ttl, &lease))
                        .map(|i| (i.parts, i.handle, l.clone(), (e.row.key.clone(), e.row.path.clone()), lease, (e.row.project_id.clone(), e.row.linked_by.clone(), homed)))
                        .map_err(|err| format!("{} {}: {err}", l.kind, l.r#ref));
                    self.issued.insert(group.clone(), r);
                }
                match &self.issued[&group] {
                    Ok((parts, ..)) => parts.get(&l.field).cloned().ok_or_else(|| format!("{} didn't issue {}", l.kind, l.field)),
                    Err(p) => Err(p.clone()),
                }
            }
            _ => match &e.row.value {
                Some(ct) => self.dek_of(&e.row.project_id).and_then(|dek| dek.open(&value_aad(&e.row.project_id, &e.row.id, e.row.version), ct).map_err(|_| "the stored value doesn't decrypt".to_string())),
                None => Ok(Value::default()),
            },
        }
    }

    /// The data key of `project`: this resolve's, or a sharing project's (cached).
    fn dek_of(&mut self, project: &str) -> std::result::Result<Dek, String> {
        if project == self.project {
            return Ok(self.dek.clone());
        }
        if let Some(d) = self.deks.get(project) {
            return Ok(d.clone());
        }
        let d = self.s.project(project).map_err(|_| format!("project {project}'s key isn't available"))?;
        self.deks.insert(project.to_string(), d.clone());
        Ok(d)
    }

    /// Whether `e`'s reference `r` (into `to`, another environment) may hand a value out: only
    /// while it's recorded where `to` asks for approved reveals (gated_links.rs), whoever reads.
    /// One lookup per link per resolve. Personal values are their person's, whose reads are asked.
    fn unlinked(&mut self, e: &Entry, to: &EnvRow, r: &refs::Ref) -> std::result::Result<(), String> {
        if !(to.protected && to.reveal_approval) || to.id == e.row.env_id || !e.row.owner.is_empty() {
            return Ok(());
        }
        let link = crate::gated_links::Link { from_env: e.row.env_id.clone(), from_path: e.row.path.clone(), from_key: e.row.key.clone(), to_env: to.id.clone(), to_path: r.path.clone(), to_key: r.key.clone() };
        let ok = match self.linked.get(&link) {
            Some(ok) => *ok,
            None => {
                let ok = self.s.db.read(|c| crate::gated_links::recorded(c, &link)).map_err(|err| err.to_string())?;
                if ok {
                    self.s.note_lasting_use(link.kind(), &link.id(), &link.to_env, &to.project_id);
                }
                self.linked.insert(link.clone(), ok);
                ok
            }
        };
        if ok { Ok(()) } else { Err(format!("{}: {}", r.display(), link.unrecorded(&e.env, &to.slug))) }
    }

    fn text(&mut self, e: &Entry, raw: &Value) -> (Value, Option<String>) {
        let (env, path) = (e.env.as_str(), e.row.path.as_str());
        let parts = refs::parse(raw.expose());
        if !parts.iter().any(|p| matches!(p, Part::Ref(..) | Part::Escaped)) {
            return (raw.clone(), None);
        }
        // One written before the limit: none of its folders is read.
        if refs::folders(parts.iter().filter_map(|p| if let Part::Ref(r, _) = p { Some(r) } else { None })) > refs::FOLDERS_MAX {
            return (raw.clone(), Some(format!("references more than {} folders", refs::FOLDERS_MAX)));
        }
        let mut out = zeroize::Zeroizing::new(String::new());
        let mut problem = None;
        for p in parts {
            match p {
                Part::Text(t) => out.push_str(t),
                Part::Escaped => out.push_str("${"),
                Part::Ref(r, text) => {
                    let (env, path) = match &r.env {
                        None => (env.to_string(), path.to_string()),
                        Some(e) => (e.clone(), r.path.clone()),
                    };
                    let there = Scope::at(self.project, &env, &path).key(&r.key);
                    let got = if let Err(Error::PolicyNever(why, _)) = self.caller.kept(Action::Reveal, &there) {
                        Err(format!("{}: {why}", r.display()))
                    } else if !self.caller.allows(Action::Reveal, &there) {
                        Err(format!("{}: no access to {env}", r.display()))
                    } else if self.env(&env).is_none() {
                        if self.s.db.read(|c| crate::deleted_envs::deleted(c, self.project, &env)).unwrap_or(false) {
                            Err(format!("{}: references {env}, which was deleted; recover it or change the reference", r.display()))
                        } else {
                            Err(format!("{}: no environment {env}", r.display()))
                        }
                    } else if let Err(p) = self.env(&env).map_or(Ok(()), |to| self.unlinked(e, &to, &r)) {
                        Err(p)
                    } else {
                        self.lookup(&env, &path, &r.key).map_err(|p| format!("{} {p}", r.display())).and_then(|e| match self.entry(&e) {
                            (v, None) => Ok(v),
                            (_, Some(p)) if p.starts_with("cycle") => Err(p),
                            (_, Some(p)) => Err(format!("{}: {p}", r.display())),
                        })
                    };
                    match got {
                        Ok(v) => out.push_str(v.expose()),
                        Err(p) => {
                            out.push_str(text);
                            problem.get_or_insert(p);
                        }
                    }
                }
            }
        }
        (Value::new(out.as_str()), problem)
    }

    /// Record the leases of the dynamic credentials this resolve issued; revoke them if that
    /// fails. Returns their ids.
    pub fn finish(self, slug: &str) -> Result<Vec<String>> {
        Ok(self.finish_with_ends(slug)?.into_keys().collect())
    }

    /// [`Resolver::finish`], with when each lease ends (ms), for an answer's `lease_ends`.
    pub fn finish_with_ends(self, _slug: &str) -> Result<BTreeMap<String, i64>> {
        if self.home {
            return Err(Error::Db(code_sql::Error::ReadOnly("a read of a live link or a dynamic credential goes to the home region".into())));
        }
        self.s.note_read(self.project, &self.read, self.caller);
        let issued: Vec<_> = self.issued.into_iter().filter_map(|((env_id, _, _, _), r)| r.ok().map(|(_, handle, link, at, id, linked)| (env_id, handle, link, at, id, linked))).collect();
        if issued.is_empty() {
            return Ok(BTreeMap::new());
        }
        let now = self.s.db.now_ms()?;
        let consumer = self.consumer.clone();
        let by = self.caller.did().to_string();
        // Under an approval that ends: the lease ends then too (the sweeper revokes it).
        let cap = |id: &str| self.capped.get(id).and_then(|(a, ..)| a.until).unwrap_or(i64::MAX);
        let project = self.project.to_string();
        let ends: BTreeMap<String, i64> = issued.iter().map(|(_, _, link, _, id, _)| (id.clone(), (now + link.ttl_minutes() as i64 * 60_000).min(cap(id)))).collect();
        crate::metrics::Counters::add(&self.s.counters.dynamic_issued, ends.len() as u64);
        let res = self.s.db.write(|c| {
            for (env_id, handle, link, (key, path), id, (holder, linked_by, was)) in &issued {
                // It may have changed hands while its product made this: then nothing is answered,
                // and the next read says why on the key.
                let homed = self.s.still_reached(holder, link, Some(linked_by), *was)?;
                c.execute(
                    "INSERT INTO leases (id, project_id, env_id, key, path, kind, link, handle, consumer, issued_at, expires_at, revoked_at, issued_by, homed) VALUES (?, ?, ?, ?, ?, 'dynamic', ?, ?, ?, ?, ?, NULL, ?, ?)",
                    params![id, project, env_id, key, path, json(link), json(handle), consumer, now, ends[id], by, i64::from(homed)],
                )?;
            }
            Ok::<_, Error>(())
        });
        if let Err(e) = res {
            self.s.revoke_gone(&project, issued.iter().map(|(_, handle, link, ..)| (link.clone(), serde_json::json!({ "handle": handle }))).collect());
            return Err(e);
        }
        // A credential an elevation let this read issue, which the request's own approval didn't
        // name (a reference into another environment): a row that names the elevation and its end.
        for (_, _, _, (key, path), id, _) in &issued {
            if let Some((a, env, false)) = self.capped.get(id) {
                let named = self.caller.clone().with_approval(a.clone());
                let until = a.until.map(crate::deleted::utc).unwrap_or_default();
                self.s.audit_now(&project, &named, "lease.issue", Some(env), Some(path), std::slice::from_ref(key), &format!("issued {key}'s dynamic credential ({id}) under elevation {}, ending by {until}", a.id));
            }
        }
        Ok(ends)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_digest_cache_drops_only_what_nobody_polled_lately() {
        let key = |who: &str, i: usize| (("prj".to_string(), "env".to_string(), format!("/f{i}"), String::new(), false), who.to_string());
        let digested = || std::sync::Arc::new(Digested { digest: String::new(), unvouched: Unvouched::default(), asked: BTreeMap::new(), passed: BTreeSet::new(), live: Vec::new(), keep: true, stamps: None });
        let cache = Digests::default();
        cache.put(key("poller", 0), "s".into(), digested());
        // One reader cycles through more folders than the node keeps, all between two of the
        // poller's polls: it only pushes out its own, oldest first.
        let last = DIGESTS_MAX * 2;
        for i in 1..=last {
            cache.put(key("cycler", i), "s".into(), digested());
        }
        assert!(cache.get(&key("poller", 0), "s").is_some(), "the poller's digest went");
        {
            let m = cache.cache.lock().unwrap();
            assert_eq!((m.by_key.len(), m.by_use.len(), m.by_reader["cycler"].len()), (READER_MAX + 1, READER_MAX + 1, READER_MAX));
            assert!(!m.by_key.contains_key(&key("cycler", last - READER_MAX)) && m.by_key.contains_key(&key("cycler", last - READER_MAX + 1)));
        }
        // Many readers, each within its cap, fill the node: the least recently used goes first,
        // and a poller that keeps polling stays.
        for r in 0..DIGESTS_MAX / READER_MAX * 2 {
            for i in 0..READER_MAX {
                cache.put(key(&format!("r{r}"), i), "s".into(), digested());
            }
            assert!(cache.get(&key("poller", 0), "s").is_some(), "the poller's digest went at reader {r}");
        }
        let m = cache.cache.lock().unwrap();
        assert_eq!((m.by_key.len(), m.by_use.len(), m.by_reader.values().map(BTreeSet::len).sum::<usize>()), (DIGESTS_MAX, DIGESTS_MAX, DIGESTS_MAX));
        // Each folder offered to its other readers only while one of them keeps a digest of it.
        assert_eq!(m.by_view.values().map(|s| s.readers).sum::<usize>(), DIGESTS_MAX);
        assert_eq!(m.by_view.len(), READER_MAX);
        assert!(!m.by_reader.contains_key("cycler"), "the least recently used went first");
    }
}
