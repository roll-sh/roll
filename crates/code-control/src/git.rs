//! code-git's [`GitBackend`] over code-store: `git clone/fetch/push` against roll code.
//!
//! A push to the default branch is a land request: it fast-forwards when it can, otherwise the
//! lander rebases the pushed commits onto the head (merging files server-side) or rejects the
//! push with the conflicting paths. git itself refuses to push a branch that isn't a
//! fast-forward of what it last fetched, so agents land with `git push origin HEAD:refs/land/main`
//! instead: a ref that's never stored, so there's nothing to fetch first. A push to any other
//! branch updates that branch and opens or revises its change.

use crate::model::{Lane, LandPolicy, RepoRow};
use crate::profile::{Contribution, Credit};
use crate::service::{LandOutcome, short_ref};
use crate::{Caller, Code, Error, cs_id};
use async_trait::async_trait;
use bytes::Bytes;
use code_git::{
    Access, Asked, Cost, Credentials, FetchPlan, FetchRequest, GitBackend, GitError, GitResult, Holds, Object, ObjectId, ReceiveOutcome,
    ReceiveRequest, Ref, RefList, RefStatus, RefUpdate, Who,
};
use code_store::{Asker, ChangesetId, Expect, Files, Kind, Oid, Part};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) async fn serve_read(
    axum::extract::State(code): axum::extract::State<Arc<Code>>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if req.uri().path().ends_with("/git-receive-pack") {
        return next.run(req).await;
    }
    // Who it is isn't known yet: starting goes by the address.
    let from = address(&req);
    // What it asks for is here before it takes a place to start. Only a POST asks for anything beside its address.
    let body = std::mem::take(req.body_mut());
    let (body, len) = match *req.method() == axum::http::Method::POST {
        true => match code.git_arrivals.whole(&from, body, code.config.git_asks_within).await {
            Ok((body, len)) => (body, Some(len)),
            Err(e) => return e.into_response(),
        },
        false => (axum::body::Body::empty(), None),
    };
    *req.body_mut() = body;
    req.headers_mut().remove(axum::http::header::TRANSFER_ENCODING);
    req.headers_mut().remove(axum::http::header::CONTENT_LENGTH);
    if let Some(len) = len {
        req.headers_mut().insert(axum::http::header::CONTENT_LENGTH, len.into());
    }
    let Some(asked) = Asked::new(code.git_budget.gate(), &from, code_git::server::LINE_WAIT).await else {
        return busy(&code);
    };
    req.extensions_mut().insert(asked.clone());
    req.extensions_mut().insert(from);
    code_git::server::offload(async move {
        let answer = next.run(req).await;
        asked.started();
        answer
    })
    .await
    .unwrap_or_else(|e| Error::Internal(e.into()).into_response())
}

/// No place in time. A node that stops sends the read on to the one that has the repo next.
pub(crate) fn busy(code: &Code) -> axum::response::Response {
    match code.git_budget.gate().is_closed() {
        true => roll_cluster::unavailable(std::time::Duration::from_millis(50)),
        false => code_git::server::busy_response(),
    }
}

/// The client's address, as roll's edge saw it, on whichever node it came in ([`roll_cluster::client_addr`]). An IPv6 client has a
/// whole /64 to choose from: that's one.
pub(crate) fn address(req: &axum::extract::Request) -> Who {
    let ip = roll_cluster::client_addr(req).and_then(|a| a.parse::<std::net::IpAddr>().ok()).map(|ip| ip.to_canonical());
    match ip {
        Some(std::net::IpAddr::V4(ip)) => Who::Address(format!("{ip}").into()),
        Some(std::net::IpAddr::V6(ip)) => Who::Address(format!("{}/64", std::net::Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64)).into()),
        None => Who::Unknown,
    }
}

/// Whose fetch it is: whose token it came with, whatever address or name it gives. `None`: it came without, and counts by its address.
pub(crate) fn whose(code: &Code, req: &axum::extract::Request) -> Option<Who> {
    if let Some(user) = req.extensions().get::<roll_auth::SignedIn>() {
        return Some(Who::Token(format!("user:{}", user.user).into()));
    }
    if let Some(g) = roll_auth::Grant::on(req.extensions()) {
        return Some(Who::Token(format!("grant:{}", g.id).into()));
    }
    let token = crate::credential(req.headers())?;
    if token.starts_with(crate::agents::GRANT_PREFIX) {
        return Some(Who::Token(format!("machine:{}", grant_of(code, "", &token).ok()?.machine_id).into()));
    }
    let id = match code.caller(Some(&token)).ok()? {
        Caller::Admin => "admin".into(),
        Caller::Owner { id, .. } => format!("owner:{id}"),
        Caller::App { id, .. } => format!("app:{id}"),
        Caller::Anonymous => return None,
    };
    Some(Who::Token(id.into()))
}

/// Whose push it is, for the places that an account has: the same whichever of its tokens it comes with. A person's are their session, the
/// tokens they made, their bots and their machines. An org's are its own tokens, its bots and its machines (a member's own token counts
/// with the member). All of the operator's are one.
pub(crate) fn pushes_for(code: &Code, req: &axum::extract::Request) -> Who {
    let account = |id: &str| Who::Token(format!("account:{id}").into());
    if let Some(user) = req.extensions().get::<roll_auth::SignedIn>() {
        return account(user.code_owner.as_deref().unwrap_or(&user.user));
    }
    if let Some(g) = roll_auth::Grant::on(req.extensions()) {
        return account(g.user.as_deref().unwrap_or("operator"));
    }
    let of = |token: &str| {
        if token.starts_with(crate::agents::GRANT_PREFIX) {
            return Some(account(&grant_of(code, "", token).ok()?.owner_id));
        }
        match code.caller(Some(token)).ok()? {
            Caller::Admin => Some(account("operator")),
            // (A bot's caller has its owner's id.)
            Caller::Owner { id, .. } => Some(account(&id)),
            Caller::App { .. } | Caller::Anonymous => None,
        }
    };
    crate::credential(req.headers()).and_then(|token| of(&token)).unwrap_or_else(|| address(req))
}

pub struct GitAdapter {
    code: Arc<Code>,
    /// Packs ask the database one after the other, however many are under way: a landing or a page always finds a connection.
    packs: code_sql::Turns,
}

/// Told of new changesets before they're stored.
pub(crate) type Before = Box<dyn Fn(&[ChangesetId]) -> anyhow::Result<()> + Send + Sync>;

/// [`code_store::Store::import_git`] on a thread of its own, with what the objects are counted in.
pub(crate) async fn import(
    store: &Arc<code_store::Store>, repo: &str, objects: Vec<(Kind, Bytes)>, counted: code_git::Counted, before: Option<Before>,
) -> anyhow::Result<code_store::ImportReport> {
    let (store, repo) = (store.clone(), repo.to_string());
    let imported = code_git::server::aside(async move {
        let _counted = counted;
        match &before {
            Some(before) => store.import_git_telling(&repo, objects, before).await,
            None => store.import_git(&repo, objects).await,
        }
    });
    imported.await.map_err(|_| anyhow::anyhow!("the import ended before its time"))?
}

impl GitAdapter {
    pub fn new(code: Arc<Code>) -> Arc<GitAdapter> {
        Arc::new(GitAdapter { packs: code.git_turns.clone(), code })
    }

    /// `owner/name` (renames followed) to the repo.
    fn repo(&self, path: &str) -> GitResult<RepoRow> {
        let (owner, name) = path.split_once('/').ok_or_else(|| GitError::NotFound(path.into()))?;
        match self.code.find_repo(owner, name) {
            Ok(r) => Ok(r),
            Err(Error::Moved(to)) => {
                let (o, n) = to.split_once('/').unwrap_or((&to, ""));
                self.code.find_repo(o, n).map_err(|e| untold(&e).unwrap_or_else(|| GitError::NotFound(path.into())))
            }
            Err(Error::NotFound(_)) => Err(GitError::NotFound(path.into())),
            Err(e) => Err(untold(&e).unwrap_or_else(|| internal(e))),
        }
    }

    async fn plan(&self, repo: &str, req: &FetchRequest, cost: &Cost) -> GitResult<FetchPlan> {
        let r = self.repo(repo)?;
        let wants: Vec<Oid> = req.wants.iter().map(to_store).collect();
        if let Some(part) = part_of(req)
            && let Some(p) = self.code.store.clone_plan(&r.id, &wants, part, &Watched(cost)).await.map_err(planned)?
        {
            cost.hold(Holds::Rest(((p.objects.capacity() + p.objects.len()) * size_of::<Oid>()) as u64)).await?;
            return Ok(FetchPlan {
                objects: p.objects.iter().map(to_git).collect(),
                shallow: p.shallow.iter().map(to_git).collect(),
                unshallow: req.client_shallow.iter().copied().filter(|id| p.objects.contains(&to_store(id))).collect(),
            });
        }
        if req.depth.is_some() || req.filter.is_some() || !req.client_shallow.is_empty() || req.deepen_relative {
            return code_git::walk::plan_fetch(self, repo, req, cost).await;
        }
        let haves: Vec<Oid> = req.haves.iter().map(to_store).collect();
        match self.code.store.objects_for_fetch(&r.id, &wants, &haves, &Watched(cost)).await {
            Ok(objects) => Ok(FetchPlan { objects: objects.iter().map(|(o, _)| to_git(o)).collect(), ..FetchPlan::default() }),
            // Wants that aren't commits or tags (a partial clone fetching blobs lazily).
            Err(e) if e.downcast_ref::<code_store::NotFound>().is_some() => code_git::walk::plan_fetch(self, repo, req, cost).await,
            Err(e) => Err(planned(e)),
        }
    }

    /// Whether `path` is a name its repo was renamed or moved away from.
    fn moved(&self, path: &str) -> bool {
        path.split_once('/').is_some_and(|(owner, name)| matches!(self.code.find_repo(owner, name), Err(Error::Moved(_))))
    }
}

/// What `req` is for a client that has nothing of it yet. `None`: it has some.
fn part_of(req: &FetchRequest) -> Option<Part> {
    use code_git::Filter;
    let files = match req.filter {
        None => Files::All,
        Some(Filter::BlobNone | Filter::TreeNone) => Files::None,
        Some(Filter::BlobLimit(n)) => Files::UpTo(n),
    };
    // A depth-one checkout filling in its history can consume the same pack as
    // a full clone. Re-sending its tip is legal and avoids walking each parent again.
    let unshallow = req.depth == Some(i32::MAX as u32) && req.client_shallow.len() == 1 && req.wants.contains(&req.client_shallow[0]);
    let part = Part { depth: req.depth.filter(|_| !unshallow), trees: req.filter != Some(Filter::TreeNone), files, most: None, by_pages: code_store::BY_PAGES };
    ((unshallow || (req.haves.is_empty() && req.client_shallow.is_empty())) && !req.deepen_relative).then_some(part)
}

/// `None`: `e` refuses whoever asked. Else that couldn't be told, which must never read as a refusal.
fn untold(e: &Error) -> Option<GitError> {
    match e {
        Error::Unavailable(m) => Some(GitError::Unavailable(m.clone())),
        Error::Internal(e) => Some(internal(format!("{e:#}"))),
        _ => None,
    }
}

/// A plan of the store's counts for its fetch.
struct Watched<'a>(&'a Cost);

impl code_store::Watch for Watched<'_> {
    fn step(&self, rows: usize, holds: usize) -> futures::future::BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move { Ok(self.0.step(rows as u64, Holds::Rest(holds as u64)).await?) })
    }

    fn is_long(&self) {
        self.0.is_long();
    }
}

/// Why the store made no plan: what [`Watched`] said, or its own trouble.
fn planned(e: anyhow::Error) -> GitError {
    e.downcast::<GitError>().unwrap_or_else(internal)
}

fn internal(e: impl std::fmt::Display) -> GitError {
    GitError::Internal(anyhow::anyhow!("{e}"))
}

/// The live machine grant `password` is, checked again for this request (`agents::grant`): one
/// whose person no longer reaches the repo, or whose org took its repos back from members'
/// machines, is refused saying so.
fn grant_of(code: &Code, repo: &str, password: &str) -> GitResult<crate::agents::store::GrantRow> {
    match crate::agents::grant(code, password) {
        Ok(Some(g)) => Ok(g),
        Ok(None) | Err(Error::Unauthorized) => Err(GitError::Unauthorized),
        Err(Error::NotFound(_)) => Err(GitError::NotFound(repo.into())),
        Err(e @ (Error::Forbidden(_) | Error::Coded(..))) => Err(GitError::Forbidden(e.to_string())),
        Err(e) => Err(untold(&e).unwrap_or_else(|| internal(e))),
    }
}

fn to_store(o: &ObjectId) -> Oid {
    Oid(o.0)
}

fn to_git(o: &Oid) -> ObjectId {
    ObjectId(o.0)
}

fn kind_to_store(k: code_git::Kind) -> Kind {
    match k {
        code_git::Kind::Commit => Kind::Commit,
        code_git::Kind::Tree => Kind::Tree,
        code_git::Kind::Blob => Kind::Blob,
        code_git::Kind::Tag => Kind::Tag,
    }
}

pub(crate) fn kind_to_git(k: Kind) -> code_git::Kind {
    match k {
        Kind::Commit => code_git::Kind::Commit,
        Kind::Tree => code_git::Kind::Tree,
        Kind::Blob => code_git::Kind::Blob,
        Kind::Tag => code_git::Kind::Tag,
    }
}

fn ok(name: &str) -> RefStatus {
    RefStatus { name: name.into(), result: Ok(()) }
}

fn rejected(name: &str, reason: impl Into<String>) -> RefStatus {
    RefStatus { name: name.into(), result: Err(reason.into()) }
}

#[async_trait]
impl GitBackend for GitAdapter {
    async fn authorize(&self, repo: &str, credentials: Option<&Credentials>, access: Access) -> GitResult<Option<String>> {
        // An agent machine's grant: its one repo, fetch (and push if it may), as the machine's
        // agent. Always scoped, even on an open daemon; looked up on every request.
        if let Some(c) = credentials.filter(|c| c.password.starts_with(crate::agents::GRANT_PREFIX)) {
            let g = grant_of(&self.code, repo, &c.password)?;
            let r = self.repo(repo)?;
            if r.id != g.repo_id {
                return Err(GitError::NotFound(repo.into()));
            }
            if access == Access::Write && !g.push {
                return Err(GitError::Forbidden(format!("this machine's grant for {} only fetches", r.full_name())));
            }
            return Ok(Some(format!("agent:{}", g.machine_name)));
        }
        // rolld's gate decided this request for a scoped token (docs/permissions.md): fetch is code
        // read, push write, deploy to the default branch. It pushes as the token.
        // It decided by the name in the URL, so a name the repo was moved away from opens nothing:
        // the rules on its name now were never asked (the API's routes answer such a name 301).
        // What it's called now isn't said: the gate didn't say this token may know.
        if let Some(c) = credentials.filter(|c| c.vouched) {
            if self.moved(repo) {
                return Err(GitError::Forbidden(format!("{repo} was renamed, and a token reaches a repo by the name it has now: point the remote at it (git remote set-url)")));
            }
            self.repo(repo)?;
            return Ok(Some(c.username.clone()));
        }
        let caller = self.code.caller(credentials.map(|c| c.password.as_str())).map_err(|e| untold(&e).unwrap_or(GitError::Unauthorized))?;
        let r = self.repo(repo)?;
        if !Code::can_read(&caller, &r) {
            return Err(if caller == Caller::Anonymous { GitError::Unauthorized } else { GitError::NotFound(repo.into()) });
        }
        if access == Access::Write {
            match self.code.check_write(&caller, &r) {
                Ok(()) => {}
                Err(Error::Unauthorized) => return Err(GitError::Unauthorized),
                Err(e) => return Err(untold(&e).unwrap_or_else(|| GitError::Forbidden(e.to_string()))),
            }
        }
        // The pusher is the token's owner, or the username given with an admin token.
        Ok(match (&caller, credentials) {
            (Caller::Owner { name, .. }, _) => Some(name.clone()),
            (_, Some(c)) if !c.username.is_empty() && c.username != "x-access-token" => Some(c.username.clone()),
            _ => caller.identity(),
        })
    }

    async fn refs(&self, repo: &str) -> GitResult<RefList> {
        let r = self.repo(repo)?;
        let mut refs: Vec<Ref> = self
            .code
            .store
            .refs(&r.id)
            .map_err(internal)?
            .into_iter()
            .map(|i| match i.tag {
                Some(tag) => Ref { name: i.name, oid: to_git(&tag), peeled: Some(to_git(&i.commit)) },
                None => Ref { name: i.name, oid: to_git(&i.commit), peeled: None },
            })
            .collect();
        if let Some((name, oid)) = self.code.green_ref(&r) {
            let at = refs.partition_point(|x| x.name < name);
            refs.insert(at, Ref { name, oid: to_git(&oid), peeled: None });
        }
        Ok(RefList { head: Some(code_store::full_ref(&r.default_branch)), refs })
    }

    /// Where the default branch was.
    async fn passed(&self, repo: &str) -> GitResult<Vec<ObjectId>> {
        let r = self.repo(repo)?;
        let Some(tip) = self.code.store.get_ref(&r.id, &code_store::full_ref(&r.default_branch)).map_err(internal)? else { return Ok(Vec::new()) };
        let passed = self.code.store.passed(&r.id, &tip).map_err(internal)?;
        Ok(passed.iter().map(to_git).collect())
    }

    async fn read_object(&self, repo: &str, oid: &ObjectId) -> GitResult<Option<Object>> {
        let r = self.repo(repo)?;
        let obj = self.code.store.git_object(&r.id, &to_store(oid)).await.map_err(internal)?;
        Ok(obj.map(|(kind, data)| Object { id: *oid, kind: kind_to_git(kind), data }))
    }

    async fn read_objects(&self, repo: &str, oids: &[ObjectId], limit: Option<u64>) -> GitResult<Vec<Option<Object>>> {
        let ids = oids.iter().map(to_store).collect::<Vec<_>>();
        let read = code_sql::in_turn(&self.packs, async {
            let r = self.repo(repo)?;
            self.code.store.git_objects(&r.id, &ids, limit).await.map_err(internal)
        })
        .await?;
        Ok(oids.iter().zip(read).map(|(&id, o)| o.map(|(kind, data)| Object {id, kind: kind_to_git(kind), data})).collect())
    }

    async fn line_of(&self, repo: &str, id: &ObjectId, most: usize) -> GitResult<Vec<(ObjectId, code_git::CommitInfo)>> {
        let line = self.code.store.commit_line(&self.repo(repo)?.id, &to_store(id), most).map_err(internal)?;
        line.iter().map(|(id, data)| Ok((to_git(id), code_git::headers(&to_git(id), data)?))).collect()
    }

    async fn trees(&self, repo: &str, oids: &[ObjectId], most: u64) -> GitResult<HashMap<ObjectId, bytes::Bytes>> {
        let ids: Vec<Oid> = oids.iter().map(to_store).collect();
        let trees = code_sql::in_turn(&self.packs, async { self.code.store.trees(&self.repo(repo)?.id, &ids, most).map_err(internal) }).await?;
        Ok(trees.into_iter().map(|(id, data)| (to_git(&id), data)).collect())
    }

    async fn kinds(&self, repo: &str, oids: &[ObjectId]) -> GitResult<HashMap<ObjectId, code_git::Kind>> {
        let ids: Vec<Oid> = oids.iter().map(to_store).collect();
        let kinds = code_sql::in_turn(&self.packs, async { self.code.store.object_kinds(&self.repo(repo)?.id, &ids).map_err(internal) }).await?;
        Ok(kinds.iter().map(|(id, k)| (to_git(id), kind_to_git(*k))).collect())
    }

    async fn blob_sizes(&self, repo: &str, oids: &[ObjectId]) -> GitResult<HashMap<ObjectId, u64>> {
        let ids: Vec<Oid> = oids.iter().map(to_store).collect();
        let sizes = code_sql::in_turn(&self.packs, async { self.code.store.blob_sizes(&self.repo(repo)?.id, &ids).map_err(internal) }).await?;
        Ok(sizes.iter().map(|(id, n)| (to_git(id), *n)).collect())
    }

    async fn plan_fetch(&self, repo: &str, req: &FetchRequest, cost: &Cost) -> GitResult<FetchPlan> {
        code_sql::in_turn(&self.packs.counted(cost.waited()), self.plan(repo, req, cost)).await
    }

    async fn takes_long(&self, repo: &str, req: &FetchRequest) -> GitResult<bool> {
        let Some(part) = part_of(req) else { return Ok(false) };
        let wants: Vec<Oid> = req.wants.iter().map(to_store).collect();
        code_sql::in_turn(&self.packs, async { self.code.store.takes_long(&self.repo(repo)?.id, &wants, part).map_err(internal) }).await
    }

    async fn stored_entries(
        &self, repo: &str, req: &FetchRequest, objects: &mut Vec<ObjectId>, lease: &Arc<code_git::Lease>,
    ) -> anyhow::Result<Option<futures::stream::BoxStream<'static, anyhow::Result<bytes::Bytes>>>> {
        let r = code_sql::in_turn(&self.packs, async { self.repo(repo) }).await?;
        let entries = self.code.pack_entries(&r.id, req, objects, lease).await;
        // Ref changes and owner acquisition already schedule refreshes.
        // Clone demand only needs to recover a missing or broken generation.
        if !matches!(entries, Ok(Some(_))) {
            self.code.schedule_pack(&r.id);
        }
        entries
    }

    async fn compact_entries(
        &self, repo: &str, objects: &[ObjectId], lease: &Arc<code_git::Lease>,
    ) -> anyhow::Result<Option<tokio::io::Take<tokio::fs::File>>> {
        code_sql::in_turn(&self.packs, async { self.code.compact_entries(&self.repo(repo)?.id, objects, lease).await }).await
    }

    async fn receive(&self, repo: &str, mut req: ReceiveRequest) -> GitResult<ReceiveOutcome> {
        let r = self.repo(repo)?;
        let mut out = ReceiveOutcome::default();
        // A machine's grant pushes the one ref it names (its thread's branch): create or update,
        // never a delete, another branch or a tag. Looked up again here. A grant names the default
        // branch only for an empty repo's first commit, and pushes it only while it's still absent.
        if let Some(c) = req.credentials.as_ref().filter(|c| c.password.starts_with(crate::agents::GRANT_PREFIX)) {
            let g = grant_of(&self.code, repo, &c.password)?;
            if g.repo_id != r.id {
                return Err(GitError::NotFound(repo.into()));
            }
            let default = code_store::full_ref(&r.default_branch);
            let empty = self.code.head(&r).map_err(internal)?.is_none();
            let allowed = |u: &code_git::RefUpdate| {
                !u.is_delete() && g.push_ref.as_deref() == Some(u.name.as_str()) && (u.name != default || (u.is_create() && empty))
            };
            if req.updates.iter().any(|u| !allowed(u)) {
                let why = |u: &code_git::RefUpdate| match &g.push_ref {
                    Some(name) if *name == u.name && u.name == default && !u.is_delete() => format!("{} has commits now: fetch first", r.default_branch),
                    Some(name) => format!("this machine's grant only pushes {name}"),
                    None => "this machine's grant only fetches".into(),
                };
                if req.atomic {
                    out.refs = req.updates.iter().map(|u| rejected(&u.name, if allowed(u) { "atomic push failed".into() } else { why(u) })).collect();
                    return Ok(out);
                }
                out.refs.extend(req.updates.iter().filter(|u| !allowed(u)).map(|u| rejected(&u.name, why(u))));
                req.updates.retain(|u| allowed(u));
                if req.updates.is_empty() {
                    return Ok(out);
                }
            }
        }
        // A bot pushes only its own branches, or the change it was asked on (docs/code/bots.md
        // §4.2); what it pushes is noted for the `bot_authored` blocker (§4.3). A machine's grant
        // for a bot's turn names its one ref already (`agents::code::grant_for` checked it).
        let mut bot_id = None;
        if let Some(c) = req.credentials.as_ref().filter(|c| !c.vouched) {
            if c.password.starts_with(crate::agents::GRANT_PREFIX) {
                bot_id = grant_of(&self.code, repo, &c.password)?.bot_id;
            } else {
                // (An error is no answer: a push whose caller can't be told isn't taken as somebody's who isn't a bot.)
                let caller = self.code.caller(Some(&c.password)).map_err(|e| untold(&e).unwrap_or(GitError::Unauthorized))?;
                if let Some(b) = caller.bot() {
                    bot_id = Some(b.bot.id.clone());
                    let allowed = |u: &code_git::RefUpdate| !u.is_delete() && b.may_push(&self.code, &r, &u.name);
                    if req.updates.iter().any(|u| !allowed(u)) {
                        let why = crate::bots::authority::bot_ref_refusal(&b.bot.handle);
                        if req.atomic {
                            out.refs = req.updates.iter().map(|u| rejected(&u.name, if allowed(u) { "atomic push failed".into() } else { why.clone() })).collect();
                            return Ok(out);
                        }
                        out.refs.extend(req.updates.iter().filter(|u| !allowed(u)).map(|u| rejected(&u.name, why.clone())));
                        req.updates.retain(|u| allowed(u));
                        if req.updates.is_empty() {
                            return Ok(out);
                        }
                    }
                }
            }
        }
        if !req.objects.is_empty() {
            let objects = req.objects.into_iter().map(|o| (kind_to_store(o.kind), o.data)).collect();
            // All that a bot is the first to bring is known as a bot's before it's stored, whichever refs it's for and whether they're
            // taken. What was here already is whose it was.
            let noted = bot_id.clone().map(|b| {
                let (code, repo) = (self.code.clone(), r.id.clone());
                Box::new(move |new: &[ChangesetId]| {
                    code.note_bot_writes(&repo, &new.iter().map(cs_id).collect::<Vec<_>>(), &b).map_err(|e| {
                        tracing::warn!(repo, error = %e, "noting what a bot pushed");
                        anyhow::anyhow!("roll couldn't note who wrote this just now: push it again in a moment")
                    })
                }) as Before
            });
            if let Err(e) = import(&self.code.store, &r.id, objects, req.counted, noted).await {
                let reason = format!("unpack failed: {e}");
                out.refs = req.updates.iter().map(|u| rejected(&u.name, reason.clone())).collect();
                return Ok(out);
            }
        }
        if req.atomic && req.updates.len() > 1 {
            // Every update is checked before any is applied; a land can still conflict, so an
            // atomic push may land the default branch alone.
            for u in &req.updates {
                if let Err(reason) = self.precheck(&r, u) {
                    out.refs = req.updates.iter().map(|x| rejected(&x.name, if x.name == u.name { reason.clone() } else { "atomic push failed".into() })).collect();
                    return Ok(out);
                }
            }
        }
        let credit = self.credit(req.credentials.as_ref());
        for u in &req.updates {
            let result = self.apply(&r, u, req.pusher.as_deref(), credit.as_ref(), bot_id.as_deref(), &mut out.messages).await;
            self.code.emit(
                &r.id,
                "push",
                json!({
                    "ref": u.name,
                    "before": (!u.old.is_zero()).then(|| u.old.to_hex()),
                    "after": (!u.new.is_zero()).then(|| u.new.to_hex()),
                    "pusher": req.pusher,
                    "accepted": result.is_ok(),
                    "reason": result.as_ref().err(),
                }),
            );
            if let (Some(b), Ok(())) = (bot_id.as_deref(), &result)
                && !u.is_delete()
                && let Ok(Some(cs)) = self.changeset_of(&r, &u.new)
            {
                self.code.audit_bot_write(&r.id, &cs_id(&cs), b);
            }
            let status = match result {
                Ok(()) => ok(&u.name),
                Err(reason) => rejected(&u.name, reason),
            };
            out.refs.push(status);
        }
        Ok(out)
    }
}

impl GitAdapter {
    /// A push to a queue repo's default branch: it becomes a change in the merge queue. The ref
    /// isn't updated (the queue lands it once it's tested), so git reports the push as rejected,
    /// with where it went.
    async fn enqueue_push(&self, r: &RepoRow, cs: ChangesetId, pusher: Option<&str>, credit: Option<&Credit>, messages: &mut Vec<String>) -> Result<(), String> {
        let queued = self.code.land_via_queue(r, &Caller::Admin, cs, Lane::Normal, pusher, credit).await.map_err(|e| match e {
            Error::Blocked(b) => format!("can't be queued: {}", b.iter().map(|b| b.message.as_str()).collect::<Vec<_>>().join("; ")),
            e => e.to_string(),
        })?;
        let number = queued["change"]["number"].as_u64().unwrap_or(0);
        let position = queued["position"].as_u64().unwrap_or(0);
        messages.push(format!("{} goes through the merge queue: it lands once its checks pass", r.default_branch));
        messages.push(format!("queued as change #{number} (position {position})"));
        messages.push(format!("watch it: roll code queue {}  ·  {}/changes/{number}", r.full_name(), self.code.web_url(r)));
        Err(format!("queued as change #{number} (position {position})"))
    }

    /// A push to the default branch of a repo whose rules require reviews becomes a change
    /// instead (the ref isn't updated), like a queue repo's.
    async fn review_gate(&self, r: &RepoRow, cs: &ChangesetId, messages: &mut Vec<String>) -> Result<(), String> {
        let blockers = self.code.direct_land_blockers(r, cs).await.map_err(|e| e.to_string())?;
        if blockers.is_empty() {
            return Ok(());
        }
        let (c, blockers) = self.code.needs_review_change(r, &Caller::Admin, cs, blockers).await.map_err(|e| e.to_string())?;
        let strict = blockers.iter().all(|b| b.kind == crate::ci::strict::STRICT);
        messages.push(if strict { format!("{} takes protected paths only once their checks pass", r.default_branch) } else { format!("{} needs review before anything lands on it", r.default_branch) });
        for b in blockers.iter().skip(1) {
            messages.push(format!("  {}", b.message));
        }
        messages.push(format!("opened change #{}: {}/changes/{}", c.number, self.code.web_url(r), c.number));
        Err(format!("{} required: opened as change #{}", if strict { "checks" } else { "review" }, c.number))
    }

    fn changeset_of(&self, r: &RepoRow, oid: &ObjectId) -> Result<Option<ChangesetId>, String> {
        self.code.store.changeset_of_git(&r.id, &to_store(oid)).map_err(|e| e.to_string())
    }

    fn precheck(&self, r: &RepoRow, u: &RefUpdate) -> Result<(), String> {
        let default = code_store::full_ref(&r.default_branch);
        if u.name == default && u.is_delete() {
            return Err("the default branch can't be deleted".into());
        }
        if let Some(target) = u.name.strip_prefix("refs/land/") {
            if u.is_delete() {
                return Err("refs/land/<branch> lands a push; there's nothing to delete".into());
            }
            crate::names::branch(target)?;
        } else if !u.name.starts_with("refs/heads/") && !u.name.starts_with("refs/tags/") {
            return Err("only branches, tags and refs/land/<branch> can be pushed".into());
        }
        if !u.is_delete() && !u.name.starts_with("refs/tags/") && self.changeset_of(r, &u.new)?.is_none() {
            return Err("missing objects".into());
        }
        Ok(())
    }

    /// Whose profile a push counts on: the person whose token pushed (theirs, or one rolld's gate
    /// signed them in with), or the person an agent's token or a machine's grant belongs to.
    fn credit(&self, credentials: Option<&Credentials>) -> Option<Credit> {
        let c = credentials?;
        if c.password.starts_with(crate::agents::GRANT_PREFIX) {
            let g = crate::agents::grant(&self.code, &c.password).ok()??;
            return self.code.credit_of(&g.owner_id, true);
        }
        if c.vouched {
            return crate::profile::GIT_PERSON.try_with(Clone::clone).ok().flatten();
        }
        self.code.caller(Some(&c.password)).ok().and_then(|caller| self.code.credit(&caller))
    }

    /// A ref update's outcome. One that finds the ref already where it wants it is done, and what follows it is done too, once.
    fn set_or_there(&self, r: &RepoRow, u: &RefUpdate, at: Option<(ChangesetId, Option<Oid>)>, result: anyhow::Result<()>) -> Result<(), String> {
        let Err(e) = result else { return Ok(()) };
        match self.code.store.ref_is(&r.id, &u.name, at) {
            Ok(true) => Ok(()),
            _ => Err(e.to_string()),
        }
    }

    async fn apply(&self, r: &RepoRow, u: &RefUpdate, pusher: Option<&str>, credit: Option<&Credit>, bot: Option<&str>, messages: &mut Vec<String>) -> Result<(), String> {
        self.precheck(r, u)?;
        let default = code_store::full_ref(&r.default_branch);
        let store = &self.code.store;
        let target = if u.name == default { Some(r.default_branch.clone()) } else { u.name.strip_prefix("refs/land/").map(str::to_string) };
        if let Some(target) = target {
            let cs = self.changeset_of(r, &u.new)?.ok_or("missing objects")?;
            if r.land_policy == LandPolicy::Queue && target == r.default_branch {
                return self.enqueue_push(r, cs, pusher, credit, messages).await;
            }
            if target == r.default_branch {
                self.review_gate(r, &cs, messages).await?;
            }
            // The head the client was told (`refs/land/…` isn't listed, so nothing is known there).
            let saw = if u.name == default && !u.is_create() { self.changeset_of(r, &u.old)? } else { None };
            return match self.code.land_for(r, Some(&target), cs, None, Asker::Push { saw }).await.map_err(|e| e.to_string())? {
                LandOutcome::Landed(l) => {
                    self.code.landed_by(credit, r, &l);
                    if l.already && l.changeset == cs {
                        messages.push(format!("{} is already on {target}", &u.new.to_hex()[..12]));
                    } else if !l.fast_forward {
                        messages.push(format!(
                            "landed {} as {} on {target} (rebased onto newer changes; run `git pull --rebase`)",
                            if l.count == 1 { "1 commit".to_string() } else { format!("{} commits", l.count) },
                            &l.git_commit.hex()[..12],
                        ));
                        if l.already {
                            messages.push("it landed before: to apply it again, make a new commit of it".into());
                        }
                        if !l.merged_paths.is_empty() {
                            messages.push(format!(
                                "merged server-side: {}",
                                l.merged_paths.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ")
                            ));
                        }
                    }
                    Ok(())
                }
                LandOutcome::Conflict(c) => {
                    messages.push(format!("conflict landing on {target}: {} changed since your base", if c.paths.len() == 1 { "a file".to_string() } else { format!("{} files", c.paths.len()) }));
                    for p in &c.paths {
                        let kind = serde_json::to_value(p.kind).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
                        messages.push(format!("  {} ({})", p.path.as_str(), kind.replace('_', "/")));
                    }
                    messages.push(format!("fetch, rebase onto {target}, resolve and push again"));
                    Err(format!("conflict: {}", c.paths.iter().map(|p| p.path.as_str()).collect::<Vec<_>>().join(", ")))
                }
            };
        }
        let expect = if u.is_create() {
            Expect::Absent
        } else {
            match self.changeset_of(r, &u.old)? {
                Some(cs) => Expect::Is(cs),
                None => return Err("stale info: fetch first".into()),
            }
        };
        if u.name.starts_with("refs/tags/") {
            let at = match self.changeset_of(r, &u.new)? {
                _ if u.is_delete() => None,
                Some(cs) => Some((cs, None)),
                None => Some((store.peel_tag(&r.id, &to_store(&u.new)).map_err(|e| e.to_string())?, Some(to_store(&u.new)))),
            };
            let result = match at {
                Some((_, Some(tag))) => store.update_tag(&r.id, &u.name, expect, tag).await,
                at => store.update_ref(&r.id, &u.name, expect, at.map(|(cs, _)| cs)).await,
            };
            return self.set_or_there(r, u, at, result);
        }
        // Any other branch: update it, then open or revise its change.
        let branch = short_ref(&u.name);
        if u.is_delete() {
            let result = store.update_ref(&r.id, &u.name, expect, None).await;
            self.set_or_there(r, u, None, result)?;
            if let Ok(Some(c)) = self.code.db.change_by_branch(&r.id, &branch) {
                let by = credit.filter(|c| !c.agent).map(|c| c.owner_id.as_str());
                let _ = self.code.close_change(&c, by);
            }
            return Ok(());
        }
        let cs = self.changeset_of(r, &u.new)?.ok_or("missing objects")?;
        let result = store.update_ref(&r.id, &u.name, expect, Some(cs)).await;
        self.set_or_there(r, u, Some((cs, None)), result)?;
        let head = cs_id(&cs);
        let existing = self.code.db.change_by_branch(&r.id, &branch).map_err(|e| e.to_string())?;
        let change = match existing {
            Some(c) if c.head == head => c,
            Some(c) => {
                if let Some(b) = bot {
                    self.code.note_bot_move(&c.id, Some(&head), b).map_err(|e| e.to_string())?;
                }
                self.code.revise_change_by(r, &Caller::Admin, &c, &json!({ "changeset": head }), credit).await.map_err(|e| e.to_string())?
            }
            None => {
                let info = store.info(&r.id, &cs).map_err(|e| e.to_string())?.ok_or("missing objects")?;
                let input = json!({
                    "title": info.summary,
                    "body": info.message.split_once('\n').map(|(_, b)| b.trim()).unwrap_or(""),
                    "changeset": head,
                });
                let made = crate::service::Made { bot, ..Default::default() };
                let c = self.code.create_change_with(r, &Caller::Admin, &input, Some(&branch), made).await.map_err(|e| e.to_string())?;
                // A pushed branch opens its change as the pusher, who hears how it ends.
                if let Some(credit) = credit
                    && !credit.agent
                {
                    self.code.db.set_opened_by(&c.id, &credit.owner_id).map_err(|e| e.to_string())?;
                }
                if let Some(credit) = credit {
                    self.code.credited(credit, &r.id, Contribution::Change, 1);
                }
                c
            }
        };
        messages.push(format!("change #{} ({}): {}/changes/{}", change.number, change.state.as_str(), self.code.web_url(r), change.number));
        Ok(())
    }
}
