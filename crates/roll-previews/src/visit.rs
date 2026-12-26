//! Signing in to a project's previews (`access: "team"`; docs/previews.md, "Access"), as roll
//! apps' sign-in-gated environments (`apps_control::visit`), Vercel Authentication and Netlify's
//! team access: only people signed in to roll who may open the project open its previews. A
//! preview's host never sees roll's session cookie, so a page load with no session of the
//! preview's own is sent to roll's dashboard (`/dashboard/previews/visit`), which asks the API,
//! as the person, for a one-use ticket (`POST /v1/previews/{id}/visit`, a minute) to the page they
//! wanted. The ticket goes back to the preview's own host ([`PATH`]), which trades it for a
//! host-only session cookie ([`cookie`], 12 hours) and sends them on. Tickets and sessions are
//! kept by their SHA-256, with the roll session that asked for the ticket; a session asks again
//! every `visitor_recheck` whether its person may still open the project and that roll session
//! still signs them in ([`crate::ports::Visitors`]), and ends when not (signing out of roll ends
//! it too). Tickets and sessions are only kept while the project has team access (read in the
//! same write), and changing the project's access ends every session. Share links and the CI
//! bypass still work; the preview's own link token lets nobody in (leaving `link` replaces it).

use crate::settings::Access;
use crate::{Engine, Error, Result};

/// Where a ticket comes back to on the preview's own host.
pub const PATH: &str = "/__roll/visit";
/// How long a ticket is good for, and a session.
pub(crate) const TICKET_MS: i64 = 60_000;
pub const SESSION_S: i64 = 12 * 3600;

/// The session cookie's name on a preview's hosts.
pub fn cookie(preview: &str) -> String {
    format!("roll_visit_{preview}")
}

/// A value for a URL's query: everything but RFC 3986's unreserved characters encoded.
pub(crate) fn encode(v: &str) -> String {
    const VALUE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
    percent_encoding::utf8_percent_encode(v, VALUE).to_string()
}

/// A path to send someone back to on the same site: one leading slash, no backslash (browsers
/// read `/\host` as `//host`) and no control character (browsers drop tabs and newlines, so
/// `/\t/host` would be `//host` too): those are percent-encoded.
pub(crate) fn local_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len() + 1);
    for c in p.chars() {
        match c {
            '\\' => out.push_str("%5C"),
            c if c.is_control() => {
                let mut b = [0u8; 4];
                for x in c.encode_utf8(&mut b).bytes() {
                    out.push_str(&format!("%{x:02X}"));
                }
            }
            c => out.push(c),
        }
    }
    format!("/{}", out.trim_start_matches('/'))
}

/// [`Engine::share_visit`], on the store: a link with a maker due to be asked about again needs
/// the engine (`engine`), and without one it couldn't be asked about (an error).
pub(crate) async fn share_visit(store: &crate::store::Store, engine: Option<&std::sync::Arc<Engine>>, preview: &str, token: &str, recheck: std::time::Duration) -> anyhow::Result<Option<crate::store::LiveShare>> {
    let Some(live) = store.share_live(preview, token)? else { return Ok(None) };
    maker_still_reaches(store, engine, preview, live, recheck).await
}

/// Webhook URL `token` of `preview` for exactly `path`, if it's live and its maker may still
/// open the project's previews (as [`share_visit`]).
pub(crate) async fn webhook_visit(store: &crate::store::Store, engine: Option<&std::sync::Arc<Engine>>, preview: &str, token: &str, service: &str, path: &str, recheck: std::time::Duration) -> anyhow::Result<Option<crate::store::LiveShare>> {
    let Some(live) = store.webhook_live(preview, token, service, path)? else { return Ok(None) };
    maker_still_reaches(store, engine, preview, live, recheck).await
}

/// A link a person made (a share link, a webhook URL) acts only at their rights now: checked at
/// most once a `recheck`, and revoked once they may no longer open the project's previews. Only an
/// answer that says so ends it, since nothing brings one back: a lookup that failed is an error
/// (the caller's 503), changes nothing, and the next request asks again.
async fn maker_still_reaches(store: &crate::store::Store, engine: Option<&std::sync::Arc<Engine>>, preview: &str, live: crate::store::LiveShare, recheck: std::time::Duration) -> anyhow::Result<Option<crate::store::LiveShare>> {
    let (share, maker_checked) = (live.id.clone(), live.maker_checked);
    let Some(maker) = live.maker.clone() else { return Ok(Some(live)) };
    let now = store.now_ms()?;
    if maker_checked > now - recheck.as_millis() as i64 {
        return Ok(Some(live));
    }
    let project = match store.row(preview) {
        Ok(row) => row.project_id,
        Err(Error::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let e = engine.ok_or_else(|| anyhow::anyhow!("roll previews is stopping"))?.clone();
    if tokio::task::spawn_blocking(move || e.maker_reaches(&maker, &project)).await?? {
        let _ = store.share_maker_checked(&share, now);
        return Ok(Some(live));
    }
    let webhook = store.webhooks(preview).ok().and_then(|all| all.into_iter().find(|w| w.id == share));
    let by = match &webhook {
        Some(w) => Some(w.created_by.clone()),
        None => store.shares(preview).ok().and_then(|all| all.into_iter().find(|s| s.id == share)).map(|s| s.created_by),
    }
    .unwrap_or_default();
    let ended = if webhook.is_some() { store.revoke_webhook(preview, &share) } else { store.revoke_share(preview, &share) };
    if ended.is_ok() {
        let what = if webhook.is_some() { "webhook URL" } else { "share link" };
        let _ = store.log(preview, &format!("{by}'s {what} ended: they may no longer open the project's previews"));
    }
    Ok(None)
}

/// Whether `project`'s bypass secret, made by `maker` and last asked about at `checked`, still
/// opens its previews: what a person made acts only at their rights now, as a share link does,
/// so its maker is asked about again at most once a `recheck`, and once they may no longer open
/// the project's previews the secret ends ([`Engine::end_bypass`]). A lookup that failed is an
/// error and ends nothing, as a share link's. The operator's (no maker,
/// and every secret from before makers were kept) always does. Asked at every use: the gate's
/// header, a test's snapshot, each converge that hands the hash to roll apps, and every pass for
/// the previews roll apps' own gate serves ([`Engine::tend_bypasses`]).
pub(crate) async fn bypass_visit(store: &crate::store::Store, engine: Option<&Engine>, project: &str, maker: Option<&str>, checked: i64, recheck: std::time::Duration) -> anyhow::Result<bool> {
    let Some(maker) = maker else { return Ok(true) };
    let now = store.now_ms()?;
    if checked > now - recheck.as_millis() as i64 {
        return Ok(true);
    }
    let e = engine.ok_or_else(|| anyhow::anyhow!("roll previews is stopping"))?;
    // As [`Engine::maker_reaches`], off the async workers (it reads roll's accounts).
    let reaches = match e.visitors.get().cloned() {
        None => true,
        Some(v) => {
            let about = (maker.to_string(), project.to_string());
            tokio::task::spawn_blocking(move || v.maker_reaches(&about.0, &about.1)).await??
        }
    };
    if reaches {
        let _ = store.bypass_maker_checked(project, now);
        return Ok(true);
    }
    e.end_bypass(project, maker);
    Ok(false)
}

/// Whether CI's OIDC `token` is one of `rules` (a project's `bypass_issuers`) takes, on a
/// preview whose repo mirrors `github` on GitHub (through a connected link): roll-oidc's one
/// verifier (the signature against the issuer's keys, `iss` exactly, `aud`, `exp` and `nbf`), its
/// shared-issuer rule asked again at every use (a rule never opens to every tenant of GitHub's),
/// then the subject's pattern, GitHub's ids under the default subject, and the claim rules.
/// `Err(Some(why))`: a token its issuer signed that a rule with no subject would have looked at,
/// but the mirror can't say which repository that is. Blocking: a key fetch goes through `fetch`.
pub(crate) fn oidc_admits(rules: &[crate::settings::BypassIssuer], keys: &roll_oidc::Keys, fetch: &dyn roll_oidc::Fetch, token: &str, github: Option<&crate::ports::GithubRepo>, now_s: i64) -> Result<(), Option<&'static str>> {
    let Ok(jwt) = roll_oidc::Jwt::parse(token) else { return Err(None) };
    let verified = |rule: &crate::settings::BypassIssuer| match keys.verify(Some(fetch), None, &jwt, &rule.issuer, &rule.audience, now_s) {
        Ok(()) => true,
        Err(e) => {
            if !matches!(e, roll_oidc::Error::Invalid(_)) {
                tracing::warn!(issuer = %rule.issuer, "a preview's bypass issuer's keys couldn't be had: {e}");
            }
            false
        }
    };
    let mut why = None;
    for rule in rules {
        let id = match rule.identity(github) {
            Ok(id) => id,
            // Said only of a token its issuer signed: anyone can send one that isn't.
            Err(reason) => {
                if why.is_none() && reason.is_some() && verified(rule) {
                    why = reason;
                }
                continue;
            }
        };
        if roll_oidc::check_identity(&rule.issuer, &id.subject, &rule.claims).is_err() || !verified(rule) {
            continue;
        }
        let pinned = id.github_ids.is_none_or(|(repo, owner)| jwt.matches("/repository_id", &repo.to_string()) && jwt.matches("/repository_owner_id", &owner.to_string()));
        if pinned && roll_oidc::admits(&rule.issuer, &id.subject, &rule.claims, &jwt).is_ok() {
            return Ok(());
        }
    }
    Err(why)
}

/// Share link `token` of `preview` was followed: who did isn't known (nobody signed in), only
/// that it was, once a day.
pub(crate) fn share_followed(store: &crate::store::Store, preview: &str, token: &str) {
    if let Ok(now) = store.now_ms() {
        let _ = store.share_opened(preview, token, now.div_euclid(86_400_000), now);
    }
}

impl Engine {
    /// Whether `user`, signed in as roll session `session`, may (still) open `project`'s
    /// previews: no while nothing says ([`Engine::visitors`] unset). It reads roll's accounts:
    /// call it off the async workers.
    pub fn may_open(&self, user: &str, session: &str, project: &str) -> bool {
        !session.is_empty() && self.visitors.get().is_some_and(|v| v.may_open(user, session, project))
    }

    /// Whether the maker of a share link (`usr_…`) may still open `project`'s previews, as a
    /// link's maker must: yes while nothing says ([`Engine::visitors`] unset: no accounts, only the
    /// operator makes links). A failed lookup is an error, never a no: what a no ends doesn't come
    /// back. It reads roll's accounts: call it off the async workers.
    pub fn maker_reaches(&self, user: &str, project: &str) -> anyhow::Result<bool> {
        self.visitors.get().map_or(Ok(true), |v| v.maker_reaches(user, project))
    }

    /// `project`'s bypass secret ends: `maker`, who made it, may no longer open its previews. Said
    /// in the activity of each preview it opened, which all converge again (roll apps holds a copy
    /// of its hash). One someone else rotated in since stays.
    fn end_bypass(&self, project: &str, maker: &str) {
        let Ok(Some(by)) = self.store.end_bypass(project, maker) else { return };
        for r in self.store.rows(Some(project)).unwrap_or_default() {
            if r.desired == crate::Desired::Active {
                let _ = self.store.log(&r.id, &format!("{by}'s bypass secret ended: they may no longer open the project's previews"));
            }
        }
        if let Err(e) = self.reconverge(project) {
            tracing::warn!(project = %project, error = %e, "previews: converging a project's previews again after its bypass secret ended");
        }
        self.kick();
    }

    /// Every bypass secret a person made, its maker asked about again once a `recheck`
    /// ([`bypass_visit`]): roll apps' gate checks the header against its own copy of the hash and
    /// asks nobody, and a settled preview isn't converged by itself, so without this a maker
    /// taken off the project would keep their way into the previews roll apps serves.
    pub(crate) async fn tend_bypasses(&self) {
        let recheck = crate::runtime::RuntimeConfig::default().visitor_recheck;
        let Ok(now) = self.store.now_ms() else { return };
        for (project, maker, checked) in self.store.bypass_makers_due(now - recheck.as_millis() as i64).unwrap_or_default() {
            // Not asked for sure: due still, so the next pass asks again.
            if let Err(e) = bypass_visit(&self.store, Some(self), &project, Some(&maker), checked, recheck).await {
                tracing::warn!(project = %project, error = %format!("{e:#}"), "previews: whether a bypass secret's maker may still open the project's previews couldn't be read");
            }
        }
    }

    /// Share link `token` of `preview`, if it's live: not revoked or past, and its maker may still
    /// open the project's previews, asked again (off the async workers: it reads roll's accounts)
    /// once last asked `recheck` ago. One whose maker may not ends now, said in the preview's
    /// activity. An error (the link or its maker couldn't be read) lets nobody in and ends
    /// nothing. Every request through a link asks (previews' proxy, and roll apps' for the
    /// previews it serves), so a revoked one stops at once.
    pub async fn share_visit(self: &std::sync::Arc<Self>, preview: &str, token: &str, recheck: std::time::Duration) -> anyhow::Result<Option<crate::store::LiveShare>> {
        share_visit(&self.store, Some(self), preview, token, recheck).await
    }

    /// Share link `token` of `preview` was followed ([`share_followed`]).
    pub fn share_followed(&self, preview: &str, token: &str) {
        share_followed(&self.store, preview, token);
    }

    /// The preview a roll apps environment (`pv-<id>`) is.
    pub fn preview_of_env(env: &str) -> Option<String> {
        env.strip_prefix("pv-").filter(|id| !id.is_empty()).map(|id| format!("pv_{id}"))
    }

    /// `POST /v1/previews/{id}/visit {to}`, as a person signed in to roll (`session`, their roll
    /// session): a one-use ticket to `to` (a URL at one of the preview's own hosts, under roll's
    /// preview domain or its project's own), as the URL that opens it. Only a preview whose
    /// project has team access gives one. The URL is the service's own on the host asked for (its
    /// scheme, host and port); only `to`'s path and query are kept.
    /// `handle` names them in the preview's activity and visitors once they're in.
    pub fn visit_ticket(&self, id: &str, user: &str, handle: &str, session: &str, to: &str) -> Result<String> {
        let row = self.store.row(id)?;
        if self.store.settings(&row.project_id)?.access != Access::Team {
            return Err(Error::BadRequest("this preview's project doesn't let people in by signing in (access: team)".into()));
        }
        let url = url::Url::parse(to).map_err(|_| Error::BadRequest("to is the URL of the page to open".into()))?;
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let ours = |found: Option<(String, String)>| found.is_some_and(|(p, _)| p == id);
        // Under roll's preview domain, or under the preview's own project's (roll apps' verified
        // wildcard): never another project's, whose names reach only its own previews.
        let origin = if let Some(label) = host.strip_suffix(&format!(".{}", self.cfg.domain)) {
            (!label.contains('.') && ours(self.store.service_for_host(label)?)).then(|| self.cfg.url(label))
        } else if let Some((label, base)) = host.split_once('.')
            && let Some(domain) = self.store.project_domain(&row.project_id)?.filter(|(b, _)| b == base)
        {
            ours(self.store.service_for_domain_host(label, base)?).then(|| self.cfg.url_in(Some(&domain), label))
        } else {
            None
        };
        let origin = origin.filter(|_| matches!(url.scheme(), "http" | "https")).ok_or_else(|| Error::BadRequest("to isn't at one of the preview's hosts".into()))?;
        if !self.may_open(user, session, &row.project_id) {
            return Err(Error::Forbidden("you can't open this project's previews".into()));
        }
        let ticket = format!("rlv_{}", crate::store::new_token());
        let until = self.store.now_ms()? + TICKET_MS;
        if !self.store.put_visit_ticket(&crate::store::bypass_hash(&ticket), id, &row.project_id, user, handle, session, until, None)? {
            return Err(Error::BadRequest("this preview's project doesn't let people in by signing in (access: team)".into()));
        }
        let mut path = url.path().to_string();
        if let Some(q) = url.query() {
            path = format!("{path}?{q}");
        }
        Ok(format!("{origin}{PATH}?ticket={ticket}&to={}", encode(&local_path(&path))))
    }
}

#[cfg(test)]
mod tests {
    use crate::ports::{ChangeInfo, NoSecrets, ServiceSpec, Source, Visitors};
    use crate::runtime::{Runtime, RuntimeConfig, Trees};
    use crate::settings::Access;
    use crate::{Engine, Preview, Settings, Store};
    use axum::http::{Request, header};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tower::ServiceExt;

    /// A signed-in person's session grant, as rolld's gate puts it beside their request on a
    /// route roll-access decides (every one but the ticket's).
    fn session_grant(who: &str) -> roll_auth::Grant {
        roll_auth::Grant { id: "ses_1".into(), name: "session".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(roll_auth::scope::Scope(Vec::new())), user: Some(format!("usr_{who}").into()), ask_otherwise: false, consented: false }
    }

    /// roll code, with no changes; `github`: the GitHub repository acme/web mirrors through a
    /// connected link, as a test sets it.
    #[derive(Default)]
    struct NoCode {
        github: Arc<parking_lot::Mutex<Option<crate::ports::GithubRepo>>>,
    }

    #[async_trait::async_trait]
    impl Source for NoCode {
        async fn open_changes(&self, _: &str) -> anyhow::Result<Vec<ChangeInfo>> {
            Ok(Vec::new())
        }
        async fn change(&self, _: &str) -> anyhow::Result<Option<ChangeInfo>> {
            Ok(None)
        }
        async fn head(&self, _: &str, _: Option<&str>) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
        async fn services(&self, _: &str, _: &str) -> anyhow::Result<Vec<ServiceSpec>> {
            Ok(Vec::new())
        }
        /// Ada's note on `/hello`, as roll code names the person who posted it.
        async fn feedback(&self, _: &str) -> anyhow::Result<Vec<crate::notes::Note>> {
            Ok(vec![crate::notes::Note { id: "rev_1".into(), path: "/hello".into(), selector: "h1".into(), note: "bigger".into(), by: "ada".into(), at: 1, replies: Vec::new(), crop: false, crop_as: None, crop_own: false, seen: Default::default(), outside: false, work: None, assignee: None, priority: None, person: true }])
        }
        async fn report(&self, _: &Preview, _: &Settings) {}
        async fn forget(&self, _: &Preview, _: Option<&str>) {}
        fn nudges(&self) -> Option<tokio::sync::broadcast::Receiver<()>> {
            None
        }
        async fn github_repo(&self, repo: &str) -> anyhow::Result<Option<crate::ports::GithubRepo>> {
            Ok(self.github.lock().clone().filter(|_| repo == "acme/web"))
        }
    }

    struct NoTrees;

    #[async_trait::async_trait]
    impl Trees for NoTrees {
        async fn prepare(&self, _: &dyn code_preview::isolation::Isolation, _: &code_preview::isolation::Job, _: &str, _: &str, _: Option<&str>) -> anyhow::Result<()> {
            Ok(())
        }
        async fn run(&self, _: &Arc<dyn code_preview::isolation::Isolation>, _: &code_preview::config::CheckSpec, _: &str, _: &str, _: &[(String, String)], _: Option<code_preview::isolation::Network>, _: Option<code_preview::docker::Watch>) -> anyhow::Result<code_preview::runner::RunOutput> {
            anyhow::bail!("no trees here")
        }
    }

    /// Ada may open the project while `project` holds, through her roll session `ses_1` while
    /// `signed_in` does.
    struct Ada {
        project: AtomicBool,
        signed_in: AtomicBool,
    }

    impl Visitors for Ada {
        fn may_open(&self, user: &str, session: &str, _project: &str) -> bool {
            user == "usr_ada" && session == "ses_1" && self.signed_in.load(Ordering::SeqCst) && self.project.load(Ordering::SeqCst)
        }
        fn maker_reaches(&self, user: &str, _project: &str) -> anyhow::Result<bool> {
            Ok(user == "usr_ada" && self.project.load(Ordering::SeqCst))
        }
        fn names_of(&self, user: &str) -> anyhow::Result<crate::ports::Names> {
            Ok(crate::ports::Names { handle: if user == "usr_ada" { "ada".into() } else { String::new() }, github: Vec::new(), owner: None })
        }
    }

    /// A page load goes to roll's dashboard to sign in (the link's token lets nobody in, and is
    /// taken off the URL); a ticket is only for a person who may open the project and only to
    /// the preview's hosts, at the service's own scheme and port, and is used once, on its own
    /// preview; the session's cookie never reaches the app, and junk under its name doesn't shut
    /// it out; signing out of roll, the person losing the project, or a change of access (which
    /// also replaces the link's token) ends it. The session holder gets the feedback button (its
    /// script, sending notes to roll where they post as themselves, and the page's notes by
    /// name); nobody without a session does. Share links and the CI bypass still open it, with
    /// no button. Who signed in goes in the activity once per session, and in its visitors; a
    /// share link once a day. What a person made (a share link, the bypass secret, a deploy hook)
    /// works only while they may still open the project's previews.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_signed_in_person_gets_into_a_team_preview() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("ws.db")), Default::default()).unwrap());
        // Ada is a developer of someone else's project, as a teammate is: the ticket's route has no
        // role decided (roll-access has no row for a person's browser session), and still finds it.
        let project = ws.create("usr_owner", "shop", "", None).unwrap().id;
        struct Addresses;
        impl roll_workspace::People for Addresses {
            fn person(&self, user: &str) -> Option<roll_workspace::Person> {
                let h = user.strip_prefix("usr_")?;
                Some(roll_workspace::Person { handle: h.into(), email: Some(format!("{h}@example.com")), admin: false })
            }
        }
        ws.set_people(Arc::new(Addresses));
        let (_, invite) = ws.invite(&roll_workspace::Actor::operator(), &project, "ada@example.com", "developer", None).unwrap();
        ws.accept("usr_ada", invite.split("token=").nth(1).unwrap(), None).unwrap();
        let new = crate::store::New {
            project_id: project.clone(),
            key: "pr1".into(),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some("chg_1".into()),
            branch: None,
            number: Some(1),
            title: "t".into(),
            github_pr: Some(1),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let (row, _) = store.create(&new).unwrap();
        let id = row.id.clone();
        store.want_service(&id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        // Another preview of the project.
        let (other, _) = store.create(&crate::store::New { key: "pr2".into(), number: Some(2), github_pr: Some(2), change_id: Some("chg_2".into()), ..new.clone() }).unwrap();
        store.want_service(&other.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let team = Settings { access: Access::Team, ..Default::default() };
        store.put_settings(&project, &team).unwrap();
        let cfg = RuntimeConfig { domain: "preview.test".into(), dashboard: Some("https://roll.test".into()), visitor_recheck: std::time::Duration::ZERO, ..Default::default() };
        let rt = Runtime::new(cfg, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store.clone());
        let engine = Engine::new(crate::engine::Config { domain: "preview.test".into(), ..Default::default() }, store.clone(), ws, Arc::new(NoCode::default()), Vec::new(), rt.clone(), Arc::new(NoSecrets), Box::new(|| false));
        rt.attach(&engine);
        let ada = Arc::new(Ada { project: AtomicBool::new(true), signed_in: AtomicBool::new(true) });
        let _ = engine.visitors.set(ada.clone());
        // The app: says what it saw, cookies included.
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = upstream.local_addr().unwrap();
        rt.pretend_running(&id, "web", up);
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let cookies = head.lines().find_map(|l| l.strip_prefix("cookie: ").or_else(|| l.strip_prefix("Cookie: "))).unwrap_or("").to_string();
                    // A page (for the button's tag); anything else, what it saw.
                    let (kind, body) = if path == "/page.html" { ("text/html", "<html><head></head><body>hi</body></html>".to_string()) } else { ("text/plain", format!("service saw {path} with cookies [{cookies}]")) };
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                });
            }
        });
        let app = crate::api::router(engine.clone()).layer(axum::middleware::from_fn_with_state(rt.clone(), crate::runtime::route));
        // (status, Location, Set-Cookie, body)
        let send = |req: Request<axum::body::Body>| {
            let app = app.clone();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let h = |n: header::HeaderName| r.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                let (status, location, cookie) = (r.status().as_u16(), h(header::LOCATION), h(header::SET_COOKIE));
                let body = String::from_utf8_lossy(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).to_string();
                (status, location, cookie, body)
            }
        };
        let host = "web-pr1-shop.preview.test";
        let visit = |path: &str, accept: &str, cookie: Option<&str>| {
            let mut b = Request::get(path).header(header::HOST, host).header(header::ACCEPT, accept);
            if let Some(c) = cookie {
                b = b.header(header::COOKIE, c);
            }
            send(b.body(axum::body::Body::empty()).unwrap())
        };
        let ask_in = |preview: &str, who: Option<&str>, to: &str| {
            let mut req = Request::post(format!("/v1/previews/{preview}/visit")).body(axum::body::Body::from(serde_json::json!({ "to": to }).to_string())).unwrap();
            if let Some(user) = who {
                req.extensions_mut().insert(roll_auth::SignedIn { user: user.into(), handle: user.trim_start_matches("usr_").into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            }
            send(req)
        };
        let ask = |who: Option<&str>, to: &str| ask_in(&id, who, to);
        // Signing in, then the ticket traded on the preview's host: the session's cookie. The
        // ticket's URL is the service's own, whatever scheme and port `to` named.
        let sign_in = || async {
            let (status, _, _, body) = ask(Some("usr_ada"), &format!("https://{host}:9999/hello?x=1")).await;
            assert_eq!(status, 200, "{body}");
            let url = serde_json::from_str::<serde_json::Value>(&body).unwrap()["url"].as_str().unwrap().to_string();
            let pq = url.strip_prefix(&format!("http://{host}/")).map(|p| format!("/{p}")).unwrap_or_else(|| panic!("{url}"));
            assert!(pq.starts_with("/__roll/visit?ticket=rlv_") && pq.ends_with("&to=%2Fhello%3Fx%3D1"), "{url}");
            let (status, location, cookie, _) = visit(&pq, "text/html", None).await;
            assert_eq!((status, location.as_str()), (302, "/hello?x=1"));
            assert!(cookie.contains("HttpOnly") && cookie.contains("Max-Age=43200"), "{cookie}");
            let session = cookie.split(';').next().unwrap().to_string();
            assert!(session.starts_with(&format!("roll_visit_{id}=rls_")), "{cookie}");
            (pq, session)
        };

        // No session: the link's token is taken off the URL, and a page load goes to roll's
        // dashboard; anything else is a 401.
        let token = store.access(&id).unwrap().unwrap().token;
        let (status, location, ..) = visit(&format!("/hello?roll_access={token}"), "text/html", None).await;
        assert_eq!((status, location.as_str()), (302, "/hello"));
        let (status, location, ..) = visit("/hello", "text/html", None).await;
        assert_eq!(status, 302);
        assert!(location.starts_with(&format!("https://roll.test/dashboard/previews/visit?preview={id}&to=http%3A%2F%2Fweb-pr1-shop.preview.test%2Fhello")), "{location}");
        assert_eq!(visit("/hello", "application/json", None).await.0, 401);
        // A ticket: only for a person who may open the project, only to the preview's own hosts,
        // and only good on its own preview.
        assert_eq!(ask(None, &format!("http://{host}/")).await.0, 403, "a token isn't a person");
        assert_eq!(ask(Some("usr_ada"), "http://evil.example/").await.0, 400);
        assert_eq!(ask_in(&other.id, Some("usr_ada"), &format!("http://{host}/")).await.0, 400, "another preview's host");
        let (_, _, _, body) = ask(Some("usr_ada"), &format!("http://{host}/")).await;
        let url = serde_json::from_str::<serde_json::Value>(&body).unwrap()["url"].as_str().unwrap().to_string();
        let elsewhere = Request::get(url.strip_prefix(&format!("http://{host}")).unwrap()).header(header::HOST, "web-pr2-shop.preview.test").body(axum::body::Body::empty()).unwrap();
        let (status, _, cookie, _) = send(elsewhere).await;
        assert_eq!((status, cookie.as_str()), (401, ""), "a ticket for one preview opens no other");
        let opened = |what: &str| store.activity(&id).unwrap().iter().filter(|a| a.message == what).count();
        let (pq, session) = sign_in().await;
        assert_eq!(opened("ada opened it (signed in to roll)"), 1, "the activity names who signed in");
        assert_eq!(visit(&pq, "text/html", None).await.0, 401, "a ticket is used once");
        // In: the app never sees the session (or the link's token), and junk under the session's
        // name (a sibling preview's host can set it on the parent domain) doesn't shut it out.
        let (status, _, _, body) = visit("/hello", "application/json", Some(&format!("a=b; roll_visit_{id}=junk; {session}; roll_access_{id}={token}"))).await;
        assert_eq!((status, body.as_str()), (200, "service saw /hello with cookies [a=b]"));
        assert_eq!(opened("ada opened it (signed in to roll)"), 1, "once per session, not per request");
        // With a second service, a browser's page load hands their session on to it (docs/previews.md,
        // "Its own services"): a one-use ticket that host trades for a session of its own, which
        // lets them in there and is no news in the activity.
        store.want_service(&id, "api", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        rt.pretend_running(&id, "api", up);
        // (a browser's navigation, or a page's own request)
        let at = |host: &'static str, path: &str, navigation: bool, cookie: Option<&str>| {
            let mut b = Request::get(path).header(header::HOST, host).header("sec-fetch-dest", if navigation { "document" } else { "empty" }).header("sec-fetch-mode", if navigation { "navigate" } else { "cors" });
            if let Some(c) = cookie {
                b = b.header(header::COOKIE, c);
            }
            send(b.body(axum::body::Body::empty()).unwrap())
        };
        let (status, location, ..) = at(host, "/hello", true, Some(&session)).await;
        let on = location.strip_prefix("http://api-pr1-shop.preview.test").unwrap_or_else(|| panic!("{status} {location}")).to_string();
        assert!(status == 302 && on.starts_with("/__roll/pass?ticket=rlv_") && on.ends_with("&from=web&to=%2Fhello"), "{location}");
        let (status, location, cookie, _) = at("api-pr1-shop.preview.test", &on, true, None).await;
        let theirs = cookie.split(';').next().unwrap().to_string();
        assert!(status == 302 && location == "http://web-pr1-shop.preview.test/hello" && theirs.starts_with(&format!("roll_visit_{id}=rls_")) && theirs != session, "{status} {location} {cookie}");
        assert_eq!(at("api-pr1-shop.preview.test", "/hello", false, Some(&theirs)).await.3, "service saw /hello with cookies []");
        assert_eq!(at("api-pr1-shop.preview.test", &on, true, None).await.2, "", "a ticket is used once");
        assert_eq!(opened("ada opened it (signed in to roll)"), 1, "the same visit");
        store.drop_service(&id, "api").unwrap();
        let (status, _, _, body) = send(Request::get(format!("/v1/previews/{id}/visitors")).body(axum::body::Body::empty()).unwrap()).await;
        let visitors: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!((status, visitors[0]["who"].as_str(), visitors.as_array().map(Vec::len)), (200, Some("ada"), Some(1)), "{body}");
        // The feedback button: its script sends notes to the preview in roll's dashboard (where
        // the person, signed in, posts them as themselves), and the page's notes name who left
        // them. Nobody without a session gets either.
        let target = format!("\"https://roll.test/dashboard/projects/{project}/previews?preview={id}\"");
        let (status, _, _, script) = visit("/__roll/feedback.js", "*/*", Some(&session)).await;
        assert!(status == 200 && script.contains(&target), "{status} {script}");
        let (status, _, _, notes) = visit("/__roll/feedback.json?path=%2Fhello", "*/*", Some(&session)).await;
        assert_eq!(status, 200);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&notes).unwrap()[0]["by"], "ada");
        assert_eq!(visit("/__roll/feedback.js", "*/*", None).await.0, 401);
        assert_eq!(visit("/__roll/feedback.json?path=%2Fhello", "*/*", None).await.0, 401);
        // A session holder's page load carries the button's tag.
        let (status, _, own, page) = visit("/page.html", "text/html", Some(&session)).await;
        assert!(status == 200 && page.contains(std::str::from_utf8(crate::runtime::FEEDBACK_TAG).unwrap()), "{status} {page}");
        // And starts their visit: a random id in a cookie of this host, for the browser's session,
        // which ties their requests through roll to a note they leave. The app never sees it.
        assert!(own.starts_with(&format!("roll_own_{id}=")) && own.contains("HttpOnly") && !own.contains("Max-Age"), "{own}");
        let mine = format!("{session}; {}", own.split(';').next().unwrap());
        let (_, _, again, body) = visit("/cart", "application/json", Some(&mine)).await;
        assert_eq!((again.as_str(), body.as_str()), ("", "service saw /cart with cookies []"));
        visit("/api/pay", "application/json", Some(&mine)).await;
        // Someone else's visit (the same person in another browser, even), and a request with none.
        let (_, _, other, _) = visit("/page.html", "text/html", Some(&session)).await;
        visit("/account", "application/json", Some(&format!("{session}; {}", other.split(';').next().unwrap()))).await;
        visit("/nobody", "application/json", Some(&session)).await;
        // The page's button asks roll to keep theirs for the note being written: from the page's
        // own origin only, and what comes back is a token and a count, never the lines.
        let ask_own = |cookie: &str, origin: &str| send(Request::post(crate::runtime::OWN_REQUESTS_PATH).header(header::HOST, host).header(header::ORIGIN, origin).header(header::COOKIE, cookie).body(axum::body::Body::empty()).unwrap());
        assert_eq!(ask_own(&mine, "https://evil.example").await.0, 403);
        let (status, _, _, body) = ask_own(&mine, &format!("http://{host}")).await;
        let kept: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!((status, kept["count"].as_u64()), (201, Some(3)), "{body}");
        assert!(!body.contains("/cart"), "{body}");
        let through = kept["through"].as_str().unwrap().to_string();
        // Ada's note (`rev_1`) takes them: its author only, a token once, newest first, nobody
        // else's among them.
        let attach = |who: &str, through: &str| {
            let mut req = Request::post(format!("/v1/previews/{id}/notes/rev_1/requests")).header(header::CONTENT_TYPE, "application/json").body(axum::body::Body::from(serde_json::json!({ "through": through }).to_string())).unwrap();
            req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            // As rolld's gate sends it: roll-access decided this route by their role.
            req.extensions_mut().insert(session_grant(who));
            send(req)
        };
        assert!(matches!(engine.attach_requests(&id, "rev_1", &through, Some(&["bob".to_string()])).await, Err(crate::Error::Forbidden(_))), "someone else's note");
        let (status, _, _, body) = attach("ada", &through).await;
        assert_eq!((status, serde_json::from_str::<serde_json::Value>(&body).unwrap()["requests"].as_u64()), (200, Some(3)), "{body}");
        assert_eq!(attach("ada", &through).await.0, 404, "a token is taken once");
        let notes = || async {
            let (_, _, _, body) = send(Request::get(format!("/v1/previews/{id}/notes")).body(axum::body::Body::empty()).unwrap()).await;
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["notes"][0]["requests"].clone()
        };
        let lines = notes().await;
        let paths: Vec<&str> = lines.as_array().unwrap().iter().map(|l| l["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["/api/pay", "/cart", "/page.html"], "{lines}");
        assert_eq!((lines[0]["method"].as_str(), lines[0]["status"].as_u64(), lines[0]["service"].as_str(), lines[0].get("outside")), (Some("GET"), Some(200), Some("web"), None), "{lines}");
        // At most 50 of them, however many there were.
        for n in 0..55 {
            visit(&format!("/n/{n}"), "application/json", Some(&mine)).await;
        }
        let (_, _, _, body) = ask_own(&mine, &format!("http://{host}")).await;
        assert_eq!(serde_json::from_str::<serde_json::Value>(&body).unwrap()["count"].as_u64(), Some(50), "{body}");
        // Where the project keeps traces, a request without a trace of its own gets one from
        // roll's proxy, and its line names it; a note's line only while the preview keeps it.
        store.put_settings(&project, &Settings { traces: true, ..team.clone() }).unwrap();
        visit("/traced", "application/json", Some(&mine)).await;
        let (_, _, _, body) = send(Request::get(format!("/v1/previews/{id}/requests")).body(axum::body::Body::empty()).unwrap()).await;
        let traced = serde_json::from_str::<serde_json::Value>(&body).unwrap()["requests"][0].clone();
        assert!(traced["path"] == "/traced" && traced["trace"].as_str().is_some_and(|t| t.len() == 32 && crate::engine::traces::traceparent_trace(&format!("00-{t}-{}-01", crate::engine::traces::PROXY_SPAN)).as_deref() == Some(t)), "{traced}");
        assert_eq!(crate::engine::traces::traceparent_trace("00-00000000000000000000000000000000-0000000000000001-01"), None);
        store.put_settings(&project, &team).unwrap();
        // A fork's preview's paths are its code's words: marked outside, as its request log is.
        store.update(&id, |r| r.trusted = false).unwrap();
        assert_eq!(notes().await[0]["outside"], true);
        store.update(&id, |r| r.trusted = true).unwrap();
        // A URL with the link's token is the same URL without it.
        let (status, location, ..) = visit(&format!("/hello?roll_access={token}&y=2"), "text/html", Some(&session)).await;
        assert_eq!((status, location.as_str()), (302, "/hello?y=2"));
        // Signing out of roll ends it, and it stays ended.
        ada.signed_in.store(false, Ordering::SeqCst);
        assert_eq!(visit("/hello", "application/json", Some(&session)).await.0, 401);
        ada.signed_in.store(true, Ordering::SeqCst);
        assert_eq!(visit("/hello", "application/json", Some(&session)).await.0, 401);
        // Ada loses the project: the session ends, and stays ended.
        let (_, session) = sign_in().await;
        ada.project.store(false, Ordering::SeqCst);
        assert_eq!(visit("/hello", "application/json", Some(&session)).await.0, 401);
        assert_eq!(ask(Some("usr_ada"), &format!("http://{host}/")).await.0, 403);
        ada.project.store(true, Ordering::SeqCst);
        assert_eq!(visit("/hello", "application/json", Some(&session)).await.0, 401);
        // A way back off the site lands on the site; a change of access ends every session.
        let (status, _, _, body) = ask(Some("usr_ada"), &format!("http://{host}/")).await;
        let url = serde_json::from_str::<serde_json::Value>(&body).unwrap()["url"].as_str().unwrap().to_string();
        let off = format!("{}&to=%2F%2Fevil.example%2F", url.strip_prefix(&format!("http://{host}")).unwrap().split("&to=").next().unwrap());
        let (s2, location, cookie, _) = visit(&off, "text/html", None).await;
        assert_eq!((status, s2, location.as_str()), (200, 302, "/evil.example/"));
        let session = cookie.split(';').next().unwrap().to_string();
        assert_eq!(visit("/hello", "application/json", Some(&session)).await.0, 200);
        store.put_settings(&project, &Settings { access: Access::Link, ..Default::default() }).unwrap();
        store.put_settings(&project, &team).unwrap();
        assert_eq!(visit("/hello", "application/json", Some(&session)).await.0, 401);
        assert_ne!(store.access(&id).unwrap().unwrap().token, token, "leaving link access replaces the link's token");
        // Share links and the CI bypass still open it.
        let (_, link) = engine.share(&id, 1, "ada", Some("usr_ada"), "", false).unwrap();
        let link = link.strip_prefix(&format!("http://{host}")).unwrap();
        let (status, _, cookie, _) = visit(link, "text/html", None).await;
        assert_eq!(status, 302);
        visit(link, "text/html", None).await;
        assert_eq!(opened("a share link opened it"), 1, "once per link per day");
        let shared = cookie.split(';').next().unwrap().to_string();
        let (status, _, _, body) = visit("/hello", "application/json", Some(&shared)).await;
        assert_eq!(status, 200);
        assert!(body.contains("service saw /hello") && !body.contains("roll_share_"), "the link's cookie never reaches the app (a fork's code could send it out): {body}");
        let (secret, _) = store.rotate_bypass(&project, "ada", Some("usr_ada")).unwrap();
        let (_, hook) = engine.create_hook(&project, "CMS", &["*".into()], "ada", Some("usr_ada")).unwrap();
        let hook = hook.strip_prefix("/v1/previews/hooks/").unwrap();
        assert!(!engine.run_hook(hook, None).unwrap().1, "hers, while she may");
        let bypass = |path: &str| Request::get(path).header(header::HOST, host).header(crate::runtime::BYPASS_HEADER, &secret).body(axum::body::Body::empty()).unwrap();
        let before = store.activity(&id).unwrap().len();
        assert_eq!(send(bypass("/hello")).await.0, 200);
        assert_eq!(store.activity(&id).unwrap().len(), before, "the CI bypass records nothing");
        // Neither has a person to post as: no button (the app answers its own paths).
        let (_, _, _, body) = visit("/__roll/feedback.js", "*/*", Some(&shared)).await;
        assert!(body.starts_with("service saw /__roll/feedback.js "), "{body}");
        assert_eq!(send(bypass("/__roll/feedback.js")).await.3, "service saw /__roll/feedback.js with cookies []");
        // A share link works only while its maker may still open the project's previews: Ada
        // losing the project ends hers (said), whoever holds it.
        ada.project.store(false, Ordering::SeqCst);
        assert_eq!(visit("/hello", "application/json", Some(&shared)).await.0, 401);
        assert!(store.shares(&id).unwrap().iter().all(|s| s.revoked), "ended for good");
        assert_eq!(opened("ada's share link ended: they may no longer open the project's previews"), 1);
        // Her bypass secret and her deploy hook the same way: the header she kept opens nothing,
        // and the hook's URL is a 404 like any other.
        assert_eq!(send(bypass("/hello")).await.0, 401);
        assert!(store.bypass_made(&project).unwrap().is_none(), "ended for good");
        assert_eq!(opened("ada's bypass secret ended: they may no longer open the project's previews"), 1);
        assert!(matches!(engine.run_hook(hook, None), Err(crate::Error::NotFound(_))) && store.hooks(&project).unwrap().is_empty());
        // The operator's (and one from before makers were kept) has nobody to ask about.
        let (secret, _) = store.rotate_bypass(&project, crate::store::OPERATOR, None).unwrap();
        let ops = Request::get("/hello").header(header::HOST, host).header(crate::runtime::BYPASS_HEADER, &secret).body(axum::body::Body::empty()).unwrap();
        assert_eq!(send(ops).await.0, 200);
    }

    /// A stand-in for the deployment key: what it seals names its binding and holds no plain text.
    struct Hex;
    impl crate::ports::Sealer for Hex {
        fn seal(&self, aad: &str, plain: &str) -> String {
            format!("v1:{}|{}", hex::encode(aad), hex::encode(plain))
        }
        fn open(&self, aad: &str, sealed: &str) -> Option<String> {
            String::from_utf8(hex::decode(sealed.strip_prefix(&format!("v1:{}|", hex::encode(aad)))?).ok()?).ok()
        }
    }

    /// Two changes' previews of Ada's project (`id` at `web-pr1-shop.preview.test`, and
    /// `other`), behind previews' API and proxy: what the notes' tests send through.
    struct Pair {
        _dir: tempfile::TempDir,
        db: std::path::PathBuf,
        store: Arc<Store>,
        engine: Arc<Engine>,
        app: axum::Router,
        id: String,
        other: String,
        rt: Arc<Runtime>,
    }

    fn pair() -> Pair {
        pair_asking_every(RuntimeConfig::default().visitor_recheck)
    }

    /// [`pair`], a link's maker asked about again once a `recheck`.
    fn pair_asking_every(recheck: std::time::Duration) -> Pair {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("p.db");
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(db.clone()), Default::default()).unwrap());
        let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("ws.db")), Default::default()).unwrap());
        let project = ws.create("usr_ada", "shop", "", None).unwrap().id;
        let new = crate::store::New {
            project_id: project.clone(),
            key: "pr1".into(),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some("chg_1".into()),
            branch: None,
            number: Some(1),
            title: "t".into(),
            github_pr: Some(1),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let mut previews = Vec::new();
        for (key, change) in [("pr1", "chg_1"), ("pr2", "chg_2")] {
            let (row, _) = store.create(&crate::store::New { key: key.into(), change_id: Some(change.into()), ..new.clone() }).unwrap();
            store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
            previews.push(row.id);
        }
        let (id, other) = (previews[0].clone(), previews[1].clone());
        let cfg = RuntimeConfig { domain: "preview.test".into(), dashboard: Some("https://roll.test".into()), visitor_recheck: recheck, ..Default::default() };
        let rt = Runtime::new(cfg, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store.clone());
        let engine = Engine::new(crate::engine::Config { domain: "preview.test".into(), web_url: Some("https://roll.test".into()), ..Default::default() }, store.clone(), ws, Arc::new(NoCode::default()), Vec::new(), rt.clone(), Arc::new(NoSecrets), Box::new(|| false));
        rt.attach(&engine);
        let app = crate::api::router(engine.clone()).layer(axum::middleware::from_fn_with_state(rt.clone(), crate::runtime::route));
        Pair { _dir: dir, db, store, engine, app, id, other, rt }
    }

    /// A team reviewer's note on its way to roll: the page's button sends it to the preview's own
    /// host (its own origin only, bounded), which keeps it sealed and answers a token, so roll's
    /// window opens with the token alone. A 4,000-character note that isn't ASCII arrives whole
    /// in roll, for whoever may open the preview, as often as the window asks; the page is told
    /// only whether it was posted, never the words. The note it became claims it once (its
    /// author's only), after which the page hears it was posted and roll reads no draft. A
    /// fork's preview's is marked outside; nobody without a way in, no guest and no other
    /// preview's visitor keeps or reads one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_note_waits_on_the_previews_host_until_roll_has_it() {
        let Pair { _dir, db, store, engine, app, id, other, .. } = pair();
        let host = "web-pr1-shop.preview.test";
        let own = format!("http://{host}");
        // (status, x-roll-outside, body)
        let send = |req: Request<axum::body::Body>| {
            let app = app.clone();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let (status, outside) = (r.status().as_u16(), r.headers().contains_key(roll_auth::lockdown::OUTSIDE_HEADER));
                (status, outside, String::from_utf8_lossy(&axum::body::to_bytes(r.into_body(), 4 << 20).await.unwrap()).to_string())
            }
        };
        // In through `preview`'s link, on a page that started a visit of its own (its cookie).
        let cookie = |preview: &str| format!("roll_access_{preview}={}; roll_own_{preview}=abcdefghijklmnopqrstuvwx", store.access(preview).unwrap().unwrap().token);
        let keep = |origin: &str, cookie: Option<String>, body: Vec<u8>| {
            let mut b = Request::post(crate::runtime::DRAFT_PATH).header(header::HOST, host).header(header::ORIGIN, origin).header(header::CONTENT_TYPE, "application/json");
            if let Some(c) = cookie {
                b = b.header(header::COOKIE, c);
            }
            send(b.body(axum::body::Body::from(body)).unwrap())
        };
        // As long as the form lets a note be, in a script that takes three bytes a character:
        // 12 KB of note, what the old hand-off put in roll's window's address (Node's whole
        // header limit is 16 KB), with what happened on the page beside it.
        let note = "記".repeat(crate::notes::NOTE_CHARS - 1) + "é";
        let draft = |note: &str| serde_json::json!({ "path": "/結帳", "selector": "button.pay", "box": "10,20,300,40", "viewport": "1280x800", "note": note, "errors": ["TypeError: 価格 is undefined"], "steps": ["3s before · click button.pay"], "requests": ["/api/カート 500"], "ua": "Mozilla/5.0 Chrome/131.0.0.0" }).to_string().into_bytes();
        // Nothing is kept without the deployment key (nothing in the clear): the page's script is
        // told to hand the note over as it did.
        let script = |cookie: String| send(Request::get("/__roll/feedback.js").header(header::HOST, host).header(header::COOKIE, cookie).body(axum::body::Body::empty()).unwrap());
        assert_eq!(keep(&own, Some(cookie(&id)), draft(&note)).await, (200, false, "{}".to_string()));
        assert!(script(cookie(&id)).await.2.contains("const DRAFT = typeof false"));
        let _ = store.sealer.set(Arc::new(Hex));
        assert!(script(cookie(&id)).await.2.contains("const DRAFT = typeof true"));
        // From the page's own origin, by a team visitor of this preview, bounded.
        assert_eq!(keep("https://evil.example", Some(cookie(&id)), draft(&note)).await.0, 403);
        assert_eq!(keep(&own, None, draft(&note)).await.0, 401, "nobody without a way in");
        assert_eq!(keep(&own, Some(cookie(&other)), draft(&note)).await.0, 401, "nor another preview's visitor");
        assert_eq!(keep(&own, Some(cookie(&id)), draft(&(note.clone() + "記"))).await.0, 400, "past what the form lets a note be: refused, never cut");
        assert_eq!(keep(&own, Some(cookie(&id)), draft("  ")).await.0, 400);
        assert_eq!(keep(&own, Some(cookie(&id)), vec![b' '; crate::notes::DRAFT_MAX + 1]).await.0, 413);
        let (status, _, body) = keep(&own, Some(cookie(&id)), draft(&note)).await;
        assert_eq!(status, 201, "{body}");
        let token = serde_json::from_str::<serde_json::Value>(&body).unwrap()["draft"].as_str().unwrap().to_string();
        assert!(token.starts_with("rdr_") && token.len() == 28 && !body.contains('記'), "a token for roll's window's address, never the note: {body}");
        // At rest it's sealed, bound to its preview and its row.
        let file = || store.at_rest(&db);
        assert!(file().contains(&hex::encode(format!("preview-note-draft:{id}:{token}"))) && !file().contains("記記"), "sealed at rest");
        // The page that sent it hears only whether roll posted it.
        let state = |host: &str, cookie: Option<String>, token: &str| {
            let mut b = Request::get(format!("{}?draft={token}", crate::runtime::DRAFT_PATH)).header(header::HOST, host);
            if let Some(c) = cookie {
                b = b.header(header::COOKIE, c);
            }
            send(b.body(axum::body::Body::empty()).unwrap())
        };
        assert_eq!(state(host, Some(cookie(&id)), &token).await, (200, false, r#"{"posted":false}"#.to_string()));
        assert_eq!(state(host, None, &token).await.0, 401);
        assert_eq!(state(host, Some(cookie(&id)), "rdr_nosuchdraft").await.0, 404);
        // roll's window reads it by the token, signed in: Ada, whose project it is, as often as
        // the window asks (a reload, a sign-in on the way); Bob, who has no part in it, nothing.
        let read_as = |preview: &str, token: &str, who: &str| {
            let mut req = Request::get(format!("/v1/previews/{preview}/drafts/{token}")).body(axum::body::Body::empty()).unwrap();
            req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            send(req)
        };
        for _ in 0..2 {
            let (status, outside, body) = read_as(&id, &token, "ada").await;
            assert_eq!((status, outside), (200, false), "{body}");
            let got: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(got["note"].as_str(), Some(note.as_str()), "the whole note, as it was written");
            assert_eq!((got["draft"].as_str(), got["path"].as_str(), got["selector"].as_str(), got["box"].as_str(), got["viewport"].as_str()), (Some(token.as_str()), Some("/結帳"), Some("button.pay"), Some("10,20,300,40"), Some("1280x800")), "{body}");
            assert_eq!((&got["errors"], &got["steps"], &got["requests"]), (&serde_json::json!(["TypeError: 価格 is undefined"]), &serde_json::json!(["3s before · click button.pay"]), &serde_json::json!(["/api/カート 500"])), "{body}");
        }
        let (status, _, body) = read_as(&id, &token, "bob").await;
        assert!(status == 404 && !body.contains('記'), "{status} {body}");
        assert_eq!(read_as(&other, &token, "ada").await.0, 404, "another preview reads none of this one's");
        // Posted, the note it became (Ada's `rev_1`) claims it: its author's only, a token once.
        let claim = |preview: &str, who: &str, token: &str| {
            let mut req = Request::post(format!("/v1/previews/{preview}/notes/rev_1/draft")).header(header::CONTENT_TYPE, "application/json").body(axum::body::Body::from(serde_json::json!({ "draft": token }).to_string())).unwrap();
            req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            send(req)
        };
        assert!(matches!(engine.attach_draft(&id, "rev_1", &token, Some(&["bob".to_string()])).await, Err(crate::Error::Forbidden(_))), "someone else's note");
        assert_eq!(claim(&id, "bob", &token).await.0, 404);
        assert_eq!(claim(&other, "ada", &token).await.0, 404);
        assert_eq!(state(host, Some(cookie(&id)), &token).await.2, r#"{"posted":false}"#, "none of those posted it: the page keeps the text");
        assert_eq!(claim(&id, "ada", &token).await.0, 200);
        assert_eq!(claim(&id, "ada", &token).await.0, 404, "a token is taken once");
        // roll has the note: the page hears so and lets go of the text; the draft's words are
        // gone from roll (the note has them), and its window reads none again.
        assert_eq!(state(host, Some(cookie(&id)), &token).await, (200, false, r#"{"posted":true}"#.to_string()));
        assert_eq!(read_as(&id, &token, "ada").await.0, 404);
        assert!(!file().contains(&hex::encode(&note)), "not kept past its note");
        // A fork's preview may keep one: its code's words wherever they're read, posting nothing.
        store.update(&id, |r| r.trusted = false).unwrap();
        let (_, _, body) = keep(&own, Some(cookie(&id)), draft("from a fork's page")).await;
        let forks = serde_json::from_str::<serde_json::Value>(&body).unwrap()["draft"].as_str().unwrap().to_string();
        let (status, outside, body) = read_as(&id, &forks, "ada").await;
        assert!(status == 200 && outside && body.contains("\"outside\":true"), "{status} {body}");
        // The preview's teardown takes one that still waits.
        store.remove(&id).unwrap();
        assert_eq!(store.draft_posted(&id, &forks).unwrap(), None, "gone with the preview");
    }

    /// Ada as roll's accounts answer about her: whether she may open the project, or (`Err`) that
    /// it couldn't be read.
    struct Asked(parking_lot::Mutex<Result<bool, &'static str>>);

    impl Asked {
        fn now(&self, says: Result<bool, &'static str>) {
            *self.0.lock() = says;
        }
    }

    impl Visitors for Asked {
        fn may_open(&self, _: &str, _: &str, _: &str) -> bool {
            false
        }
        fn maker_reaches(&self, _: &str, _: &str) -> anyhow::Result<bool> {
            self.0.lock().map_err(|why| anyhow::anyhow!(why))
        }
    }

    /// A private preview whose service answers 200, with roll's accounts as `Asked` says, asked at
    /// every use; and its project.
    async fn preview_asking() -> (Pair, Arc<Asked>, String) {
        let p = pair_asking_every(std::time::Duration::ZERO);
        let asked = Arc::new(Asked(parking_lot::Mutex::new(Ok(true))));
        let _ = p.engine.visitors.set(asked.clone());
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        p.rt.pretend_running(&p.id, "web", upstream.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = upstream.accept().await {
                tokio::spawn(async move {
                    let _ = s.read(&mut [0u8; 4096]).await;
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi").await;
                });
            }
        });
        let project = p.store.row(&p.id).unwrap().project_id;
        (p, asked, project)
    }

    /// A request to the preview's own host.
    async fn at_preview(p: &Pair, path: &str, with: Option<(&str, &str)>) -> u16 {
        let mut b = Request::get(path).header(header::HOST, SESSION_HOST).header("sec-fetch-mode", "navigate").header("sec-fetch-dest", "document");
        if let Some((name, value)) = with {
            b = b.header(name, value);
        }
        call(&p.app, b.body(axum::body::Body::empty()).unwrap()).await.0
    }

    const DOWN: Result<bool, &str> = Err("accounts database: gone away");

    /// Whether a share link's maker may still open the project couldn't be read: its guests are
    /// told to try again and the link stays, so it works once it can be read. Only an answer that
    /// says they may not ends it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_share_link_stays_when_its_maker_couldnt_be_looked_up() {
        let (p, asked, _) = preview_asking().await;
        let (_, url) = p.engine.share(&p.id, 1, "ada", Some("usr_ada"), "", false).unwrap();
        let link = url.strip_prefix(&format!("http://{SESSION_HOST}")).unwrap().to_string();
        let cookie = format!("roll_share_{}={}", p.id, link.split("roll_share=").nth(1).unwrap());
        assert_eq!(at_preview(&p, "/", Some(("cookie", &cookie))).await, 200);
        asked.now(DOWN);
        assert_eq!((at_preview(&p, "/", Some(("cookie", &cookie))).await, at_preview(&p, &link, None).await), (503, 503));
        assert!(p.store.shares(&p.id).unwrap().iter().all(|s| !s.revoked), "nothing ended");
        asked.now(Ok(true));
        assert_eq!((at_preview(&p, "/", Some(("cookie", &cookie))).await, at_preview(&p, &link, None).await), (200, 302));
        asked.now(Ok(false));
        assert_eq!(at_preview(&p, "/", Some(("cookie", &cookie))).await, 401);
        assert!(p.store.shares(&p.id).unwrap().iter().all(|s| s.revoked));
    }

    /// As a share link: Stripe gets a 503 (it sends again), and the URL it was given still works.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_webhook_url_stays_when_its_maker_couldnt_be_looked_up() {
        let (p, asked, _) = preview_asking().await;
        let (_, url) = p.engine.webhook(&p.id, "/api/stripe", "ada", Some("usr_ada"), "Stripe").await.unwrap();
        let hook = url.strip_prefix(&format!("http://{SESSION_HOST}")).unwrap();
        assert_eq!(at_preview(&p, hook, None).await, 200);
        asked.now(DOWN);
        assert_eq!(at_preview(&p, hook, None).await, 503);
        assert!(p.store.webhooks(&p.id).unwrap().iter().all(|w| !w.revoked), "nothing ended");
        asked.now(Ok(true));
        assert_eq!(at_preview(&p, hook, None).await, 200);
        asked.now(Ok(false));
        assert_eq!(at_preview(&p, hook, None).await, 401);
        assert!(p.store.webhooks(&p.id).unwrap().iter().all(|w| w.revoked));
    }

    /// As a share link, at the gate and on the engine's own round: an ended secret is deleted, and
    /// every CI job that sends it would get 401s until a person rotates it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_bypass_secret_stays_when_its_maker_couldnt_be_looked_up() {
        let (p, asked, project) = preview_asking().await;
        let (secret, _) = p.store.rotate_bypass(&project, "ada", Some("usr_ada")).unwrap();
        let sent = Some((crate::runtime::BYPASS_HEADER, secret.as_str()));
        assert_eq!(at_preview(&p, "/", sent).await, 200);
        asked.now(DOWN);
        assert_eq!(at_preview(&p, "/", sent).await, 503);
        p.store.bypass_maker_checked(&project, 0).unwrap();
        p.engine.tend_bypasses().await;
        assert!(p.store.bypass_made(&project).unwrap().is_some(), "nothing ended");
        asked.now(Ok(true));
        assert_eq!(at_preview(&p, "/", sent).await, 200);
        asked.now(Ok(false));
        assert_eq!(at_preview(&p, "/", sent).await, 401);
        assert!(p.store.bypass_made(&project).unwrap().is_none());
    }

    /// As a share link: the CMS gets a 503, nothing is built, and the hook's URL still works.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_deploy_hook_stays_when_its_maker_couldnt_be_looked_up() {
        let (p, asked, project) = preview_asking().await;
        let (_, hook) = p.engine.create_hook(&project, "CMS", &["*".into()], "ada", Some("usr_ada")).unwrap();
        let fire = || async { call(&p.app, Request::post(&hook).body(axum::body::Body::empty()).unwrap()).await.0 };
        asked.now(DOWN);
        assert_eq!(fire().await, 503);
        assert_eq!(p.store.hooks(&project).unwrap().len(), 1, "nothing ended");
        asked.now(Ok(true));
        assert_eq!(fire().await, 202);
        asked.now(Ok(false));
        assert_eq!(fire().await, 404);
        assert!(p.store.hooks(&project).unwrap().is_empty());
    }

    /// (status, x-roll-outside, body) of a request through previews' API and proxy.
    async fn call(app: &axum::Router, req: Request<axum::body::Body>) -> (u16, bool, String) {
        let r = app.clone().oneshot(req).await.unwrap();
        let (status, outside) = (r.status().as_u16(), r.headers().contains_key(roll_auth::lockdown::OUTSIDE_HEADER));
        (status, outside, String::from_utf8_lossy(&axum::body::to_bytes(r.into_body(), 4 << 20).await.unwrap()).to_string())
    }

    /// A request to previews' API as a person signed in to roll (`ada`, whose project it is, or
    /// `bob`, who has no part in it).
    fn as_person(mut req: Request<axum::body::Body>, who: &str) -> Request<axum::body::Body> {
        req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
        req
    }

    const SESSION_HOST: &str = "web-pr1-shop.preview.test";

    /// `pair`'s `id` on team access, its sessions rule `on` or off (kept 3 days), with the
    /// deployment key; and Ada signed in to roll there (her ticket traded on its host), on a page
    /// that started a visit: the cookies her page's requests carry.
    async fn ada_on_team(p: &Pair, on: bool) -> String {
        let project = p.store.row(&p.id).unwrap().project_id;
        p.store.put_settings(&project, &Settings { access: Access::Team, sessions: crate::settings::SessionsRule { on, days: 3 }, ..Default::default() }).unwrap();
        let _ = p.store.sealer.set(Arc::new(Hex));
        let _ = p.engine.visitors.set(Arc::new(Ada { project: AtomicBool::new(true), signed_in: AtomicBool::new(true) }));
        let ask = Request::post(format!("/v1/previews/{}/visit", p.id)).body(axum::body::Body::from(serde_json::json!({ "to": format!("http://{SESSION_HOST}/") }).to_string())).unwrap();
        let (status, _, body) = call(&p.app, as_person(ask, "ada")).await;
        assert_eq!(status, 200, "{body}");
        let url = serde_json::from_str::<serde_json::Value>(&body).unwrap()["url"].as_str().unwrap().to_string();
        let ticket = url.strip_prefix(&format!("http://{SESSION_HOST}")).unwrap();
        let r = p.app.clone().oneshot(Request::get(ticket).header(header::HOST, SESSION_HOST).header(header::ACCEPT, "text/html").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        let session = r.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap().to_string();
        format!("{session}; roll_own_{}=aaaaaaaaaaaaaaaaaaaaaaaa", p.id)
    }

    /// What a team visitor's page sends when something went wrong on it: a page with a typed
    /// value, a script and words of its own, then a change, a scroll and a click (4 s in all).
    fn session_page() -> Vec<u8> {
        serde_json::json!({ "v": 1, "path": "/checkout?coupon=in_the_query", "at": 4000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" },
                { "i": 3, "p": 2, "n": "h1" }, { "i": 4, "p": 3, "x": "Pay now" },
                { "i": 5, "p": 2, "n": "input", "a": { "type": "email", "value": "ada@typed.example" } },
                { "i": 6, "p": 2, "n": "script" }, { "i": 7, "p": 6, "x": "steal()" },
            ] },
            { "k": "mut", "t": 1500, "text": [[4, "Payment failed"]] },
            { "k": "scroll", "t": 2000, "id": 0, "x": 0, "y": 320 },
            { "k": "click", "t": 3000, "x": 40, "y": 60 },
        ] })
        .to_string()
        .into_bytes()
    }

    /// A page's session sent to its own host (`/__roll/session?why=`), from its own origin.
    fn send_session(cookie: &str, why: &str) -> Request<axum::body::Body> {
        Request::post(format!("{}?why={why}", crate::runtime::SESSION_PATH)).header(header::HOST, SESSION_HOST).header(header::ORIGIN, format!("http://{SESSION_HOST}")).header(header::COOKIE, cookie).body(axum::body::Body::from(session_page())).unwrap()
    }

    /// The feedback button's script as `cookie`'s visitor gets it: how many days it says their
    /// sessions are kept (0: none are).
    async fn session_days_said(p: &Pair, cookie: &str) -> String {
        let (_, _, script) = call(&p.app, Request::get("/__roll/feedback.js").header(header::HOST, SESSION_HOST).header(header::COOKIE, cookie).body(axum::body::Body::empty()).unwrap()).await;
        let at = script.find("const SESSIONS = (typeof ").map(|i| i + "const SESSIONS = (typeof ".len()).unwrap_or_else(|| panic!("no SESSIONS in {}", &script[..200.min(script.len())]));
        script[at..].split_whitespace().next().unwrap().to_string()
    }

    /// With the project's `sessions` rule on, a team visitor's page that hit an error sends its
    /// last minute, and roll keeps it: the page is told it may (the toolbar's days), and the
    /// session is listed for the preview's readers (who, the page without its query, why, how
    /// long), sealed at rest, and watched in roll masked as a note's replay is (no typed value,
    /// nothing that runs). "Note this moment" makes a note's replay of it, ending there, once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_team_visitors_session_with_an_error_is_kept_and_listed() {
        let p = pair();
        let cookie = ada_on_team(&p, true).await;
        assert_eq!(session_days_said(&p, &cookie).await, "3", "the page says sessions are kept, for how long");
        assert_eq!(call(&p.app, Request::post(crate::runtime::SESSION_PATH).header(header::HOST, SESSION_HOST).header(header::ORIGIN, "https://evil.example").header(header::COOKIE, &cookie).body(axum::body::Body::from(session_page())).unwrap()).await.0, 403, "from the page's own origin only");
        let (status, _, body) = call(&p.app, send_session(&cookie, "error,whatever")).await;
        assert_eq!(status, 201, "{body}");
        let session = serde_json::from_str::<serde_json::Value>(&body).unwrap()["session"].as_str().unwrap().to_string();
        assert!(session.starts_with("pvs_") && !body.contains("Pay now"), "{body}");
        let file = p.store.at_rest(&p.db);
        assert!(file.contains(&hex::encode(format!("preview-session:{}:{session}", p.id))) && !file.contains("Pay now"), "sealed at rest");
        // Listed for whoever reads the preview's notes.
        let (status, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert_eq!(status, 200, "{body}");
        let list: serde_json::Value = serde_json::from_str(&body).unwrap();
        let s = &list["sessions"][0];
        assert_eq!((s["id"].as_str(), s["by"].as_str(), s["path"].as_str(), &s["why"], s["ms"].as_u64()), (Some(session.as_str()), Some("ada"), Some("/checkout"), &serde_json::json!(["error"]), Some(4000)), "{body}");
        assert_eq!((list["on"].as_bool(), list["days"].as_u64(), list["sessions"].as_array().map(Vec::len)), (Some(true), Some(3), Some(1)));
        // Watched in roll, cleaned as a note's.
        let (status, outside, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions/{session}", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert_eq!((status, outside), (200, false), "{body}");
        let got: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!((got["origin"].as_str(), got["recording"]["at"].as_u64()), (Some(&*format!("http://{SESSION_HOST}")), Some(4000)));
        assert!(body.contains("Pay now") && body.contains("Payment failed"), "{body}");
        for gone in ["typed.example", "steal()", "script", "in_the_query"] {
            assert!(!body.contains(gone), "{gone}: {body}");
        }
        // "Note this moment": Ada's note takes the session up to 1.6 s in, once.
        let attach = |at: u64| as_person(Request::post(format!("/v1/previews/{}/notes/rev_1/recording", p.id)).header(header::CONTENT_TYPE, "application/json").body(axum::body::Body::from(serde_json::json!({ "session": session, "at": at }).to_string())).unwrap(), "ada");
        assert_eq!(call(&p.app, attach(1600)).await.0, 200);
        assert_eq!(call(&p.app, attach(1600)).await.0, 404, "a note has one replay");
        let (_, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/{}/notes/rev_1/recording", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        let note: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!((note["recording"]["at"].as_u64(), note["recording"]["events"].as_array().map(Vec::len)), (Some(1600), Some(2)), "it ends at the moment: {body}");
        assert_eq!(p.engine.sessions(&p.id).unwrap().len(), 1, "the session stays");
    }

    /// A session roll apps' proxy hands in through rolld's port (`Engine::keep_session`: a roll
    /// person apps let in by their own session, with no visit of previews') is kept as
    /// previews' proxy keeps one: nothing while the rule is off, then named by its person's
    /// handle, a few samples at most, listed and watched in roll cleaned as any session.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_from_roll_apps_is_kept_capped_and_listed_as_the_proxys() {
        let p = pair();
        let project = p.store.row(&p.id).unwrap().project_id;
        let rule = |on| Settings { access: Access::Team, sessions: crate::settings::SessionsRule { on, days: 3 }, ..Default::default() };
        p.store.put_settings(&project, &rule(false)).unwrap();
        let _ = p.store.sealer.set(Arc::new(Hex));
        let _ = p.engine.visitors.set(Arc::new(Ada { project: AtomicBool::new(true), signed_in: AtomicBool::new(true) }));
        let now = p.store.now_ms().unwrap();
        let keep = |why: &'static str| p.engine.keep_session(&p.id, "usr_ada", "person:usr_ada", "web", why, session_page(), crate::recording::Proxied { received: now, ..Default::default() });
        assert_eq!(keep("error").await.unwrap(), None, "the rule off: none kept");
        p.store.put_settings(&project, &rule(true)).unwrap();
        let session = keep("error,whatever").await.unwrap().expect("kept with the rule on");
        for _ in 0..crate::recording::SAMPLED_KEPT + 2 {
            keep("sample").await.unwrap();
        }
        let list = p.engine.sessions(&p.id).unwrap();
        assert_eq!(list.len(), 1 + crate::recording::SAMPLED_KEPT, "a few samples, as the proxy's");
        let s = list.iter().find(|s| s.id == session).unwrap();
        assert_eq!((s.by.as_str(), s.path.as_str(), s.why.clone(), s.ms), ("ada", "/checkout", vec!["error".to_string()], 4000));
        let (status, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert!(status == 200 && body.contains(&session), "{body}");
        let (status, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions/{session}", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("Payment failed") && !body.contains("typed.example") && !body.contains("steal()"), "{body}");
    }

    /// A session from a roll apps host carries apps' proxy's lines of it as previews' own proxy's
    /// (the port hands them in, each named by the id its answer's `Server-Timing` said): every
    /// request its browser timed and named joins apps' line of it, one row with apps' status and
    /// the browser's phases, its path masked; one to the preview's other service shows with that
    /// service's name; another visitor's line the page doesn't name isn't kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_from_roll_apps_joins_its_requests_to_apps_lines_by_id() {
        let p = pair();
        let project = p.store.row(&p.id).unwrap().project_id;
        p.store.put_settings(&project, &Settings { access: Access::Team, sessions: crate::settings::SessionsRule { on: true, days: 3 }, ..Default::default() }).unwrap();
        let _ = p.store.sealer.set(Arc::new(Hex));
        let _ = p.engine.visitors.set(Arc::new(Ada { project: AtomicBool::new(true), signed_in: AtomicBool::new(true) }));
        p.store.update_vars(&p.id, |v| {
            v.insert("SHOP_KEY".into(), "sk_live_hidden".into());
            Ok(())
        })
        .unwrap();
        let api = p.store.want_service(&p.id, "api", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap().url;
        let (paid, failed, me, bobs) = ("0123456789abcdef", "fedcba9876543210", "00112233445566aa", "1111111111111111");
        let snap = serde_json::json!({ "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] });
        let page = serde_json::json!({ "v": 1, "path": "/checkout", "at": 4000, "events": [
            snap,
            { "k": "res", "t": 1000, "ms": 80, "u": "/api/pay/sk_live_hidden", "i": "fetch", "r": failed, "p": [[0, 0], [0, 0], [0, 0], [0, 0], [10, 50], [60, 20]] },
            { "k": "res", "t": 2000, "ms": 40, "u": "/api/pay", "i": "fetch", "r": paid },
            { "k": "res", "t": 2500, "ms": 30, "u": format!("{api}/v1/me"), "i": "fetch", "r": me },
        ] })
        .to_string()
        .into_bytes();
        // apps' clock: the upload got at `received`, each line answered `at` (its trip puts the
        // times out: only the ids say which is which).
        let received = 1_000_000;
        let line = |id: &str, service: &str, path: &str, status: u16, at: i64| crate::RequestLine { at, service: service.into(), method: "POST".into(), path: path.into(), status, ms: 70, trace: None, id: Some(id.into()) };
        let proxied = crate::recording::Proxied {
            own: vec![line(paid, "web", "/api/pay", 200, received - 500), line(failed, "web", "/api/pay/sk_live_hidden", 502, received - 3_900)],
            named: vec![line(me, "api", "/v1/me", 401, received - 1_000), line(bobs, "web", "/api/bobs", 500, received - 1_000)],
            received,
            ..Default::default()
        };
        let session = p.engine.keep_session(&p.id, "usr_ada", "person:usr_ada", "web", "error", page, proxied).await.unwrap().expect("kept");
        let (status, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions/{session}", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("sk_live_hidden") && !body.contains("/api/bobs"), "masked, and nobody else's: {body}");
        let got: serde_json::Value = serde_json::from_str(&body).unwrap();
        let events = got["recording"]["events"].as_array().unwrap();
        let reqs: Vec<_> = events.iter().filter(|e| e["k"] == "req").map(|r| (r["t"].as_u64().unwrap(), r["status"].as_u64().unwrap(), r["path"].as_str().unwrap().to_string(), r["sv"].as_str().unwrap_or("").to_string())).collect();
        assert_eq!(reqs, [(1000, 502, "/api/pay/***".to_string(), String::new()), (2000, 200, "/api/pay".into(), String::new()), (2500, 401, "/v1/me".into(), "api".into())], "{body}");
        assert_eq!(events.iter().find(|e| e["k"] == "req").unwrap()["p"][4], serde_json::json!([10, 50]), "the browser's phases on apps' line");
        assert!(events.iter().all(|e| e["k"] != "res"), "each a row of apps' line: {body}");
    }

    /// What a canvas draws (a signature, someone's chart) is kept only where the project turned
    /// `replay_canvas` on: the page's recorder is told, and roll's cleaner drops the pictures
    /// otherwise whatever the page sent, so the canvas plays as a box.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn canvases_are_kept_only_where_the_project_records_them() {
        let p = pair();
        let cookie = ada_on_team(&p, true).await;
        let signed = |n: u64| {
            let body = serde_json::json!({ "v": 1, "path": "/sign", "at": 2000, "events": [
                { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [{ "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" }, { "i": 3, "p": 2, "n": "canvas" }] },
                { "k": "canvas", "t": n, "id": 3, "d": "data:image/webp;base64,U0lHTkFUVVJF" },
            ] });
            Request::post(format!("{}?why=error", crate::runtime::SESSION_PATH)).header(header::HOST, SESSION_HOST).header(header::ORIGIN, format!("http://{SESSION_HOST}")).header(header::COOKIE, &cookie).body(axum::body::Body::from(body.to_string())).unwrap()
        };
        let kept = |body: String| {
            let (id, p) = (serde_json::from_str::<serde_json::Value>(&body).unwrap()["session"].as_str().unwrap().to_string(), &p);
            async move { call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions/{id}", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await.2 }
        };
        let told = || async { call(&p.app, Request::get("/__roll/feedback.js").header(header::HOST, SESSION_HOST).header(header::COOKIE, &cookie).body(axum::body::Body::empty()).unwrap()).await.2 };
        assert!(told().await.contains("const CANVAS = typeof false"), "the recorder isn't asked for canvases");
        let (status, _, body) = call(&p.app, signed(1000)).await;
        assert_eq!(status, 201, "{body}");
        assert!(!kept(body).await.contains("U0lHTkFUVVJF"), "off by default: the page's pictures aren't kept");
        let project = p.store.row(&p.id).unwrap().project_id;
        let on = p.store.settings(&project).unwrap().patched(&serde_json::json!({ "replay_canvas": true })).unwrap();
        p.store.put_settings(&project, &on).unwrap();
        assert!(told().await.contains("const CANVAS = typeof true"));
        let (_, _, body) = call(&p.app, signed(1500)).await;
        assert!(kept(body).await.contains("U0lHTkFUVVJF"), "kept once the project records canvases");
    }

    /// Only a person roll let in by a live team session has a session kept: never a share link's
    /// guest, never a link-access visitor (the link names nobody), and never a fork's preview's
    /// pages until a writer approved the head they serve (then it's kept, its words outside).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_guests_or_link_visitors_session_is_never_kept() {
        let p = pair();
        ada_on_team(&p, true).await;
        let (_, link) = p.engine.share(&p.id, 1, "ada", Some("usr_ada"), "", true).unwrap();
        let link = link.strip_prefix(&format!("http://{SESSION_HOST}")).unwrap().to_string();
        let r = p.app.clone().oneshot(Request::get(link).header(header::HOST, SESSION_HOST).header(header::ACCEPT, "text/html").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        let guest = format!("{}; roll_own_{}=aaaaaaaaaaaaaaaaaaaaaaaa", r.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().split(';').next().unwrap(), p.id);
        assert_eq!(session_days_said(&p, &guest).await, "0", "a guest's page records for a note only");
        let (status, _, body) = call(&p.app, send_session(&guest, "error")).await;
        assert_eq!(status, 404, "{body}");
        // A link-access visitor: anyone the link was passed to.
        let project = p.store.row(&p.id).unwrap().project_id;
        p.store.put_settings(&project, &Settings { access: Access::Link, sessions: crate::settings::SessionsRule { on: true, days: 3 }, ..Default::default() }).unwrap();
        let linked = format!("roll_access_{0}={1}; roll_own_{0}=aaaaaaaaaaaaaaaaaaaaaaaa", p.id, p.store.access(&p.id).unwrap().unwrap().token);
        assert_eq!(session_days_said(&p, &linked).await, "0");
        assert_eq!(call(&p.app, send_session(&linked, "error")).await.0, 404);
        assert!(p.store.sessions(&p.id, 0).unwrap().is_empty(), "nothing kept");
        // A fork's preview at a head nobody approved: its code is a stranger's.
        let cookie = ada_on_team(&p, true).await;
        p.store.update(&p.id, |r| r.trusted = false).unwrap();
        assert_eq!(session_days_said(&p, &cookie).await, "0");
        assert_eq!(call(&p.app, send_session(&cookie, "error")).await, (200, false, "{}".to_string()));
        assert!(p.store.sessions(&p.id, 0).unwrap().is_empty(), "nothing kept");
        // Approved, the head it serves ran: kept, and its page's words are outside.
        let head = p.store.row(&p.id).unwrap().build().to_string();
        p.store.set_ran_head(&p.id, Some(&head)).unwrap();
        assert_eq!(call(&p.app, send_session(&cookie, "error")).await.0, 201);
        let (status, outside, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert!(status == 200 && outside && body.contains("\"outside\":true"), "{status} {body}");
    }

    /// With the rule off (the default) a page keeps recording only for a note: it's told no
    /// sessions are kept, and one it sends anyway is kept nowhere. Turning the rule off deletes
    /// what was kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sessions_off_keep_nothing() {
        let p = pair();
        let cookie = ada_on_team(&p, false).await;
        assert_eq!(session_days_said(&p, &cookie).await, "0");
        assert_eq!(call(&p.app, send_session(&cookie, "error")).await, (200, false, "{}".to_string()));
        let list = || call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions", p.id)).body(axum::body::Body::empty()).unwrap(), "ada"));
        let (_, _, body) = list().await;
        assert_eq!(serde_json::from_str::<serde_json::Value>(&body).unwrap(), serde_json::json!({ "sessions": [], "on": false, "days": 3 }));
        let project = p.store.row(&p.id).unwrap().project_id;
        let rule = |on| Settings { access: Access::Team, sessions: crate::settings::SessionsRule { on, days: 3 }, ..Default::default() };
        p.store.put_settings(&project, &rule(true)).unwrap();
        assert_eq!(call(&p.app, send_session(&cookie, "rage")).await.0, 201);
        p.store.put_settings(&project, &rule(false)).unwrap();
        let (_, _, body) = list().await;
        assert!(body.contains("\"sessions\":[]"), "turning it off deletes them: {body}");
    }

    /// Only whoever reads the preview's notes lists or watches its sessions: someone the
    /// project's previews aren't open to gets a 404 for both, as for its notes; another preview
    /// shows none of this one's; and the preview's own host never answers one back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_note_readers_list_or_watch_sessions() {
        let p = pair();
        let cookie = ada_on_team(&p, true).await;
        let (_, _, body) = call(&p.app, send_session(&cookie, "request")).await;
        let session = serde_json::from_str::<serde_json::Value>(&body).unwrap()["session"].as_str().unwrap().to_string();
        let get = |path: String, who: &str| call(&p.app, as_person(Request::get(path).body(axum::body::Body::empty()).unwrap(), who));
        for path in [format!("/v1/previews/{}/notes", p.id), format!("/v1/previews/{}/sessions", p.id), format!("/v1/previews/{}/sessions/{session}", p.id)] {
            assert_eq!(get(path.clone(), "ada").await.0, 200, "{path}");
            let (status, _, body) = get(path.clone(), "bob").await;
            assert!(status == 404 && !body.contains("Pay now") && !body.contains("ada"), "{path}: {status} {body}");
        }
        assert_eq!(get(format!("/v1/previews/{}/sessions/{session}", p.other), "ada").await.0, 404, "another preview's");
        let (status, _, body) = call(&p.app, Request::get(crate::runtime::SESSION_PATH).header(header::HOST, SESSION_HOST).header(header::COOKIE, &cookie).body(axum::body::Body::empty()).unwrap()).await;
        assert!(status == 404 && !body.contains("Pay now"), "{status} {body}");
    }

    /// A kept session carries its timeline: the page's errors and its console's errors and
    /// warnings as its recorder heard them, each a line as a note's is (one line, 200 characters,
    /// the preview's secrets masked), the last 20 errors and 50 console lines; where its page went,
    /// masked too; and Ada's every request through roll sent in the time it covers, a waterfall
    /// on the replay's clock at when each was sent, each a note's request line with its path
    /// masked as a note's is, within the bytes a session adds, the failed and slow ones kept first.
    /// Never a request the page claims, an earlier one or anyone else's, nor a `console.log`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_kept_session_carries_its_console_and_waterfall_cleaned_and_capped() {
        let p = pair();
        let cookie = ada_on_team(&p, true).await;
        p.store
            .update_vars(&p.id, |v| {
                v.insert("SHOP_KEY".into(), "sk_live_hidden".into());
                Ok(())
            })
            .unwrap();
        let (ada, bob) = ("aaaaaaaaaaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbbbbbbbbbb");
        let now = p.store.now_ms().unwrap();
        let line = |ago: i64, path: &str, status: u16, ms: u64| crate::RequestLine { at: now - ago, service: "web".into(), method: "POST".into(), path: path.into(), status, ms, trace: Some("4bf92f3577b34da6a3ce929d0e0e4736".into()), id: None };
        // The session covers the last 4 s: one from before it, 250 quick ones with long paths (more
        // than a session's bytes hold), 10 failed ones among them, a slow one, and Bob's.
        p.rt.log_request(&p.id, line(10_000, "/api/before", 500, 15), ada);
        for i in 0..250 {
            let failed = i % 25 == 0;
            p.rt.log_request(&p.id, line(3_500 - i * 10, &format!("/api/item/{i}/{}", "x".repeat(200)), if failed { 502 } else { 200 }, 20), ada);
        }
        p.rt.log_request(&p.id, line(1_000, "/api/slow/sk_live_hidden", 200, 1_500), ada);
        p.rt.log_request(&p.id, line(1_000, "/api/bobs", 500, 15), bob);
        let mut events = vec![serde_json::json!({ "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [{ "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" }] })];
        events.push(serde_json::json!({ "k": "nav", "t": 0, "path": "/orders/sk_live_hidden?q=in_the_query" }));
        events.extend((0..25).map(|i| serde_json::json!({ "k": "error", "t": 100 + i, "m": format!("TypeError:\n   boom {i} {}", "é".repeat(300)) })));
        events.extend((0..60).map(|i| serde_json::json!({ "k": "console", "t": 200 + i, "l": if i % 2 == 0 { "error" } else { "warn" }, "m": format!("Payment\n  retry {i} {}", "é".repeat(300)) })));
        events.push(serde_json::json!({ "k": "console", "t": 3_400, "l": "warn", "m": "key sk_live_hidden expired" }));
        events.push(serde_json::json!({ "k": "console", "t": 3_450, "l": "log", "m": "just a log" }));
        events.push(serde_json::json!({ "k": "error", "t": 3_500, "m": "fetch failed with sk_live_hidden" }));
        events.push(serde_json::json!({ "k": "req", "t": 500, "method": "GET", "path": "/api/forged", "status": 500, "ms": 1 }));
        let body = serde_json::json!({ "v": 1, "path": "/checkout", "at": 4000, "events": events }).to_string();
        let send = Request::post(format!("{}?why=error", crate::runtime::SESSION_PATH)).header(header::HOST, SESSION_HOST).header(header::ORIGIN, format!("http://{SESSION_HOST}")).header(header::COOKIE, &cookie).body(axum::body::Body::from(body)).unwrap();
        let (status, _, body) = call(&p.app, send).await;
        assert_eq!(status, 201, "{body}");
        let session = serde_json::from_str::<serde_json::Value>(&body).unwrap()["session"].as_str().unwrap().to_string();
        let (status, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/{}/sessions/{session}", p.id)).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("sk_live_hidden") && !body.contains("4bf92f35") && !body.contains("in_the_query"), "masked, and no trace or query kept: {body}");
        let got: serde_json::Value = serde_json::from_str(&body).unwrap();
        let events = got["recording"]["events"].as_array().unwrap();
        let of = |k: &str| events.iter().filter(|e| e["k"] == k).collect::<Vec<_>>();
        let one_line = |m: &str| m.chars().count() <= 200 && !m.contains('\n') && !m.contains("  ");
        let errors = of("error");
        assert_eq!(errors.len(), crate::recording::LOG_ERRORS, "the last 20 errors");
        assert!(errors.iter().all(|e| one_line(e["m"].as_str().unwrap())), "each a note's line: {errors:?}");
        assert_eq!(errors.last().unwrap()["m"], "fetch failed with ***", "its words masked as a note's");
        let console = of("console");
        assert_eq!(console.len(), crate::recording::LOG_CONSOLE, "the last 50 console lines, never a log: {console:?}");
        assert!(console.iter().all(|e| one_line(e["m"].as_str().unwrap()) && (e["l"] == "error" || e["l"] == "warn")), "{console:?}");
        assert_eq!(console.last().unwrap()["m"], "key *** expired", "its words masked as a note's");
        assert_eq!(of("nav")[0]["path"], "/orders/***", "where it went, masked, without its query");
        let requests = of("req");
        let bytes: usize = requests.iter().map(|r| r.to_string().len() + 1).sum();
        assert!(requests.len() < 250 && bytes <= crate::recording::LOG_BYTES, "within the bytes a session adds: {} requests, {bytes} bytes", requests.len());
        assert!(requests.len() > 100, "the waterfall holds the quick ones too: {}", requests.len());
        let paths: Vec<&str> = requests.iter().map(|r| r["path"].as_str().unwrap()).collect();
        assert_eq!(requests.iter().filter(|r| r["status"] == 502).count(), 10, "every failed one kept first: {paths:?}");
        assert!(paths.contains(&"/api/slow/***"), "the slow one, masked: {paths:?}");
        for gone in ["/api/forged", "/api/before", "/api/bobs"] {
            assert!(!paths.contains(&gone), "{gone}: {paths:?}");
        }
        let at = |e: &serde_json::Value| e["t"].as_u64().unwrap();
        let slow = requests.iter().find(|r| r["path"] == "/api/slow/***").unwrap();
        assert!((1_400..=1_600).contains(&at(slow)), "on the replay's clock at when it was sent: {slow}");
        assert!(events.windows(2).all(|w| at(&w[0]) <= at(&w[1])), "in time with the replay");
        // Its list says what the timeline holds, and searches its requests' paths.
        let project = p.store.row(&p.id).unwrap().project_id;
        let (_, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/projects/{project}/sessions?q=API/SLOW")).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        let listed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let s = &listed["sessions"][0];
        assert!(s["id"] == session.as_str() && s["errors"] == 20 && s["console"] == 50 && s["requests"] == requests.len() && s["error"].as_str().is_some_and(|e| e.starts_with("TypeError: boom 6 ")), "{listed}");
        // And its console lines' words, only as they're kept: masked.
        let found = |q: &str| {
            let (app, project, q) = (p.app.clone(), project.clone(), q.to_string());
            async move {
                let (_, _, body) = call(&app, as_person(Request::get(format!("/v1/previews/projects/{project}/sessions?q={q}")).body(axum::body::Body::empty()).unwrap(), "ada")).await;
                serde_json::from_str::<serde_json::Value>(&body).unwrap()["sessions"].as_array().unwrap().len()
            }
        };
        assert_eq!(found("KEY%20***%20expired").await, 1, "what the console said");
        assert_eq!(found("sk_live_hidden").await, 0, "never what it said before it was masked");
    }

    /// What people did, as a project's list filters its sessions (PostHog's event filters): those
    /// where its person clicked an element, visited a page, met an error or had a request answered
    /// with a status at least so high, and one thing then another, each read from the session's
    /// sealed summary and never its recording (these sessions' recordings aren't recordings at
    /// all); a session kept before summaries had them still lists, and matches no such filter.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_projects_sessions_filter_by_what_people_did_without_opening_recordings() {
        let p = pair();
        ada_on_team(&p, true).await;
        let project = p.store.row(&p.id).unwrap().project_id;
        let now = p.store.now_ms().unwrap();
        // A summary as roll makes it from a page's recording and Ada's requests (`(sent ms ago, status)`).
        let rec = |events: serde_json::Value, requests: &[(i64, u16)]| {
            let json = crate::recording::clean(serde_json::json!({ "v": 1, "path": "/", "at": 5000, "events": events }).to_string().as_bytes(), None, &[], false).unwrap();
            let lines: Vec<_> = requests.iter().map(|&(ago, status)| crate::RequestLine { at: -ago, service: "web".into(), method: "GET".into(), path: "/api".into(), status, ms: 0, trace: None, id: None }).collect();
            crate::recording::log_summary(&crate::recording::session_log(&json, Some(&[][..]), &crate::recording::Proxied { own: lines, service: "web".into(), ..Default::default() }))
        };
        let snap = serde_json::json!({ "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [] });
        // On /checkout, a 404, clicked #pay, then an error.
        let paid = rec(serde_json::json!([snap, { "k": "nav", "t": 0, "path": "/checkout" }, { "k": "click", "t": 1000, "x": 1, "y": 1, "sel": "#pay" }, { "k": "error", "t": 2000, "m": "boom" }]), &[(3500, 404)]);
        // An error first, then to /checkout.
        let broke = rec(serde_json::json!([snap, { "k": "error", "t": 500, "m": "boom" }, { "k": "nav", "t": 1500, "path": "/checkout" }]), &[]);
        // A 503 on /home.
        let down = rec(serde_json::json!([snap, { "k": "nav", "t": 0, "path": "/home" }]), &[(4900, 503)]);
        let mut ids = std::collections::HashMap::new();
        for (n, (name, log)) in [("paid", paid), ("broke", broke), ("down", down), ("old", crate::recording::LogSummary::default())].into_iter().enumerate() {
            let k = crate::store::NewSession { preview: &p.id, project: &project, user: "usr_ada", handle: "ada", service: "web", path: "/", why: &["error"], ms: 4000, log: &log };
            let id = p.store.keep_session(&k, r#"{"v":1}"#).unwrap().unwrap();
            p.store.kept_at(&p.id, &id, now - 1000 * (n as i64 + 1));
            ids.insert(id, name);
        }
        let list = |query: &str| {
            let (app, project, ids, query) = (p.app.clone(), project.clone(), ids.clone(), query.to_string());
            async move {
                let (status, _, body) = call(&app, as_person(Request::get(format!("/v1/previews/projects/{project}/sessions{query}")).body(axum::body::Body::empty()).unwrap(), "ada")).await;
                if status != 200 {
                    return Err(status);
                }
                let v: serde_json::Value = serde_json::from_str(&body).unwrap();
                Ok(v["sessions"].as_array().unwrap().iter().map(|s| ids[s["id"].as_str().unwrap()]).collect::<Vec<_>>())
            }
        };
        assert_eq!(list("").await, Ok(vec!["paid", "broke", "down", "old"]));
        assert_eq!(list("?did=click:%23pay").await, Ok(vec!["paid"]));
        assert_eq!(list("?did=visit:/checkout").await, Ok(vec!["paid", "broke"]));
        assert_eq!(list("?did=error").await, Ok(vec!["paid", "broke"]));
        assert_eq!(list("?did=status:500").await, Ok(vec!["down"]));
        assert_eq!(list("?did=status:400").await, Ok(vec!["paid", "down"]));
        assert_eq!(list("?did=visit:/checkout&then=error").await, Ok(vec!["paid"]), "visited, then errored");
        assert_eq!(list("?did=error&then=visit:/checkout").await, Ok(vec!["broke"]), "errored, then visited");
        assert_eq!(list("?did=click:%23pay&then=status:500").await, Ok(vec![]));
        assert_eq!(list("?did=click:not%20a%20selector%7B").await, Err(400));
        assert_eq!(list("?then=error").await, Err(400), "then needs a did");
        // A funnel: each step after the one before, and how many of the sessions read reached each.
        let funnel = "?did=visit:/checkout&then=click:%23pay&then=error";
        assert_eq!(list(funnel).await, Ok(vec!["paid"]), "visited, clicked, then errored");
        let (_, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/projects/{project}/sessions{funnel}")).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["funnel"], serde_json::json!({ "read": 4, "reached": [2, 1, 1] }), "{body}");
        let (_, _, body) = call(&p.app, as_person(Request::get(format!("/v1/previews/projects/{project}/sessions")).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert!(serde_json::from_str::<serde_json::Value>(&body).unwrap()["funnel"].is_null(), "none without steps: {body}");
        let six = format!("?did=error{}", "&then=error".repeat(crate::recording::FUNNEL_STEPS));
        assert_eq!(list(&six).await, Err(400), "{} steps at most", crate::recording::FUNNEL_STEPS);
    }

    /// A project's saved filters of its sessions (PostHog's saved filters): made from the list's
    /// own fields, checked as its address is (never a session's data), listed to whoever reads the
    /// project's previews, except one naming a preview the caller doesn't read, and deleted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saved_session_filters_hold_only_a_filter_and_list_what_the_caller_reads() {
        let p = pair();
        ada_on_team(&p, true).await;
        let project = p.store.row(&p.id).unwrap().project_id;
        let send = |method: &str, path: String, body: Option<serde_json::Value>, who: &str, only: Option<String>| {
            let mut req = as_person(Request::builder().method(method).uri(path).body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default())).unwrap(), who);
            if let Some(only) = only {
                req.extensions_mut().insert(roll_auth::Reach(Arc::new(move |id: &str, _| id == only)));
            }
            let app = p.app.clone();
            async move { call(&app, req).await }
        };
        let filters = format!("/v1/previews/projects/{project}/session-filters");
        let save = |name: &str, filter: serde_json::Value| send("POST", filters.clone(), Some(serde_json::json!({ "name": name, "filter": filter })), "ada", None);
        let (status, _, body) = save("Checkout errors", serde_json::json!({ "did": "visit:/checkout", "then": ["error"], "q": "pay" })).await;
        assert_eq!(status, 201, "{body}");
        let checkout = serde_json::from_str::<serde_json::Value>(&body).unwrap()["filter"]["id"].as_str().unwrap().to_string();
        assert_eq!(save("Theirs", serde_json::json!({ "preview": p.other })).await.0, 201);
        for (name, filter) in [("No did", serde_json::json!({ "then": ["error"] })), ("Nothing", serde_json::json!({})), ("", serde_json::json!({ "why": "rage" })), ("A session's", serde_json::json!({ "why": "rage", "events": [] }))] {
            assert_eq!(save(name, filter.clone()).await.0, 400, "{name}: {filter}");
        }
        assert_eq!(save("Checkout errors", serde_json::json!({ "why": "rage" })).await.0, 409, "a name once");
        let names = |body: &str| serde_json::from_str::<serde_json::Value>(body).unwrap()["filters"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let (status, _, body) = send("GET", filters.clone(), None, "ada", None).await;
        assert!(status == 200 && names(&body) == ["Checkout errors", "Theirs"], "{body}");
        assert!(body.contains(r#""then":["error"]"#) && body.contains(r#""by":"ada""#), "{body}");
        let (_, _, body) = send("GET", filters.clone(), None, "ada", Some(p.id.clone())).await;
        assert_eq!(names(&body), ["Checkout errors"], "not one naming a preview they don't read");
        assert_eq!(send("GET", filters.clone(), None, "bob", None).await.0, 404);
        assert_eq!(send("DELETE", format!("{filters}/{checkout}"), None, "ada", None).await.0, 204);
        let (_, _, body) = send("GET", filters.clone(), None, "ada", None).await;
        assert_eq!(names(&body), ["Theirs"]);
    }

    /// A kept session's link (`link`): roll's dashboard's previews page naming the session and
    /// its preview, at its first error's moment in a project's list (none in a preview's own); and
    /// what it opens, the session's recording, is there for whoever reads the preview's notes and
    /// a 404 for anyone else.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_sessions_link_opens_at_its_moment_for_note_readers_only() {
        let p = pair();
        let cookie = ada_on_team(&p, true).await;
        let page = serde_json::json!({ "v": 1, "path": "/checkout", "at": 4000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [{ "i": 1, "p": 0, "n": "html" }] },
            { "k": "error", "t": 1500, "m": "TypeError: boom" },
        ] });
        let send = Request::post(format!("{}?why=error", crate::runtime::SESSION_PATH)).header(header::HOST, SESSION_HOST).header(header::ORIGIN, format!("http://{SESSION_HOST}")).header(header::COOKIE, &cookie).body(axum::body::Body::from(page.to_string())).unwrap();
        let (status, _, body) = call(&p.app, send).await;
        assert_eq!(status, 201, "{body}");
        let session = serde_json::from_str::<serde_json::Value>(&body).unwrap()["session"].as_str().unwrap().to_string();
        let project = p.store.row(&p.id).unwrap().project_id;
        let get = |path: String, who: &str| call(&p.app, as_person(Request::get(path).body(axum::body::Body::empty()).unwrap(), who));
        let (_, _, body) = get(format!("/v1/previews/projects/{project}/sessions"), "ada").await;
        let listed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let link = listed["sessions"][0]["link"].as_str().unwrap().to_string();
        assert_eq!(link, format!("https://roll.test/dashboard/projects/{project}/previews?session={session}&of={}&at=1500", p.id), "at its first error");
        let (_, _, body) = get(format!("/v1/previews/{}/sessions", p.id), "ada").await;
        let own: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(own["sessions"][0]["link"], format!("https://roll.test/dashboard/projects/{project}/previews?session={session}&of={}", p.id));
        // What the link opens: the session, by its preview, as the dashboard reads it.
        let url = url::Url::parse(&link).unwrap();
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let opens = format!("/v1/previews/{}/sessions/{}", q["of"], q["session"]);
        let (status, _, body) = get(opens.clone(), "ada").await;
        assert!(status == 200 && body.contains("TypeError: boom"), "{status} {body}");
        let (status, _, body) = get(opens, "bob").await;
        assert!(status == 404 && !body.contains("TypeError"), "{status} {body}");
        let (_, _, body) = get(format!("/v1/previews/projects/{project}/sessions"), "bob").await;
        assert!(!body.contains(&session), "nobody else is handed the link: {body}");
    }

    /// A project's sessions in one list (`GET /v1/previews/projects/{project}/sessions`): those
    /// of every preview the caller reads (each asked as its notes are), newest first, each with its
    /// preview and what its timeline holds, and the people they're of; never another preview's,
    /// and nothing for someone the project isn't open to. Filtered by person, page, why, preview
    /// and time, searched in the page and the errors' words, a page at a time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_projects_sessions_list_only_what_the_caller_reads_and_filters() {
        let p = pair();
        ada_on_team(&p, true).await;
        let project = p.store.row(&p.id).unwrap().project_id;
        let now = p.store.now_ms().unwrap();
        let keep = |preview: &str, handle: &str, path: &str, why: &[&str], error: Option<&str>, ago: i64| {
            let log = crate::recording::LogSummary { errors: error.map(str::to_string).into_iter().collect(), requests: 2, ..Default::default() };
            let k = crate::store::NewSession { preview, project: &project, user: &format!("usr_{handle}"), handle, service: "web", path, why, ms: 4000, log: &log };
            let id = p.store.keep_session(&k, r#"{"v":1}"#).unwrap().unwrap();
            p.store.kept_at(preview, &id, now - ago);
            id
        };
        let pay = keep(&p.id, "ada", "/checkout", &["error"], Some("TypeError: price is undefined"), 5_000);
        let rage = keep(&p.id, "bob", "/cart", &["rage"], None, 4_000);
        let sample = keep(&p.id, "ada", "/", &[], None, 3_000);
        let others = keep(&p.other, "eve", "/checkout", &["request", "error"], Some("Unhandled rejection: 503"), 2_000);
        p.store.update(&p.other, |r| r.trusted = false).unwrap();
        let get = |query: String, who: &str, only: Option<String>| {
            let mut req = as_person(Request::get(format!("/v1/previews/projects/{project}/sessions{query}")).body(axum::body::Body::empty()).unwrap(), who);
            if let Some(only) = only {
                req.extensions_mut().insert(roll_auth::Reach(Arc::new(move |id: &str, _| id == only)));
            }
            let app = p.app.clone();
            async move { call(&app, req).await }
        };
        let list = |query: &str| {
            let query = query.to_string();
            async move {
                let (status, _, body) = get(query, "ada", None).await;
                assert_eq!(status, 200, "{body}");
                serde_json::from_str::<serde_json::Value>(&body).unwrap()
            }
        };
        let ids = |v: &serde_json::Value| v["sessions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let all = list("").await;
        assert_eq!(ids(&all), [others.as_str(), sample.as_str(), rage.as_str(), pay.as_str()]);
        let first = &all["sessions"][0];
        assert!(first["preview"] == p.other.as_str() && first["by"] == "eve" && first["error"] == "Unhandled rejection: 503" && first["errors"] == 1 && first["requests"] == 2 && first["outside"] == true, "{first}");
        assert!(all["sessions"][1].get("outside").is_none() && all["people"] == serde_json::json!(["ada", "bob", "eve"]) && all["on"] == true && all["days"] == 3, "{all}");
        // Only the previews the caller reads, each asked as its notes are.
        let (status, _, body) = get(String::new(), "ada", Some(p.id.clone())).await;
        let one: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!((status, ids(&one)), (200, vec![sample.clone(), rage.clone(), pay.clone()]));
        assert!(one["people"] == serde_json::json!(["ada", "bob"]) && !body.contains("Unhandled rejection: 503") && !body.contains(r#""eve""#), "{body}");
        let (status, _, body) = get(String::new(), "bob", None).await;
        assert!(status == 404 && !body.contains("checkout"), "{status} {body}");
        // Its filters, and its search in the page and the errors' words.
        assert_eq!(ids(&list("?by=ada").await), [sample.as_str(), pay.as_str()]);
        assert_eq!(ids(&list("?path=/checkout").await), [others.as_str(), pay.as_str()]);
        assert_eq!(ids(&list("?why=error").await), [others.as_str(), pay.as_str()]);
        assert_eq!(ids(&list("?why=sample").await), [sample.as_str()]);
        assert_eq!(ids(&list(&format!("?preview={}", p.other)).await), [others.as_str()]);
        assert_eq!(ids(&list(&format!("?since={}&until={}", now - 4_500, now - 2_500)).await), [sample.as_str(), rage.as_str()]);
        assert_eq!(ids(&list("?q=PRICE").await), [pay.as_str()]);
        assert_eq!(ids(&list("?q=cart").await), [rage.as_str()]);
        assert_eq!(get("?why=boom".into(), "ada", None).await.0, 400);
        // A page at a time.
        let page = list("?limit=2").await;
        assert_eq!(ids(&page), [others.as_str(), sample.as_str()]);
        let rest = list(&format!("?limit=2&after={}", page["next"].as_str().unwrap())).await;
        assert!(ids(&rest) == [rage.as_str(), pay.as_str()] && rest["next"].is_null(), "{rest}");
    }

    /// A project's sessions list reads a bounded part of the project for a page, never every
    /// session it keeps: a search whose match is past what one page reads ends that page early,
    /// and its `next` reaches the match.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_projects_sessions_search_reads_a_bounded_part_a_page() {
        let p = pair();
        ada_on_team(&p, true).await;
        let project = p.store.row(&p.id).unwrap().project_id;
        let now = p.store.now_ms().unwrap();
        let keep = |preview: &str, path: &str, ago: i64| {
            let log = crate::recording::LogSummary { errors: vec!["TypeError: boom".into()], ..Default::default() };
            let k = crate::store::NewSession { preview, project: &project, user: "usr_ada", handle: "ada", service: "web", path, why: &["error"], ms: 4000, log: &log };
            let id = p.store.keep_session(&k, r#"{"v":1}"#).unwrap().unwrap();
            p.store.kept_at(preview, &id, now - ago);
            id
        };
        let needle = keep(&p.id, "/needle", 100_000);
        // Newer than it, more than a page reads: other previews' of the project, which Ada reads.
        let scanned = crate::engine::SESSIONS_SCANNED;
        let others = more_previews(&p, (scanned + 20).div_ceil(crate::recording::SESSIONS_KEPT));
        for i in 0..scanned + 20 {
            keep(&others[i / crate::recording::SESSIONS_KEPT], "/haystack", 1_000 + i as i64);
        }
        let list = |query: String| {
            let app = p.app.clone();
            let project = project.clone();
            async move {
                let (status, _, body) = call(&app, as_person(Request::get(format!("/v1/previews/projects/{project}/sessions{query}")).body(axum::body::Body::empty()).unwrap(), "ada")).await;
                assert_eq!(status, 200, "{body}");
                serde_json::from_str::<serde_json::Value>(&body).unwrap()
            }
        };
        let first = list("?q=needle".into()).await;
        assert!(first["sessions"].as_array().unwrap().is_empty() && first["next"].is_string(), "the first page stops where it got to: {first}");
        let rest = list(format!("?q=needle&after={}", first["next"].as_str().unwrap())).await;
        assert!(rest["sessions"][0]["id"] == needle.as_str() && rest["next"].is_null(), "{rest}");
    }

    /// `n` more previews of `p`'s project (changes 10 on), ready: their ids.
    fn more_previews(p: &Pair, n: usize) -> Vec<String> {
        let row = p.store.row(&p.id).unwrap();
        (0..n)
            .map(|i| {
                let new = crate::store::New {
                    project_id: row.project_id.clone(),
                    key: format!("pr{}", 10 + i),
                    project_name: "shop".into(),
                    repo: "acme/web".into(),
                    change_id: Some(format!("chg_{}", 10 + i)),
                    branch: None,
                    number: Some(10 + i as i64),
                    title: "t".into(),
                    github_pr: Some(10 + i as i64),
                    head: "cs_1".into(),
                    trusted: true,
                    state: crate::State::Ready,
                    expires_at: None,
                    created_by: "roll".into(),
                };
                p.store.create(&new).unwrap().0.id
            })
            .collect()
    }

    /// A grant that reads one of the project's previews lists only that preview's sessions: a page
    /// of them never holds another's, nor a `next` past what it reads, however many newer sessions
    /// the project's other previews keep; and asked for one preview (`?preview=`), a quiet one's
    /// older sessions are found past a busy one's, whoever asks.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_grant_on_one_preview_never_pages_through_anothers_sessions() {
        let p = pair();
        ada_on_team(&p, true).await;
        let project = p.store.row(&p.id).unwrap().project_id;
        let now = p.store.now_ms().unwrap();
        let keep = |preview: &str, path: &str, ago: i64| {
            let log = crate::recording::LogSummary { errors: vec!["TypeError: boom".into()], ..Default::default() };
            let k = crate::store::NewSession { preview, project: &project, user: "usr_ada", handle: "ada", service: "web", path, why: &["error"], ms: 4000, log: &log };
            let id = p.store.keep_session(&k, r#"{"v":1}"#).unwrap().unwrap();
            p.store.kept_at(preview, &id, now - ago);
            id
        };
        // The quiet preview's one session, older than more than a page reads of busy ones'.
        let quiet = keep(&p.id, "/quiet", 100_000);
        let scanned = crate::engine::SESSIONS_SCANNED;
        let busy = more_previews(&p, (scanned + 20).div_ceil(crate::recording::SESSIONS_KEPT));
        for i in 0..scanned + 20 {
            keep(&busy[i / crate::recording::SESSIONS_KEPT], "/busy", 1_000 + i as i64);
        }
        let list = |query: String, only: Option<String>| {
            let app = p.app.clone();
            let project = project.clone();
            async move {
                let mut req = as_person(Request::get(format!("/v1/previews/projects/{project}/sessions{query}")).body(axum::body::Body::empty()).unwrap(), "ada");
                if let Some(only) = only {
                    req.extensions_mut().insert(roll_auth::Reach(Arc::new(move |id: &str, _| id == only)));
                }
                let (status, _, body) = call(&app, req).await;
                assert_eq!(status, 200, "{body}");
                serde_json::from_str::<serde_json::Value>(&body).unwrap()
            }
        };
        // A grant on the quiet preview: its session at once, nothing else, no page after it, for a
        // search and a filter alike.
        for query in ["", "?q=busy", "?by=ada", "?path=/busy", "?why=error"] {
            let page = list(query.into(), Some(p.id.clone())).await;
            let ids: Vec<&str> = page["sessions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
            let want: Vec<&str> = if query.contains("busy") { vec![] } else { vec![quiet.as_str()] };
            assert!(ids == want && page["next"].is_null(), "{query}: {page}");
        }
        // Ada reads them all: asked for the quiet preview, its session is on the first page.
        let page = list(format!("?preview={}", p.id), None).await;
        assert!(page["sessions"][0]["id"] == quiet.as_str() && page["sessions"].as_array().unwrap().len() == 1 && page["next"].is_null(), "{page}");
    }

    /// A note's session replay: the page's recording comes in with the note from the page's own
    /// origin only, bounded; it's kept sealed, masked again by roll whatever the recorder did (a
    /// typed value is never in it, nor a script or a handler, and its error lines and the paths it
/// went to hold the preview's values masked); only the note's author attaches
    /// it, once; whoever reads the note reads it in roll (a fork's marked outside), and nobody
    /// reads it from the preview's host, nor through another preview, nor once the note is
    /// resolved; the preview's teardown takes what's left.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_notes_session_replay_is_kept_sealed_and_masked_for_its_readers() {
        let Pair { _dir, db, store, engine, app, id, other, .. } = pair();
        let host = "web-pr1-shop.preview.test";
        // (status, x-roll-outside, body)
        let send = |req: Request<axum::body::Body>| {
            let app = app.clone();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let (status, outside) = (r.status().as_u16(), r.headers().contains_key(roll_auth::lockdown::OUTSIDE_HEADER));
                (status, outside, String::from_utf8_lossy(&axum::body::to_bytes(r.into_body(), 4 << 20).await.unwrap()).to_string())
            }
        };
        // In through `preview`'s link (its cookie), on a page that started a visit (`visit`'s): the
        // page's own script, sending from its origin.
        let cookie = |preview: &str| format!("roll_access_{preview}={}; roll_own_{preview}=aaaaaaaaaaaaaaaaaaaaaaaa", store.access(preview).unwrap().unwrap().token);
        let upload_as = |visit: &str, origin: &str, body: Vec<u8>| {
            let cookie = format!("roll_access_{id}={}; roll_own_{id}={visit}", store.access(&id).unwrap().unwrap().token);
            send(Request::post(crate::runtime::RECORDING_PATH).header(header::HOST, host).header(header::ORIGIN, origin).header(header::COOKIE, cookie).body(axum::body::Body::from(body)).unwrap())
        };
        let upload = |origin: &str, body: Vec<u8>| upload_as("aaaaaaaaaaaaaaaaaaaaaaaa", origin, body);
        let own = format!("http://{host}");
        // What a recorder that masked nothing would send: a typed value, a password, a textarea's
        // and an editable region's words, a card number the page marked, a script, a handler, a
        // `javascript:` link, roll's own toolbar; then the same again as the page changes.
        let recording = serde_json::json!({ "v": 1, "path": "/checkout?token=tok_in_the_query", "at": 4000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" },
                { "i": 2, "p": 1, "n": "body", "a": { "onload": "steal()" } },
                { "i": 3, "p": 2, "n": "h1" }, { "i": 4, "p": 3, "x": "Pay now" },
                { "i": 5, "p": 2, "n": "input", "a": { "type": "email", "value": "ada@typed.example", "placeholder": "Email" } },
                { "i": 6, "p": 2, "n": "input", "a": { "type": "password", "value": "hunter2-typed" } },
                { "i": 7, "p": 2, "n": "textarea", "a": { "value": "a typed letter" } }, { "i": 8, "p": 7, "x": "its default words" },
                { "i": 9, "p": 2, "n": "div", "a": { "contenteditable": "" } }, { "i": 10, "p": 9, "x": "an edited draft" },
                { "i": 11, "p": 2, "n": "p", "a": { "data-roll-mask": "", "title": "card 4111" } }, { "i": 12, "p": 11, "x": "4111 1111" },
                { "i": 13, "p": 2, "n": "script" }, { "i": 14, "p": 13, "x": "steal()" },
                { "i": 15, "p": 2, "n": "a", "a": { "href": " JavaScript:steal()", "class": "pay" } },
                { "i": 16, "p": 2, "n": "div", "a": { "data-roll-feedback": "" } }, { "i": 17, "p": 16, "x": "roll's toolbar" },
                { "i": 18, "p": 2, "n": "input", "a": { "type": "submit", "value": "Send it" } },
            ] },
            { "k": "mut", "t": 1500, "add": [{ "i": 20, "p": 9, "x": "more of the draft" }, { "i": 21, "p": 2, "n": "script" }, { "i": 22, "p": 21, "x": "steal()" }],
              "attr": [[5, "value", "ada+more@typed.example"], [6, "type", "text"], [6, "value", "hunter2-shown"], [3, "onclick", "steal()"]],
              "text": [[12, "4242 4242"], [4, "Paid"]] },
            { "k": "scroll", "t": 2000, "id": 0, "x": 0, "y": 320 },
            { "k": "nav", "t": 2500, "path": "/orders/sk_live_hidden" },
            { "k": "error", "t": 2600, "m": "fetch failed with sk_live_hidden" },
            { "k": "click", "t": 3000, "x": 40, "y": 60 },
        ] })
        .to_string()
        .into_bytes();
        // Nothing is kept without the deployment key (nothing in the clear), and the page's
        // script is told not to record.
        let script = |cookie: String| send(Request::get("/__roll/feedback.js").header(header::HOST, host).header(header::COOKIE, cookie).body(axum::body::Body::empty()).unwrap());
        assert_eq!(upload(&own, recording.clone()).await, (200, false, "{}".to_string()));
        assert!(script(cookie(&id)).await.2.contains("recorder = null(host, CANVAS, !!SESSIONS)"));
        let _ = store.sealer.set(Arc::new(Hex));
        assert!(script(cookie(&id)).await.2.contains("new MutationObserver"));
        // A value the preview is given, which its page's error line and address hold (kept sealed: the key is set now).
        store
            .update_vars(&id, |v| {
                v.insert("SHOP_KEY".into(), "sk_live_hidden".into());
                Ok(())
            })
            .unwrap();
        // From the page's own origin only, read no further than its cap, and only a recording.
        assert_eq!(upload("https://evil.example", recording.clone()).await.0, 403);
        assert_eq!(upload(&own, vec![b' '; crate::recording::MAX + 1]).await.0, 413);
        assert_eq!(upload(&own, br#"{"v":1,"at":0,"events":[{"k":"click","t":0,"x":1,"y":1}]}"#.to_vec()).await.0, 400, "no snapshot");
        assert_eq!(upload(&own, br#"{"v":1,"at":0,"events":[],"html":"<script>"}"#.to_vec()).await.0, 400, "not its shape");
        let (status, _, body) = upload(&own, recording.clone()).await;
        assert_eq!(status, 201, "{body}");
        let token = serde_json::from_str::<serde_json::Value>(&body).unwrap()["recording"].as_str().unwrap().to_string();
        assert!(token.starts_with("rrc_") && !body.contains("Pay now"), "a token, never the recording: {body}");
        // At rest it's sealed, bound to its preview and its row: nothing of the page in the file.
        let file = store.at_rest(&db);
        assert!(file.contains(&hex::encode(format!("preview-note-recording:{id}:{token}"))) && !file.contains("Pay now"), "sealed at rest");
        // Ada's note (`rev_1`) takes it: its author only, a token once.
        let attach = |preview: &str, who: &str, token: &str| {
            let mut req = Request::post(format!("/v1/previews/{preview}/notes/rev_1/recording")).header(header::CONTENT_TYPE, "application/json").body(axum::body::Body::from(serde_json::json!({ "recording": token }).to_string())).unwrap();
            req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            send(req)
        };
        // As a person signed in to roll: Ada, whose project it is, or Bob, who has no part in it.
        let read_as = |preview: &str, note: &str, who: &str| {
            let mut req = Request::get(format!("/v1/previews/{preview}/notes/{note}/recording")).body(axum::body::Body::empty()).unwrap();
            req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            send(req)
        };
        let read = |preview: &str, note: &str| read_as(preview, note, "ada");
        assert_eq!(read(&id, "rev_1").await.0, 404, "none until its note takes it");
        assert!(matches!(engine.attach_recording(&id, "rev_1", &token, Some(&["bob".to_string()])).await, Err(crate::Error::Forbidden(_))), "someone else's note");
        assert_eq!(attach(&other, "ada", &token).await.0, 404, "another preview's note takes none of this one's");
        assert_eq!(attach(&id, "ada", &token).await.0, 200);
        assert_eq!(attach(&id, "ada", &token).await.0, 404, "a token is taken once");
        let (_, _, notes) = send(Request::get(format!("/v1/previews/{id}/notes")).body(axum::body::Body::empty()).unwrap()).await;
        assert_eq!(serde_json::from_str::<serde_json::Value>(&notes).unwrap()["notes"][0]["recording"], true, "{notes}");
        // Whoever reads the note reads its replay in roll: what the page looked like and what was
        // done, from the service's own origin, and nothing a person typed or that runs.
        let (status, outside, body) = read(&id, "rev_1").await;
        assert_eq!((status, outside), (200, false), "{body}");
        let got: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!((got["origin"].as_str(), got["recording"]["path"].as_str(), got["recording"]["at"].as_u64()), (Some("http://web-pr1-shop.preview.test"), Some("/checkout"), Some(4000)), "{body}");
        for kept in ["Pay now", "Paid", "Email", "Send it", "\"class\":\"pay\"", "\"k\":\"scroll\"", "\"k\":\"click\""] {
            assert!(body.contains(kept), "{kept} is the page's: {body}");
        }
        for typed in ["typed.example", "hunter2", "a typed letter", "its default words", "an edited draft", "more of the draft", "4111", "4242", "tok_in_the_query"] {
            assert!(!body.contains(typed), "{typed} was typed, or marked: {body}");
        }
        for active in ["steal()", "script", "onload", "onclick", "JavaScript:", "roll's toolbar"] {
            assert!(!body.contains(active), "{active} runs, or is roll's own: {body}");
        }
        // Its page's error line and the page it went to, the preview's values masked as a kept
        // session's are.
        let of = |k: &str| got["recording"]["events"].as_array().unwrap().iter().find(|e| e["k"] == k).cloned().unwrap_or_default();
        assert_eq!((of("error")["m"].as_str(), of("nav")["path"].as_str()), (Some("fetch failed with ***"), Some("/orders/***")), "{body}");
        assert!(!body.contains("sk_live_hidden"), "{body}");
        let nodes = got["recording"]["events"][0]["nodes"].as_array().unwrap();
        let attrs = |i: u64| nodes.iter().find(|n| n["i"] == i).map(|n| n["a"].clone()).unwrap_or_default();
        assert_eq!(attrs(5)["value"], "•".repeat("ada@typed.example".len()), "a typed value is as many dots");
        assert!(attrs(6).get("value").is_none(), "a password's value isn't kept, not its length: {}", attrs(6));
        assert!(!got["recording"]["events"][1]["attr"].as_array().unwrap().iter().any(|a| a[0] == 6 && a[1] == "value"), "nor once the field shows it as text");
        // Someone who can't read the note (the project's previews aren't theirs to open) reads
        // nothing of it: not that the preview is there, and not its replay.
        let (status, _, body) = read_as(&id, "rev_1", "bob").await;
        assert!(status == 404 && !body.contains("Pay now") && !body.contains("recording"), "{status} {body}");
        assert_eq!(attach(&id, "bob", &token).await.0, 404);
        // A fork's preview may record; what it sent is its code's words wherever it's read.
        store.update(&id, |r| r.trusted = false).unwrap();
        let (status, outside, body) = read(&id, "rev_1").await;
        assert!(status == 200 && outside && body.contains("\"outside\":true"), "{status} {body}");
        store.update(&id, |r| r.trusted = true).unwrap();
        // Nobody reads one from the preview's host (its page's code would be the one reading),
        // whoever they came in as, and the app never answers for it; nor through another preview.
        let from_host = |host: &str, cookie: Option<String>| {
            let mut b = Request::get(format!("{}?note=rev_1", crate::runtime::RECORDING_PATH)).header(header::HOST, host);
            if let Some(c) = cookie {
                b = b.header(header::COOKIE, c);
            }
            send(b.body(axum::body::Body::empty()).unwrap())
        };
        let (status, _, body) = from_host(host, Some(cookie(&id))).await;
        assert!(status == 404 && !body.contains("Pay now"), "{status} {body}");
        assert_eq!(from_host(host, None).await.0, 401, "nor a visitor with no way in");
        assert_eq!(from_host(host, Some(cookie(&other))).await.0, 401, "nor another preview's visitor");
        assert_eq!(read(&other, "rev_1").await.0, 404);
        assert_eq!(read(&id, "rev_2").await.0, 404, "a note that isn't the change's");
        // What a page sends is counted per visit and waits per visitor: one visit's uploads,
        // however many, never push out another's replay before its note takes it, and past
        // `UPLOADS_PER_HOUR` an hour they're refused before they're read; a new visit id on each
        // upload gets no more than `PREVIEW_UPLOADS_PER_HOUR` for the whole preview. A page with
        // no visit sends none.
        let token_of = |body: &str| serde_json::from_str::<serde_json::Value>(body).unwrap()["recording"].as_str().unwrap_or_else(|| panic!("{body}")).to_string();
        let theirs = token_of(&upload_as("bbbbbbbbbbbbbbbbbbbbbbbb", &own, recording.clone()).await.2);
        for n in 0..crate::notes::UPLOADS_PER_HOUR {
            assert_eq!(upload_as("cccccccccccccccccccccccc", &own, recording.clone()).await.0, 201, "upload {n}");
        }
        let (status, _, body) = upload_as("cccccccccccccccccccccccc", &own, recording.clone()).await;
        assert_eq!(status, 429, "{body}");
        assert!(store.claim_recording(&id, &theirs, "team", "rev_3").unwrap(), "another visit's replay still waits");
        store.drop_recording(&id, "rev_3").unwrap();
        let nobody = send(Request::post(crate::runtime::RECORDING_PATH).header(header::HOST, host).header(header::ORIGIN, &own).header(header::COOKIE, format!("roll_access_{id}={}", store.access(&id).unwrap().unwrap().token)).body(axum::body::Body::from(recording.clone())).unwrap()).await;
        assert_eq!(nobody.0, 403, "{}", nobody.2);
        // Resolved, the note keeps none; the preview's teardown takes one that still waits.
        engine.resolve_note(&id, "rev_1", "ada").await.unwrap();
        assert_eq!(read(&id, "rev_1").await.0, 404);
        assert!(store.recorded_notes(&id).unwrap().is_empty());
        let (_, _, body) = upload(&own, recording.clone()).await;
        let waiting = serde_json::from_str::<serde_json::Value>(&body).unwrap()["recording"].as_str().unwrap().to_string();
        // A new visit id on each upload still runs into the preview's own hour.
        let mut refused = None;
        for n in 0..crate::notes::PREVIEW_UPLOADS_PER_HOUR {
            let (status, _, body) = upload_as(&format!("{n:024}"), &own, recording.clone()).await;
            if status != 201 {
                refused = Some((status, body));
                break;
            }
        }
        assert!(matches!(&refused, Some((429, _))), "{refused:?}");
        store.remove(&id).unwrap();
        assert!(!store.claim_recording(&id, &waiting, "team", "rev_1").unwrap(), "gone with the preview");
    }

    /// A PNG that's whole as roll checks one (its signature, then `pad` bytes, then its end).
    fn png(pad: usize) -> Vec<u8> {
        [b"\x89PNG\r\n\x1a\n".as_slice(), &vec![7; pad], b"\0\0\0\0IEND\xae\x42\x60\x82"].concat()
    }

    /// A WebP that's whole as roll checks one (its RIFF size its length).
    fn webp() -> Vec<u8> {
        [b"RIFF".as_slice(), &24u32.to_le_bytes(), b"WEBPVP8L", &[0; 16]].concat()
    }

    /// A WOFF2 that's whole as roll checks one (its length in its header).
    fn woff2(len: usize) -> Vec<u8> {
        [b"wOF2\0\x01\0\0".as_slice(), &(len as u32).to_be_bytes(), &vec![0; len - 12]].concat()
    }

    /// A replay's pictures and fonts from a private preview are kept with it when it's kept, once
    /// a preview however many recordings show them, and served from roll's copy to whoever reads
    /// the note after the service stops answering: a picture past the 256 KiB a picture was read
    /// live at too, never one past its cap, and none past the recording's own 2 MiB (another
    /// recording of the page, near 2 MiB itself, keeps its font and not its picture). Each goes
    /// in the write that drops the last recording showing it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replays_pictures_and_fonts_are_kept_once_a_preview_until_none_shows_them() {
        let Pair { _dir, store, engine, app, id, rt, .. } = pair();
        let _ = store.sealer.set(Arc::new(Hex));
        let host = "web-pr1-shop.preview.test";
        let own = format!("http://{host}");
        let hero = png(300 << 10);
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        rt.pretend_running(&id, "web", upstream.local_addr().unwrap());
        let down = Arc::new(AtomicBool::new(false));
        let (is_down, served) = (down.clone(), hero.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                let (is_down, hero) = (is_down.clone(), served.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let path = String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap_or("").to_string();
                    let (status, kind, body) = match path.as_str() {
                        _ if is_down.load(Ordering::SeqCst) => ("404 Not Found", "text/plain", b"gone".to_vec()),
                        "/hero.png" => ("200 OK", "image/png", hero),
                        "/a.woff2" => ("200 OK", "application/octet-stream", woff2(64 << 10)),
                        "/huge.png" => ("200 OK", "image/png", png(crate::recording::assets::PICTURE_MAX)),
                        _ => ("404 Not Found", "text/plain", b"no".to_vec()),
                    };
                    let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        let send = |req: Request<axum::body::Body>| {
            let app = app.clone();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let (status, kind) = (r.status().as_u16(), r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string());
                (status, kind, axum::body::to_bytes(r.into_body(), 4 << 20).await.unwrap().to_vec())
            }
        };
        let as_who = |mut req: Request<axum::body::Body>, who: &str| {
            req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            req
        };
        // The page, with its font, a picture past the old 256 KiB and one past the cap; the
        // second recording of it carries 1.8 MiB of text besides.
        let face = format!("@font-face{{font-family:Own;src:url(\"{own}/a.woff2\") format(\"woff2\")}}body{{font-family:Own}}");
        let recording = |text: usize| {
            serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": [
                { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [
                    { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "head" }, { "i": 3, "p": 2, "n": "style" }, { "i": 4, "p": 3, "x": face },
                    { "i": 5, "p": 1, "n": "body" }, { "i": 6, "p": 5, "n": "img", "a": { "src": "/hero.png" } }, { "i": 7, "p": 5, "n": "img", "a": { "src": "/huge.png" } },
                    { "i": 8, "p": 5, "n": "p" }, { "i": 9, "p": 8, "x": "a".repeat(text) },
                ] },
            ] })
            .to_string()
        };
        let cookie = format!("roll_access_{id}={}; roll_own_{id}=aaaaaaaaaaaaaaaaaaaaaaaa", store.access(&id).unwrap().unwrap().token);
        let mut tokens = Vec::new();
        for text in [10, 1_800_000] {
            let (status, _, body) = send(Request::post(crate::runtime::RECORDING_PATH).header(header::HOST, host).header(header::ORIGIN, &own).header(header::COOKIE, &cookie).body(axum::body::Body::from(recording(text))).unwrap()).await;
            assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
            tokens.push(serde_json::from_slice::<serde_json::Value>(&body).unwrap()["recording"].as_str().unwrap().to_string());
        }
        let (first, second) = (tokens[0].clone(), tokens[1].clone());
        // Kept in the background: the first's font and picture, the second's font.
        for _ in 0..100 {
            if store.replay_asset(&id, &first, "p0").unwrap().is_some() && store.replay_asset(&id, &second, "f0").unwrap().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(store.replay_assets_kept(&id).unwrap().0, 2, "the font once, the picture once");
        assert!(store.replay_asset(&id, &second, "p0").unwrap().is_none(), "past the second's own 2 MiB");
        assert!(store.replay_asset(&id, &first, "p1").unwrap().is_none(), "past a picture's cap");
        assert!(store.claim_recording(&id, &first, "team", "rev_1").unwrap());
        // The service gone quiet, its note's replay shows them still, to its readers only.
        down.store(true, Ordering::SeqCst);
        let asset = |what: &str, who: &str| send(as_who(Request::get(format!("/v1/previews/{id}/notes/rev_1/recording/{what}")).body(axum::body::Body::empty()).unwrap(), who));
        assert_eq!(asset("pictures/0", "ada").await, (200, "image/png".to_string(), hero));
        assert_eq!(asset("fonts/0", "ada").await, (200, "font/woff2".to_string(), woff2(64 << 10)));
        assert_eq!(asset("pictures/1", "ada").await.0, 404);
        assert_eq!(asset("fonts/0", "bob").await.0, 404);
        // The first's note resolved, its picture goes; the font stays for the second.
        engine.resolve_note(&id, "rev_1", "ada").await.unwrap();
        assert_eq!(store.replay_assets_kept(&id).unwrap().0, 1);
        assert!(store.replay_asset(&id, &second, "f0").unwrap().is_some());
        // The second pushed out of the visit's waiting ones by newer, the font goes too.
        for _ in 0..crate::recording::WAITING {
            let (status, _, _) = send(Request::post(crate::runtime::RECORDING_PATH).header(header::HOST, host).header(header::ORIGIN, &own).header(header::COOKIE, &cookie).body(axum::body::Body::from(serde_json::json!({ "v": 1, "path": "/", "at": 1, "events": [{ "k": "snap", "t": 0, "w": 1, "h": 1, "x": 0, "y": 0, "nodes": [] }] }).to_string())).unwrap()).await;
            assert_eq!(status, 201);
        }
        assert_eq!(store.replay_assets_kept(&id).unwrap(), (0, 0));
    }

    /// A JPEG of `w`×`h` pixels as its header says, `len` bytes, whole as roll checks one.
    fn jpeg(w: u16, h: u16, len: usize) -> Vec<u8> {
        let head = [&[0xff, 0xd8, 0xff, 0xc0, 0, 17, 8][..], &h.to_be_bytes(), &w.to_be_bytes(), &[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]].concat();
        [head.clone(), vec![0; len - head.len() - 2], vec![0xff, 0xd9]].concat()
    }

    /// A WebP of `w`×`h` pixels as its header says (`VP8X`), whole as roll checks one.
    fn webp_of(w: u32, h: u32) -> Vec<u8> {
        [b"RIFF".as_slice(), &22u32.to_le_bytes(), b"WEBPVP8X", &10u32.to_le_bytes(), &[0; 4], &(w - 1).to_le_bytes()[..3], &(h - 1).to_le_bytes()[..3]].concat()
    }

    /// The sandbox, as rolld's runtime is it: what it was asked (bytes, scale, side), and a WebP
    /// of the size asked, or still past 1 MiB for a photo of 3,000,000 bytes.
    struct Shrinks(parking_lot::Mutex<Vec<(usize, f64, u32)>>);

    #[async_trait::async_trait]
    impl crate::ports::Shrinker for Shrinks {
        async fn shrink(&self, photos: Vec<crate::recording::assets::Shrink>) -> anyhow::Result<Vec<Result<Vec<u8>, String>>> {
            Ok(photos
                .iter()
                .map(|p| {
                    self.0.lock().push((p.bytes.len(), p.scale, p.side));
                    let (w, h) = crate::recording::assets::dimensions(p.kind, &p.bytes).unwrap();
                    if p.bytes.len() == 3_000_000 { Err("still past 1 MiB".into()) } else { Ok(webp_of((f64::from(w) * p.scale).round() as u32, (f64::from(h) * p.scale).round() as u32)) }
                })
                .collect())
        }
    }

    /// A replay's photo past 1 MiB is kept shrunk to the largest size it was shown at (twice its
    /// CSS pixels; the recorder's size clamped, never the page's word past 4096), outside rolld,
    /// and served as that WebP to whoever reads the note; one that can't be shrunk under 1 MiB, or
    /// whose header says it's a decompression bomb (never sent to be decoded), isn't kept, and its
    /// route says why.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replays_photo_past_1_mib_is_kept_shrunk_to_its_shown_size_or_says_why_not() {
        let Pair { _dir, store, engine, app, id, rt, .. } = pair();
        let _ = store.sealer.set(Arc::new(Hex));
        let shrinks = Arc::new(Shrinks(parking_lot::Mutex::new(Vec::new())));
        let _ = engine.shrinker.set(shrinks.clone());
        let host = "web-pr1-shop.preview.test";
        let own = format!("http://{host}");
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        rt.pretend_running(&id, "web", upstream.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let path = String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap_or("").to_string();
                    let (kind, body) = match path.as_str() {
                        "/hero.jpg" => ("image/jpeg", jpeg(4000, 3000, 2_500_000)),
                        "/wide.jpg" => ("image/jpeg", jpeg(4000, 3000, 2_000_000)),
                        "/stubborn.jpg" => ("image/jpeg", jpeg(3000, 2000, 3_000_000)),
                        "/bomb.jpg" => ("image/jpeg", jpeg(20000, 20000, 2_000_000)),
                        _ => ("text/plain", b"no".to_vec()),
                    };
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        let send = |req: Request<axum::body::Body>| {
            let app = app.clone();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let (status, kind) = (r.status().as_u16(), r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string());
                (status, kind, axum::body::to_bytes(r.into_body(), 4 << 20).await.unwrap().to_vec())
            }
        };
        let as_ada = |mut req: Request<axum::body::Body>| {
            req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            req
        };
        // The hero shown at 640×480 and at 320×240: its largest; the wide one in a box past
        // any screen.
        let recording = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" },
                { "i": 3, "p": 2, "n": "img", "a": { "src": "/hero.jpg", "data-roll-box": "640x480" } },
                { "i": 4, "p": 2, "n": "img", "a": { "src": "/hero.jpg", "data-roll-box": "320x240" } },
                { "i": 5, "p": 2, "n": "img", "a": { "src": "/wide.jpg", "data-roll-box": "900000x2" } },
                { "i": 6, "p": 2, "n": "img", "a": { "src": "/stubborn.jpg", "data-roll-box": "300x200" } },
                { "i": 7, "p": 2, "n": "img", "a": { "src": "/bomb.jpg", "data-roll-box": "300x300" } },
            ] },
        ] });
        let cookie = format!("roll_access_{id}={}; roll_own_{id}=aaaaaaaaaaaaaaaaaaaaaaaa", store.access(&id).unwrap().unwrap().token);
        let (status, _, body) = send(Request::post(crate::runtime::RECORDING_PATH).header(header::HOST, host).header(header::ORIGIN, &own).header(header::COOKIE, cookie).body(axum::body::Body::from(recording.to_string())).unwrap()).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let token = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["recording"].as_str().unwrap().to_string();
        for _ in 0..100 {
            if store.replay_asset_skip(&id, &token, "p3").unwrap().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(store.claim_recording(&id, &token, "team", "rev_1").unwrap());
        let picture = |n: usize| send(as_ada(Request::get(format!("/v1/previews/{id}/notes/rev_1/recording/pictures/{n}")).body(axum::body::Body::empty()).unwrap()));
        // Shrunk to twice the largest box it was shown in (1280×960 of 4000×3000), and served so.
        let (status, kind, hero) = picture(0).await;
        assert_eq!((status, kind.as_str()), (200, "image/webp"), "{}", String::from_utf8_lossy(&hero));
        assert_eq!(crate::recording::assets::dimensions("image/webp", &hero), Some((1280, 960)));
        // The wide one's box clamped to 4096 CSS pixels: twice that is past it, so it keeps its
        // own size, re-encoded.
        let (status, _, wide) = picture(1).await;
        assert_eq!((status, crate::recording::assets::dimensions("image/webp", &wide)), (200, Some((4000, 3000))));
        let asked = shrinks.0.lock().clone();
        assert_eq!(asked, [(2_500_000, 0.32, 1281), (2_000_000, 1.0, 4001), (3_000_000, 0.2, 601)], "the bomb never sent to be decoded");
        // Still past 1 MiB shrunk, and a bomb by its header: not kept, and their routes say why.
        let (status, _, why) = picture(2).await;
        assert_eq!(status, 404);
        assert!(String::from_utf8_lossy(&why).contains("still past 1 MiB"), "{}", String::from_utf8_lossy(&why));
        let (status, _, why) = picture(3).await;
        assert_eq!(status, 404);
        assert!(String::from_utf8_lossy(&why).contains("20000×20000 pixels"), "{}", String::from_utf8_lossy(&why));
    }

    /// A page's font from another site past the recorder's `data:` budget (or one the visitor's
    /// browser couldn't read) is listed by its `https:` URL and fetched once from that site when
    /// the recording is kept, through rolld's guarded client only (never asked for the preview's
    /// own host's font), kept only when its bytes are a font, and served to whoever reads the note;
    /// one whose site answers something else isn't kept, and its route says why.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_sites_font_past_the_recorders_budget_is_fetched_from_its_site_when_kept() {
        let Pair { _dir, store, app, engine, id, rt, .. } = pair();
        let _ = store.sealer.set(Arc::new(Hex));
        struct Sites(parking_lot::Mutex<Vec<String>>);
        impl roll_oidc::Fetch for Sites {
            fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
                self.0.lock().push(format!("{url} {limit}"));
                match url {
                    "https://fonts.example/far.woff2" => Ok(woff2(200 << 10)),
                    "https://fonts.example/page.woff2" => Ok(b"<html>not a font</html>".to_vec()),
                    _ => Err("refused".into()),
                }
            }
        }
        let sites = Arc::new(Sites(parking_lot::Mutex::new(Vec::new())));
        let _ = engine.outside.set(sites.clone());
        let host = "web-pr1-shop.preview.test";
        let own = format!("http://{host}");
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        rt.pretend_running(&id, "web", upstream.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let body = woff2(4 << 10);
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: font/woff2\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        let send = |req: Request<axum::body::Body>| {
            let app = app.clone();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let (status, kind) = (r.status().as_u16(), r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string());
                (status, kind, axum::body::to_bytes(r.into_body(), 4 << 20).await.unwrap().to_vec())
            }
        };
        let as_ada = |mut req: Request<axum::body::Body>| {
            req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            req
        };
        let faces = format!(
            "@font-face{{font-family:Own;src:url(\"{own}/own.woff2\")}}@font-face{{font-family:Far;src:url(\"https://fonts.example/far.woff2\") format(\"woff2\")}}\
             @font-face{{font-family:Page;src:url(\"https://fonts.example/page.woff2\")}}@font-face{{font-family:Plain;src:url(\"http://fonts.example/plain.woff2\")}}"
        );
        let recording = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "head" }, { "i": 3, "p": 2, "n": "style" }, { "i": 4, "p": 3, "x": faces },
            ] },
        ] });
        let cookie = format!("roll_access_{id}={}; roll_own_{id}=aaaaaaaaaaaaaaaaaaaaaaaa", store.access(&id).unwrap().unwrap().token);
        let (status, _, body) = send(Request::post(crate::runtime::RECORDING_PATH).header(header::HOST, host).header(header::ORIGIN, &own).header(header::COOKIE, cookie).body(axum::body::Body::from(recording.to_string())).unwrap()).await;
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let token = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["recording"].as_str().unwrap().to_string();
        for _ in 0..100 {
            if store.replay_asset_skip(&id, &token, "f2").unwrap().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(store.claim_recording(&id, &token, "team", "rev_1").unwrap());
        let (_, _, got) = send(as_ada(Request::get(format!("/v1/previews/{id}/notes/rev_1/recording")).body(axum::body::Body::empty()).unwrap())).await;
        let got: serde_json::Value = serde_json::from_slice(&got).unwrap();
        // Another site's by `https:` only (an `http:` one is left out, `none`).
        assert_eq!(got["recording"]["fonts"], serde_json::json!([format!("{own}/own.woff2"), "https://fonts.example/far.woff2", "https://fonts.example/page.woff2"]), "{got}");
        // Asked of its site once each, within a font's cap; the preview's own font never.
        assert_eq!(*sites.0.lock(), ["https://fonts.example/far.woff2 393216", "https://fonts.example/page.woff2 393216"]);
        let font = |n: usize| send(as_ada(Request::get(format!("/v1/previews/{id}/notes/rev_1/recording/fonts/{n}")).body(axum::body::Body::empty()).unwrap()));
        assert_eq!(font(1).await, (200, "font/woff2".to_string(), woff2(200 << 10)));
        let (status, _, why) = font(2).await;
        assert_eq!(status, 404);
        assert!(String::from_utf8_lossy(&why).contains("isn't a WOFF2, WOFF, TrueType or OpenType font"), "{}", String::from_utf8_lossy(&why));
        // Never read live from another site: what it kept is what it serves.
        assert_eq!(sites.0.lock().len(), 2);
    }

    /// A private preview's recording kept with the pictures or fonts its snapshot (`nodes`, under
    /// `<body>`) shows, as its page sends it: its token.
    async fn keep_recording(app: &axum::Router, store: &Store, id: &str, nodes: serde_json::Value) -> String {
        let host = "web-pr1-shop.preview.test";
        let cookie = format!("roll_access_{id}={}; roll_own_{id}=aaaaaaaaaaaaaaaaaaaaaaaa", store.access(id).unwrap().unwrap().token);
        let recording = serde_json::json!({ "v": 1, "path": "/", "at": 1000, "events": [{ "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": nodes }] });
        let req = Request::post(crate::runtime::RECORDING_PATH).header(header::HOST, host).header(header::ORIGIN, format!("http://{host}")).header(header::COOKIE, cookie).body(axum::body::Body::from(recording.to_string())).unwrap();
        let r = app.clone().oneshot(req).await.unwrap();
        assert_eq!(r.status().as_u16(), 201);
        let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["recording"].as_str().unwrap().to_string()
    }

    /// Waits until each recording keeps what it shows at `slot`.
    async fn kept_at(store: &Store, id: &str, tokens: &[String], slot: &str) {
        for _ in 0..200 {
            if tokens.iter().all(|t| store.replay_asset(id, t, slot).unwrap().is_some()) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("not kept at {slot}");
    }

    /// The sandbox, slow: how many shrinks run at once now and at most, and the bytes of each
    /// photo it was asked to shrink.
    #[derive(Default)]
    struct SlowShrinks {
        now: std::sync::atomic::AtomicUsize,
        most: std::sync::atomic::AtomicUsize,
        asked: parking_lot::Mutex<Vec<usize>>,
    }

    #[async_trait::async_trait]
    impl crate::ports::Shrinker for SlowShrinks {
        async fn shrink(&self, photos: Vec<crate::recording::assets::Shrink>) -> anyhow::Result<Vec<Result<Vec<u8>, String>>> {
            let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            self.now.fetch_sub(1, Ordering::SeqCst);
            self.asked.lock().extend(photos.iter().map(|p| p.bytes.len()));
            Ok(photos.iter().map(|_| Ok(webp_of(1280, 960))).collect())
        }
    }

    /// However many recordings send photos past 1 MiB, the node shrinks at most two at once (each
    /// is a sandbox of 1 GiB), and a photo it shrank for a preview is never shrunk again there: a
    /// later recording showing it keeps what the first shrinking made.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_nodes_photo_shrinks_are_bounded_at_once_and_a_photo_is_shrunk_once_a_preview() {
        let Pair { _dir, store, engine, app, id, rt, .. } = pair();
        let _ = store.sealer.set(Arc::new(Hex));
        let shrinks = Arc::new(SlowShrinks::default());
        let _ = engine.shrinker.set(shrinks.clone());
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        rt.pretend_running(&id, "web", upstream.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let path = String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap_or("").to_string();
                    // `/p<n>.jpg`: a photo of its own bytes.
                    let n: usize = path.trim_start_matches("/p").trim_end_matches(".jpg").parse().unwrap_or(0);
                    let body = jpeg(4000, 3000, 2_000_000 + n);
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        let photo = |n: usize| serde_json::json!([{ "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" }, { "i": 3, "p": 2, "n": "img", "a": { "src": format!("/p{n}.jpg"), "data-roll-box": "640x480" } }]);
        // Four recordings at once, each with a photo of its own.
        let mut tokens = Vec::new();
        for n in 0..4 {
            tokens.push(keep_recording(&app, &store, &id, photo(n)).await);
        }
        kept_at(&store, &id, &tokens, "p0").await;
        assert!(shrinks.most.load(Ordering::SeqCst) <= 2, "{} shrinks at once", shrinks.most.load(Ordering::SeqCst));
        // A fifth showing the first's photo again keeps what its shrinking made.
        let again = keep_recording(&app, &store, &id, photo(0)).await;
        kept_at(&store, &id, std::slice::from_ref(&again), "p0").await;
        let asked = shrinks.asked.lock().clone();
        assert_eq!(asked.len(), 4, "{asked:?}");
        assert_eq!(store.replay_asset(&id, &again, "p0").unwrap(), store.replay_asset(&id, &tokens[0], "p0").unwrap());
    }

    /// Another site's font server, slow: how many fetches run at once now and at most, and each
    /// URL asked (`…/f<n>.woff2`: a font of its own bytes).
    #[derive(Default)]
    struct SlowSites {
        now: std::sync::atomic::AtomicUsize,
        most: std::sync::atomic::AtomicUsize,
        asked: parking_lot::Mutex<Vec<String>>,
    }

    impl roll_oidc::Fetch for SlowSites {
        fn get(&self, url: &str, _limit: usize) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
            let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(200));
            self.now.fetch_sub(1, Ordering::SeqCst);
            self.asked.lock().push(url.to_string());
            let n: usize = url.trim_start_matches("https://fonts.example/f").trim_end_matches(".woff2").parse().unwrap_or(0);
            Ok(woff2((8 + n) << 10))
        }
    }

    /// However many recordings name other sites' fonts, the node fetches at most four at once
    /// (each holds one of its blocking threads until the site answers or rolld's client gives up),
    /// and a font URL it fetched for a preview is never fetched again there: a later recording
    /// naming it keeps what the first fetch kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_nodes_fetches_of_other_sites_fonts_are_bounded_at_once_and_a_url_is_fetched_once_a_preview() {
        let Pair { _dir, store, engine, app, id, .. } = pair();
        let _ = store.sealer.set(Arc::new(Hex));
        let sites = Arc::new(SlowSites::default());
        let _ = engine.outside.set(sites.clone());
        let fonts = |of: &[usize]| {
            let faces: String = of.iter().map(|n| format!("@font-face{{font-family:F{n};src:url(\"https://fonts.example/f{n}.woff2\")}}")).collect();
            serde_json::json!([{ "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "head" }, { "i": 3, "p": 2, "n": "style" }, { "i": 4, "p": 3, "x": faces }])
        };
        // Three recordings at once, each with four fonts of its own.
        let mut tokens = Vec::new();
        for r in 0..3 {
            tokens.push(keep_recording(&app, &store, &id, fonts(&[r * 4, r * 4 + 1, r * 4 + 2, r * 4 + 3])).await);
        }
        kept_at(&store, &id, &tokens, "f3").await;
        assert!(sites.most.load(Ordering::SeqCst) <= 4, "{} fetches at once", sites.most.load(Ordering::SeqCst));
        // A fourth naming the first's font again keeps what that fetch kept.
        let again = keep_recording(&app, &store, &id, fonts(&[0])).await;
        kept_at(&store, &id, std::slice::from_ref(&again), "f0").await;
        let asked = sites.asked.lock().clone();
        assert_eq!(asked.len(), 12, "{asked:?}");
        assert_eq!(store.replay_asset(&id, &again, "f0").unwrap(), store.replay_asset(&id, &tokens[0], "f0").unwrap());
    }

    /// Another site's font whose fetch failed for a reason not its own (the site down, a
    /// timeout) is fetched again by a recording once a while has passed; one whose site answered
    /// something that isn't a font is never asked again in that preview.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_font_fetch_is_tried_again_later_and_a_font_that_isnt_one_never_is() {
        let Pair { _dir, store, engine, app, id, .. } = pair();
        let _ = store.sealer.set(Arc::new(Hex));
        /// The site: down the first time it's asked for `down.woff2`, then up; `page.woff2` a page.
        #[derive(Default)]
        struct Flaky(parking_lot::Mutex<Vec<String>>);
        impl roll_oidc::Fetch for Flaky {
            fn get(&self, url: &str, _limit: usize) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
                let mut asked = self.0.lock();
                asked.push(url.to_string());
                match url {
                    "https://fonts.example/down.woff2" if asked.iter().filter(|u| *u == url).count() == 1 => Err("503 Service Unavailable".into()),
                    "https://fonts.example/down.woff2" => Ok(woff2(8 << 10)),
                    _ => Ok(b"<html>not a font</html>".to_vec()),
                }
            }
        }
        let sites = Arc::new(Flaky::default());
        let _ = engine.outside.set(sites.clone());
        let fonts = serde_json::json!([{ "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "head" }, { "i": 3, "p": 2, "n": "style" }, { "i": 4, "p": 3,
            "x": "@font-face{font-family:D;src:url(\"https://fonts.example/down.woff2\")}@font-face{font-family:P;src:url(\"https://fonts.example/page.woff2\")}" }]);
        // Waits until a recording has settled both fonts: the page's kept out, the other kept or out.
        let skipped = |token: String| {
            let (store, id) = (store.clone(), id.clone());
            async move {
                for _ in 0..200 {
                    let settled = |slot: &str| store.replay_asset_skip(&id, &token, slot).unwrap().is_some() || store.replay_asset(&id, &token, slot).unwrap().is_some();
                    if store.replay_asset_skip(&id, &token, "f1").unwrap().is_some() && settled("f0") {
                        return token;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                panic!("neither font was settled");
            }
        };
        let first = skipped(keep_recording(&app, &store, &id, fonts.clone()).await).await;
        assert!(store.replay_asset(&id, &first, "f0").unwrap().is_none(), "the site was down");
        // Soon after: neither is asked again.
        let soon = skipped(keep_recording(&app, &store, &id, fonts.clone()).await).await;
        assert!(store.replay_asset(&id, &soon, "f0").unwrap().is_none());
        assert_eq!(sites.0.lock().len(), 2, "{:?}", sites.0.lock());
        // A while later: the one that failed is fetched again and kept; the page never is.
        engine.age_failures();
        let later = skipped(keep_recording(&app, &store, &id, fonts).await).await;
        kept_at(&store, &id, std::slice::from_ref(&later), "f0").await;
        assert_eq!(*sites.0.lock(), ["https://fonts.example/down.woff2", "https://fonts.example/page.woff2", "https://fonts.example/down.woff2"]);
    }

    /// A private preview's session replay shows its page's own pictures (its host answers the
    /// player's frame nothing): roll lists the ones it shows when it keeps it, and serves each to
    /// whoever reads the note, read through roll's own way in. Only those: never one a masked
    /// region held (not even asked of the service), another host's, roll's own `/__roll/` paths,
    /// what isn't an image or is past the cap; nobody who can't read the note gets one, and a
    /// resolved note's are gone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_private_previews_replay_shows_its_own_pictures_to_its_readers() {
        let Pair { _dir, store, engine, app, id, rt, .. } = pair();
        let _ = store.sealer.set(Arc::new(Hex));
        let host = "web-pr1-shop.preview.test";
        // The service: what roll asked of it, and a picture, a page or a big file by path.
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        rt.pretend_running(&id, "web", upstream.local_addr().unwrap());
        let asked = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let seen = asked.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let path = String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap_or("").to_string();
                    seen.lock().push(path.clone());
                    let (kind, body) = match path.as_str() {
                        "/hero.png" => ("image/png", png(8)),
                        "/photo-640.webp" => ("image/webp; charset=binary", webp()),
                        "/big.png" => ("image/png", png(crate::recording::assets::PICTURE_MAX)),
                        _ => ("text/html", b"<script>steal()</script>".to_vec()),
                    };
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        let send = |req: Request<axum::body::Body>| {
            let app = app.clone();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let (status, kind) = (r.status().as_u16(), r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string());
                (status, kind, axum::body::to_bytes(r.into_body(), 4 << 20).await.unwrap().to_vec())
            }
        };
        let as_who = |mut req: Request<axum::body::Body>, who: &str| {
            req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
            req
        };
        // What the page showed: a picture by a relative URL, one picked from a `srcset` by its
        // width, one in a masked region, another host's, roll's own path, a page that isn't a
        // picture, and one past the cap (a masked region's own `style=`: `recording.rs`'s test).
        let own = format!("http://{host}");
        let recording = serde_json::json!({ "v": 1, "path": "/shop/item", "at": 1000, "events": [
            { "k": "snap", "t": 0, "w": 1280, "h": 800, "x": 0, "y": 0, "nodes": [
                { "i": 1, "p": 0, "n": "html" }, { "i": 2, "p": 1, "n": "body" },
                { "i": 3, "p": 2, "n": "img", "a": { "src": "../hero.png#top" } },
                { "i": 4, "p": 2, "n": "img", "a": { "src": "/photo-3840.webp", "srcset": "/photo-320.webp 320w, /photo-640.webp 640w, /photo-3840.webp 3840w", "data-roll-box": "600x400" } },
                { "i": 5, "p": 2, "n": "div", "a": { "data-roll-mask": "" } },
                { "i": 6, "p": 5, "n": "img", "a": { "src": "/secret.png" } },
                { "i": 8, "p": 2, "n": "img", "a": { "src": "https://cdn.example/far.png" } },
                { "i": 9, "p": 2, "n": "img", "a": { "src": "/__roll/snapshot" } },
            ] },
            { "k": "mut", "t": 500, "add": [{ "i": 10, "p": 2, "n": "img", "a": { "src": "/page" } }], "attr": [[3, "src", "/big.png"], [6, "src", "/secret-2.png"]] },
        ] });
        let token = {
            let cookie = format!("roll_access_{id}={}; roll_own_{id}=aaaaaaaaaaaaaaaaaaaaaaaa", store.access(&id).unwrap().unwrap().token);
            let (status, _, body) = send(Request::post(crate::runtime::RECORDING_PATH).header(header::HOST, host).header(header::ORIGIN, &own).header(header::COOKIE, cookie).body(axum::body::Body::from(recording.to_string())).unwrap()).await;
            assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["recording"].as_str().unwrap().to_string()
        };
        assert!(store.claim_recording(&id, &token, "team", "rev_1").unwrap());
        // The replay lists its own pictures, the masked region's and the others' not among them.
        let (status, _, body) = send(as_who(Request::get(format!("/v1/previews/{id}/notes/rev_1/recording")).body(axum::body::Body::empty()).unwrap(), "ada")).await;
        assert_eq!(status, 200);
        let got: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let listed: Vec<String> = serde_json::from_value(got["recording"]["pictures"].clone()).unwrap();
        assert_eq!(listed, [format!("{own}/hero.png"), format!("{own}/photo-640.webp"), format!("{own}/page"), format!("{own}/big.png")], "{got}");
        let picture = |n: &str, who: &str| send(as_who(Request::get(format!("/v1/previews/{id}/notes/rev_1/recording/pictures/{n}")).body(axum::body::Body::empty()).unwrap(), who));
        // Whoever reads the note gets each picture, as an image, from the private preview.
        assert_eq!(picture("0", "ada").await, (200, "image/png".to_string(), png(8)));
        assert_eq!(picture("1", "ada").await, (200, "image/webp".to_string(), webp()));
        // Never a page (a document, a script) nor what's past the cap, nor one it doesn't list.
        assert_eq!(picture("2", "ada").await.0, 404);
        assert_eq!(picture("3", "ada").await.0, 404);
        assert_eq!(picture("4", "ada").await.0, 404);
        assert_eq!(picture("-1", "ada").await.0, 404);
        // Nobody who can't read the note.
        assert_eq!(picture("0", "bob").await.0, 404);
        let asked_for = asked.lock().clone();
        assert!(asked_for.iter().all(|p| !p.contains("secret") && !p.contains("__roll") && !p.contains("3840")), "{asked_for:?}");
        // Resolved, the note keeps no replay, nor its pictures.
        engine.resolve_note(&id, "rev_1", "ada").await.unwrap();
        assert_eq!(picture("0", "ada").await.0, 404);
    }

    /// The toolbar's Review: someone in through roll (here the link's cookie) gets the page's own
    /// review against main's (its share of pixels changed, the problems main's page doesn't
    /// have, the pictures), a fork's without main's pictures; nobody without access, nor another
    /// preview's visitor, gets any of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_toolbar_shows_the_pages_own_review() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("ws.db")), Default::default()).unwrap());
        let project = ws.create("usr_ada", "shop", "", None).unwrap().id;
        let new = crate::store::New {
            project_id: project.clone(),
            key: "pr1".into(),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some("chg_1".into()),
            branch: None,
            number: Some(1),
            title: "t".into(),
            github_pr: Some(1),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let mut previews = Vec::new();
        for (key, change) in [("pr1", Some("chg_1")), ("pr2", Some("chg_2")), ("main", None)] {
            let (row, _) = store.create(&crate::store::New { key: key.into(), change_id: change.map(Into::into), branch: change.is_none().then(|| "main".into()), ..new.clone() }).unwrap();
            store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
            previews.push(row.id);
        }
        let (id, other, main) = (previews[0].clone(), previews[1].clone(), previews[2].clone());
        let rules: Settings = serde_json::from_value(serde_json::json!({ "enabled": true, "visual_review": "check", "checks": { "screenshot": true, "pages": ["/pricing"] } })).unwrap();
        store.put_settings(&project, &rules).unwrap();
        // Main's pages, and the change's: its /pricing all changed, with two images main's lacks
        // (the first one's place kept) and a field whose kept selector isn't one roll accepts.
        let png = |v: u8| {
            let mut out = Vec::new();
            image::RgbaImage::from_pixel(4, 4, image::Rgba([v, v, v, 255])).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
            out
        };
        let pricing = |v: u8, missing_alt: u32| {
            let issue = |kind: &str, count, selector: &str| crate::A11yIssue { kind: kind.into(), count, first: None, impact: None, help: None, selector: Some(selector.into()) };
            let issues = if missing_alt > 0 { vec![issue("images", missing_alt, "main > img:nth-of-type(2)"), issue("fields", 1, "input{} body")] } else { Vec::new() };
            let report = crate::PageReport { a11y: Some(crate::PageA11y { issues, lang: true, title: true, seo: None }), ..Default::default() };
            vec![crate::ports::PageShot { path: "/pricing".into(), png: png(v), errors: 0, report }]
        };
        for (preview, shade, missing) in [(&main, 0, 0), (&id, 255, 2)] {
            store.set_screenshot(preview, "cs_1", &png(0), None, None).unwrap();
            store.set_page_shots(preview, "cs_1", &pricing(shade, missing), &["/pricing".into()]).unwrap();
        }
        store.compare_with_base(&id, &main, "main", None).unwrap();
        let cfg = RuntimeConfig { domain: "preview.test".into(), dashboard: Some("https://roll.test".into()), ..Default::default() };
        let rt = Runtime::new(cfg, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store.clone());
        let engine = Engine::new(crate::engine::Config { domain: "preview.test".into(), ..Default::default() }, store.clone(), ws, Arc::new(NoCode::default()), Vec::new(), rt.clone(), Arc::new(NoSecrets), Box::new(|| false));
        rt.attach(&engine);
        let app = crate::api::router(engine.clone()).layer(axum::middleware::from_fn_with_state(rt.clone(), crate::runtime::route));
        // As someone in through `preview`'s link (its cookie), or nobody.
        let get = |host: &str, path: String, preview: Option<&str>| {
            let mut b = Request::get(path).header(header::HOST, host);
            if let Some(p) = preview {
                b = b.header(header::COOKIE, format!("roll_access_{p}={}", store.access(p).unwrap().unwrap().token));
            }
            let req = b.body(axum::body::Body::empty()).unwrap();
            let app = app.clone();
            async move {
                let r = app.oneshot(req).await.unwrap();
                let status = r.status().as_u16();
                (status, axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap().to_vec())
            }
        };
        let (host, elsewhere) = ("web-pr1-shop.preview.test", "web-pr2-shop.preview.test");
        let review = |host: &str, path: &str, who: Option<&str>| {
            let asked = get(host, format!("/__roll/review.json?path={}", super::encode(path)), who);
            async move {
                let (status, body) = asked.await;
                (status, serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default())
            }
        };
        let (id_s, other_s) = (id.as_str(), other.as_str());
        // In through roll: /pricing changed whole, with the three problems main's page doesn't have.
        let (status, r) = review(host, "/pricing", Some(id_s)).await;
        assert_eq!(status, 200, "{r}");
        let page = &r["pages"][0];
        assert_eq!((r["pages"].as_array().map(Vec::len), page["page"].as_str(), page["percent"].as_f64(), page["added"]["a11y"].as_u64()), (Some(1), Some("/pricing"), Some(100.0), Some(3)), "{r}");
        // Where the first image is, for the panel to outline; the field's selector isn't answered.
        let kinds = &page["problems"]["a11y"];
        assert_eq!((kinds[0]["kind"].as_str(), kinds[0]["selector"].as_str(), kinds[1]["kind"].as_str(), &kinds[1]["selector"]), (Some("images"), Some("main > img:nth-of-type(2)"), Some("fields"), &serde_json::Value::Null), "{r}");
        let before = page["pictures"]["before"].as_str().unwrap().to_string();
        let (status, picture) = get(host, before.clone(), Some(id_s)).await;
        assert!(status == 200 && picture.starts_with(b"\x89PNG"), "main's picture: {status}");
        // The first page is the same as main's; a path that's none of its pages has nothing.
        let (_, r) = review(host, "/", Some(id_s)).await;
        assert_eq!((r["pages"][0]["page"].as_str(), r["pages"][0]["percent"].as_f64()), (Some(""), Some(0.0)), "{r}");
        assert_eq!(review(host, "/elsewhere", Some(id_s)).await.1["pages"], serde_json::json!([]));
        // A fork's page script reads what the panel does: never main's pictures.
        store.update(&id, |r| r.trusted = false).unwrap();
        assert!(review(host, "/pricing", Some(id_s)).await.1["pages"][0]["pictures"]["before"].is_null());
        assert_eq!(get(host, before.clone(), Some(id_s)).await.0, 404);
        // Nobody without access; another preview's link doesn't open this one's, and its own
        // visitor gets its own page (nothing compared), never this one's.
        assert_eq!(review(host, "/pricing", None).await.0, 401);
        assert_eq!(review(host, "/pricing", Some(other_s)).await.0, 401);
        let (status, r) = review(elsewhere, "/pricing", Some(other_s)).await;
        assert_eq!((status, r["pages"].clone()), (200, serde_json::json!([])), "{r}");
        assert_eq!(get(elsewhere, before, Some(other_s)).await.0, 404);
    }

    /// GitHub's issuer, served by a local JWKS server: what the guarded client would fetch, and
    /// how often.
    struct LocalIssuer {
        addr: std::net::SocketAddr,
        fetched: std::sync::Mutex<Vec<String>>,
    }

    impl roll_oidc::Fetch for LocalIssuer {
        fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
            use std::io::{Read, Write};
            self.fetched.lock().unwrap().push(url.to_string());
            let path = url.strip_prefix(crate::settings::GITHUB_ACTIONS).ok_or_else(|| format!("{url} isn't an issuer this test serves"))?;
            let mut s = std::net::TcpStream::connect(self.addr)?;
            s.write_all(format!("GET {path} HTTP/1.0\r\n\r\n").as_bytes())?;
            let mut out = Vec::new();
            s.take(limit as u64 + 4096).read_to_end(&mut out)?;
            let at = out.windows(4).position(|w| w == b"\r\n\r\n").ok_or("no answer")?;
            Ok(out.split_off(at + 4))
        }
    }

    /// CI opens a private preview with its own OIDC token (`bypass_issuers`): a token from the
    /// configured issuer for the preview's own repo (the rule names none: the repo's connected
    /// GitHub mirror, by GitHub's ids for it) gets in, and the app never sees it; one for another
    /// repo, for another repository under the same name, from another issuer, signed by another
    /// key, expired, with the mirror disconnected or its ids unknown, or on a fork's preview, gets
    /// the gate's 401 (the last two say why in the preview's activity, once each). The issuer's
    /// keys are fetched once (cached), the token checked every time; a rule open to
    /// every repo of GitHub's isn't taken.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ci_opens_a_private_preview_with_its_oidc_token() {
        use base64::Engine as _;
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
        let gh = crate::settings::GITHUB_ACTIONS;
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let key = || {
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap()
        };
        let (github_key, other_key) = (key(), key());
        let point = github_key.public_key().as_ref().to_vec();
        let jwks = serde_json::json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "gh", "use": "sig", "x": b64(&point[1..33]), "y": b64(&point[33..]) }] }).to_string();
        let discovery = serde_json::json!({ "issuer": gh, "jwks_uri": format!("{gh}/.well-known/jwks") }).to_string();
        // The local JWKS server.
        let served = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = Arc::new(LocalIssuer { addr: served.local_addr().unwrap(), fetched: Default::default() });
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for mut s in served.incoming().flatten() {
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = match head.split_whitespace().nth(1) {
                    Some("/.well-known/openid-configuration") => &discovery,
                    Some("/.well-known/jwks") => &jwks,
                    _ => "{}",
                };
                let _ = s.write_all(format!("HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        // GitHub's: the repository's and its owner's ids as strings.
        let token_of = |signer: &EcdsaKeyPair, iss: &str, sub: &str, repository_id: &str, exp: i64| {
            let head = b64(serde_json::json!({ "alg": "ES256", "kid": "gh", "typ": "JWT" }).to_string().as_bytes());
            let claims = serde_json::json!({ "iss": iss, "aud": "roll-previews", "sub": sub, "repository": "acme/web", "repository_id": repository_id, "repository_owner_id": "7", "iat": now - 10, "nbf": now - 10, "exp": exp });
            let signed = format!("{head}.{}", b64(claims.to_string().as_bytes()));
            let sig = signer.sign(&rng, signed.as_bytes()).unwrap();
            format!("{signed}.{}", b64(sig.as_ref()))
        };
        let token = |signer: &EcdsaKeyPair, iss: &str, sub: &str, exp: i64| token_of(signer, iss, sub, "42", exp);

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("ws.db")), Default::default()).unwrap());
        let project = ws.create("usr_ada", "shop", "", None).unwrap().id;
        let (row, _) = store
            .create(&crate::store::New {
                project_id: project.clone(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted: true,
                state: crate::State::Ready,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        // GitHub's issuer, with no subject: the preview's own repo's jobs. One open to every
        // repo of GitHub's isn't a rule roll takes.
        let rule = |subject: Option<&str>| crate::settings::BypassIssuer { issuer: gh.into(), audience: "roll-previews".into(), subject: subject.map(String::from), claims: Default::default() };
        assert!(Settings { bypass_issuers: vec![rule(Some("repo:*"))], ..Default::default() }.check().is_err());
        store.put_settings(&project, &Settings { bypass_issuers: vec![rule(None)], ..Default::default() }).unwrap();
        let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), ..Default::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store.clone());
        // acme/web mirrors GitHub's acme/web, repository 42 of owner 7.
        let code = NoCode::default();
        let mirror = code.github.clone();
        let linked = |ids: Option<(u64, u64)>| Some(crate::ports::GithubRepo { full_name: "acme/web".into(), ids });
        *mirror.lock() = linked(Some((42, 7)));
        let engine = Engine::new(crate::engine::Config { domain: "preview.test".into(), ..Default::default() }, store.clone(), ws, Arc::new(code), Vec::new(), rt.clone(), Arc::new(NoSecrets), Box::new(|| false));
        rt.attach(&engine);
        rt.set_oidc_fetch(issuer.clone());
        // The app: says whether it saw CI's token.
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        rt.pretend_running(&row.id, "web", upstream.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let saw = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase().contains(crate::runtime::OIDC_HEADER);
                    let body = format!("service saw the token: {saw}");
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                });
            }
        });
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(rt.clone(), crate::runtime::route));
        let open = |token: String| {
            let app = app.clone();
            async move {
                let req = Request::get("/hello").header(header::HOST, "web-pr1-shop.preview.test").header(crate::runtime::OIDC_HEADER, token).body(axum::body::Body::empty()).unwrap();
                let r = app.oneshot(req).await.unwrap();
                let status = r.status().as_u16();
                (status, String::from_utf8_lossy(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).to_string())
            }
        };
        let ours = "repo:acme/web:environment:preview/pr-1";
        assert_eq!(open(token(&github_key, gh, ours, now + 300)).await, (200, "service saw the token: false".to_string()));
        assert_eq!(open(token(&github_key, gh, ours, now + 300)).await.0, 200, "again: the keys are cached, the token checked");
        assert_eq!(open(token(&github_key, gh, "repo:acme/webshop:ref:refs/heads/main", now + 300)).await.0, 401, "another repo");
        // GitHub's ids pin the default subject: a repository that took acme/web's name after a
        // rename is another one.
        assert_eq!(open(token_of(&github_key, gh, ours, "43", now + 300)).await.0, 401, "the same name, another repository");
        assert_eq!(open(token(&other_key, "https://gitlab.com", "project_path:acme/web:ref_type:branch:ref:main", now + 300)).await.0, 401, "another issuer");
        assert_eq!(open(token(&other_key, gh, ours, now + 300)).await.0, 401, "another key");
        assert_eq!(open(token(&github_key, gh, ours, now - 120)).await.0, 401, "expired");
        assert_eq!(issuer.fetched.lock().unwrap().iter().filter(|u| u.ends_with("openid-configuration")).count(), 1, "{:?}", issuer.fetched.lock().unwrap());
        // A disconnected mirror names nobody, and one whose ids roll doesn't know opens to none,
        // each saying why in the preview's activity, once.
        *mirror.lock() = None;
        assert_eq!(open(token(&github_key, gh, ours, now + 300)).await.0, 401, "a disconnected mirror");
        *mirror.lock() = linked(None);
        assert_eq!(open(token(&github_key, gh, ours, now + 300)).await.0, 401, "a mirror with no ids");
        assert_eq!(open(token(&github_key, gh, ours, now + 300)).await.0, 401, "a mirror with no ids, again");
        let said: Vec<String> = store.activity(&row.id).unwrap().into_iter().map(|a| a.message).filter(|m| m.starts_with("CI's OIDC token")).collect();
        assert_eq!(said, [crate::settings::OIDC_NO_IDS, crate::settings::OIDC_NO_MIRROR]);
        *mirror.lock() = linked(Some((42, 7)));
        assert_eq!(open(token(&github_key, gh, ours, now + 300)).await.0, 200, "the ids known again");
        // roll apps' gate checks a rule as written: it's sent with the same ids as exact claims,
        // or not at all, and a default rule leaves room for them among roll-oidc's claims.
        let sent = rule(None).resolved(linked(Some((42, 7))).as_ref()).unwrap();
        assert_eq!((sent.subject.as_deref(), sent.claims.get("/repository_id").map(String::as_str), sent.claims.get("/repository_owner_id").map(String::as_str)), (Some("repo:acme/web:*"), Some("42"), Some("7")));
        assert!(rule(None).resolved(linked(None).as_ref()).is_none() && rule(None).resolved(None).is_none());
        let crowded = crate::settings::BypassIssuer { claims: (0..roll_oidc::MAX_CLAIMS - 1).map(|i| (format!("c{i}"), "x".to_string())).collect(), ..rule(None) };
        assert!(Settings { bypass_issuers: vec![crowded], ..Default::default() }.check().is_err(), "no room for the ids");
        // A fork's preview never opens to it, as it never does to the bypass secret.
        store.update(&row.id, |r| r.trusted = false).unwrap();
        assert_eq!(open(token(&github_key, gh, ours, now + 300)).await.0, 401, "a fork's preview");
    }
}
