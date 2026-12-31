//! roll previews in rolld (docs/previews.md): the store, the engine, `/v1/previews`, the
//! routing of preview hosts, and one branch adapter per data product.
//!
//! The adapters talk to this node's own API over loopback with the operator token, exactly as
//! `roll` and the dashboard do. That keeps one path for every product, and it's right in a
//! cluster: each route already runs on the node that owns the resource (a Redis database's or
//! a stream's lease, storage's metadata owner), whichever node the engine runs on. roll search's
//! routes are called in process instead ([`Api::in_process`]), as roll's own work: search audits
//! them as `roll` and no cluster's IP allowlist asks them, which loopback can't prove.

use reqwest::{Method, StatusCode};

use roll_previews::ports::Brancher;
use roll_previews::Store;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod data;
mod relations;
mod subset;
mod secrets;
mod services;
pub mod fleet;

pub use data::*;
pub use secrets::{PreviewIssuer, Secrets, SecretsIntercepts, SecretsReveal};
pub use services::{RollApps, Services};

/// Which products run here (an adapter for each).
/// roll previews' keys for roll code's checks on a change's preview
/// ([`code_control::PreviewKeys`]; docs/previews.md, "Your own tests on the preview"), set once
/// previews' store is open (it opens after roll code starts). The store is every node's, so the
/// node that runs a check mints for a preview another node holds.
#[derive(Clone, Default)]
pub struct CheckKeys(Arc<std::sync::OnceLock<Arc<Store>>>);

impl CheckKeys {
    pub fn set(&self, store: Arc<Store>) {
        let _ = self.0.set(store);
    }
}

impl code_control::PreviewKeys for CheckKeys {
    fn mint(&self, preview: &str, ttl: Duration) -> anyhow::Result<Option<String>> {
        let store = self.0.get().ok_or_else(|| anyhow::anyhow!("roll previews is starting"))?;
        let until = store.now_ms().map_err(|e| anyhow::anyhow!("{e}"))? + ttl.as_millis() as i64;
        store.check_key(preview, until).map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn end(&self, key: &str) {
        if let Some(store) = self.0.get() {
            store.end_browser_key(key);
        }
    }
}

pub struct Products {
    /// This node's roll Postgres, whose superuser SQL previews runs in process ([`data::Su`]).
    pub postgres: Option<Arc<pg_control::Control>>,
    pub redis: bool,
    pub nosql: bool,
    pub storage: bool,
    pub streams: bool,
    pub queues: bool,
    pub tasks: bool,
    /// rolld's product routes (no gate), set once built: roll search's are called through them.
    pub routes: Arc<std::sync::OnceLock<axum::Router>>,
}

pub struct Running {
    pub engine: Arc<roll_previews::Engine>,
    pub runtime: Arc<roll_previews::runtime::Runtime>,
    /// On a fleet: the internal route other nodes send screenshots of roll apps' instances that
    /// run here to ([`fleet::SHOT`]).
    pub internal: Option<axum::Router>,
}

/// Who may open a team-access project's previews: an account that still signs in, through the
/// roll session that asked for the ticket (signed out, revoked or expired is a no), and is an
/// admin or owns the project now (a disabled or deleted one, or one whose project went to
/// someone else, is a no at once). A failed lookup is a no.
pub struct AccountsVisitors {
    pub accounts: Arc<roll_accounts::Accounts>,
    pub workspace: Arc<roll_workspace::Workspace>,
}

impl roll_previews::ports::Visitors for AccountsVisitors {
    fn names_of(&self, user: &str) -> anyhow::Result<roll_previews::ports::Names> {
        let u = self.accounts.user(user).map_err(|e| anyhow::anyhow!("{e}"))?;
        // GitHub is the only host roll's accounts link (Google signs in, but names no author).
        let owner = self.accounts.code_owner_id(user).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(roll_previews::ports::Names { handle: u.handle, github: u.identities.into_iter().filter(|i| i.provider == "github").map(|i| i.login).collect(), owner })
    }

    fn may_open(&self, user: &str, session: &str, project: &str) -> bool {
        self.accounts.session_live(user, session).unwrap_or(false) && self.maker_reaches(user, project).unwrap_or(false)
    }

    fn account(&self, handle: &str) -> anyhow::Result<Option<String>> {
        Ok(self.accounts.user_by_handle(handle)?)
    }

    fn account_of_github(&self, login: &str) -> anyhow::Result<Option<String>> {
        Ok(self.accounts.user_by_github_login(login)?)
    }

    fn project_name(&self, project: &str) -> Option<String> {
        self.workspace.get(roll_workspace::Scope::All, project).ok().map(|p| p.name)
    }

    /// To the person's own address (roll's accounts), while their own role in the project opens
    /// its previews, with their one-click unsubscribe link (RFC 8058) in the headers.
    fn mail(&self, user: &str, project: &str, subject: &str, text: &str, unsubscribe: Option<&str>) -> anyhow::Result<bool> {
        if !self.accounts.mail_available() || !self.on_the_project(user, project) {
            return Ok(false);
        }
        let list = unsubscribe.map(|url| format!("<{url}>"));
        let mut headers: Vec<(&str, &str)> = list.iter().map(|l| ("List-Unsubscribe", l.as_str())).collect();
        // One click only over HTTPS (Gmail's and Yahoo's rule): an `http://` link (no
        // `code_public_url`) stays a link to the page that asks.
        if unsubscribe.is_some_and(|url| url.starts_with("https://")) {
            headers.push(("List-Unsubscribe-Post", "List-Unsubscribe=One-Click"));
        }
        tokio::runtime::Handle::current().block_on(self.accounts.mail_user_with(user, subject, text, &headers))?;
        Ok(true)
    }

    fn mentionable(&self, handle: &str, project: &str) -> bool {
        self.accounts.user_by_handle(handle).ok().flatten().is_some_and(|user| self.on_the_project(&user, project))
    }

    fn opens(&self, user: &str, project: &str) -> bool {
        self.on_the_project(user, project)
    }

    /// Whose visit wakes a preview asleep for a spent budget: an account that still signs in whose
    /// own roles write the project's previews, as `POST …/wake` asks of a person.
    fn writes(&self, user: &str, project: &str) -> bool {
        match (self.accounts.user(user), self.workspace.memberships_of(user)) {
            (Ok(u), Ok(m)) => !u.disabled && writes_previews(&m, project),
            _ => false,
        }
    }

    /// Who is mailed when a spent budget puts the project's previews to sleep: its owners and
    /// admins, by their own roles or a group's.
    fn managers(&self, project: &str) -> Vec<String> {
        use roll_auth::roles::Role;
        let mut users: Vec<String> = self.workspace.roles_in(project).unwrap_or_default().into_iter().filter(|(_, role)| matches!(role, Role::Owner | Role::Admin)).map(|(user, _)| user).collect();
        users.sort();
        users.dedup();
        users
    }

    /// A share link's maker: an account that still signs in (not disabled or deleted) and is an
    /// admin or still has a role that reveals the project's previews. Only a deleted account or
    /// what was read says no; a lookup that failed is an error.
    fn maker_reaches(&self, user: &str, project: &str) -> anyhow::Result<bool> {
        let u = match self.accounts.user(user) {
            Ok(u) => u,
            Err(roll_accounts::Error::NotFound(_)) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        Ok(!u.disabled && (u.admin || opens_team_previews(&self.workspace.memberships_of(user)?, project)))
    }
}

impl AccountsVisitors {
    /// Whether `user` is on `project` for a note's mail and mentions ([`member_opens`]). A failed
    /// lookup is a no.
    fn on_the_project(&self, user: &str, project: &str) -> bool {
        match (self.accounts.user(user), self.workspace.memberships_of(user)) {
            (Ok(u), Ok(m)) => member_opens(&u, &m, project),
            _ => false,
        }
    }
}

/// Whom a note's mail and `@mentions` reach on `project`: an account that still signs in whose own
/// memberships open the project's previews ([`opens_team_previews`]). Being roll's admin isn't a
/// role in the project: a tenant's note never mails roll's own admins, nor learns who they are
/// from its `note` event's `mentions`.
fn member_opens(u: &roll_accounts::User, memberships: &[roll_auth::roles::Membership], project: &str) -> bool {
    !u.disabled && opens_team_previews(memberships, project)
}

/// Whether a person's roles (docs/members.md) let them open a team-access preview of `project`:
/// its running app is what a share link gives, and minting one is `reveal` on the preview, so it's
/// what the catalogue asks for that (a developer whose environments take in `preview`, an admin or
/// owner; never a viewer, who sees no values).
fn opens_team_previews(memberships: &[roll_auth::roles::Membership], project: &str) -> bool {
    use roll_auth::scope::{Action, Outcome, Resource, Target};
    let preview = Resource { project: Some(project.into()), environment: Some("preview".into()), protected: Some(false), ..Resource::new("previews", "") };
    roll_auth::roles::session_scope(memberships).outcome(&Target::One(preview), Action::Reveal) == Outcome::Allow
}

/// Whether a person's roles let them write `project`'s previews (what the catalogue asks for a
/// preview's wake): a developer whose environments take in `preview`, an admin or an owner.
fn writes_previews(memberships: &[roll_auth::roles::Membership], project: &str) -> bool {
    use roll_auth::scope::{Action, Outcome, Resource, Target};
    let preview = Resource { project: Some(project.into()), environment: Some("preview".into()), protected: Some(false), ..Resource::new("previews", "") };
    roll_auth::roles::session_scope(memberships).outcome(&Target::One(preview), Action::Write) == Outcome::Allow
}

#[cfg(test)]
mod team_access_tests {
    use roll_auth::roles::{Membership, Role};

    #[test]
    fn a_role_that_reveals_a_preview_opens_its_team_access() {
        let m = |role, environments: Option<&[&str]>| vec![Membership { project: "prj_a".into(), role, environments: environments.map(|e| e.iter().map(|x| x.to_string()).collect()) }];
        let opens = |ms: Vec<Membership>| super::opens_team_previews(&ms, "prj_a");
        assert!(!opens(m(Role::Viewer, None)), "a viewer sees no values");
        assert!(opens(m(Role::Developer, None)), "a developer's default takes in what isn't protected");
        assert!(!opens(m(Role::Developer, Some(&["staging"]))), "named environments without preview");
        assert!(opens(m(Role::Developer, Some(&["preview"]))));
        assert!(opens(m(Role::Admin, None)) && opens(m(Role::Owner, None)));
        assert!(!super::opens_team_previews(&m(Role::Owner, None), "prj_b"), "another project");
        // Whose visit wakes a preview asleep for a spent budget: who can write it.
        let writes = |ms: Vec<Membership>| super::writes_previews(&ms, "prj_a");
        assert!(!writes(m(Role::Viewer, None)) && writes(m(Role::Developer, None)) && writes(m(Role::Admin, None)) && !super::writes_previews(&m(Role::Owner, None), "prj_b"));
    }

    /// Whether somebody who made a share link may still open the project: no only where roll's
    /// accounts or the project's members say so (no such account, a disabled one, no role), since
    /// a no ends the link for good. What couldn't be read, either of them, is an error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_makers_lookup_that_failed_isnt_a_no() {
        use roll_previews::ports::Visitors;
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str| code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join(format!("{name}.db"))), name).unwrap();
        let config = roll_accounts::Config {
            api_url: "http://api.example.com".into(),
            web_url: "http://roll.example.com".into(),
            mail: roll_accounts::MailConfig::Off,
            github: None,
            google: None,
            secret_key: None,
            open: false,
            sso_allow_private: false,
        };
        let db = open("accounts");
        let accounts = std::sync::Arc::new(roll_accounts::Accounts::new(db.clone(), config, None).await.unwrap());
        let (_, invite, _) = accounts.invite("operator", "dev@example.com", false, None).unwrap();
        let mail = accounts.email_start("chal-test", "dev@example.com", Some(&invite), None, None).unwrap().unwrap();
        let (user, _) = accounts.email_verify("chal-test", mail.subject.split(' ').next().unwrap()).unwrap();
        let members = open("workspace");
        let workspace = std::sync::Arc::new(roll_workspace::Workspace::new(members.clone()).unwrap());
        let project = workspace.create(&user, "shop", "", None).unwrap().id;
        let who = super::AccountsVisitors { accounts: accounts.clone(), workspace };
        assert!(who.maker_reaches(&user, &project).unwrap());
        assert!(!who.maker_reaches(&user, "prj_elsewhere").unwrap() && !who.maker_reaches("usr_gone", &project).unwrap());
        accounts.update_user(&user, None, Some(true)).unwrap();
        assert!(!who.maker_reaches(&user, &project).unwrap(), "a disabled account");
        accounts.update_user(&user, None, Some(false)).unwrap();
        // The members' tables away, then the accounts': neither is an answer about them.
        let rename = |db: &code_sql::Db, from: &str, to: &str| db.write::<_, code_sql::Error>(|c| c.execute(&format!("ALTER TABLE {from} RENAME TO {to}"), ())).unwrap();
        rename(&members, "members", "members_away");
        assert!(who.maker_reaches(&user, &project).is_err());
        rename(&members, "members_away", "members");
        assert!(who.maker_reaches(&user, &project).unwrap());
        rename(&db, "users", "users_away");
        assert!(who.maker_reaches(&user, &project).is_err() && !who.may_open(&user, "ses_1", &project));
    }

    /// A tenant's `@ops-alice` reaches nobody who isn't the project's: roll's admin with no role in
    /// it is neither mentioned nor mailed, while a member is, until their account is disabled.
    #[test]
    fn an_admin_who_isnt_a_member_isnt_mentionable() {
        let user = |admin, disabled| roll_accounts::User {
            id: "usr_a".into(),
            email: "a@example.com".into(),
            handle: "ops-alice".into(),
            name: "Alice".into(),
            admin,
            disabled,
            created_at: 0,
            last_active_at: None,
            totp: false,
            passkeys: 0,
            identities: Vec::new(),
        };
        let developer = [Membership { project: "prj_a".into(), role: Role::Developer, environments: None }];
        assert!(!super::member_opens(&user(true, false), &[], "prj_a"), "roll's admin, no role in the project");
        assert!(super::member_opens(&user(false, false), &developer, "prj_a"));
        assert!(!super::member_opens(&user(false, true), &developer, "prj_a"), "a disabled account");
    }
}

#[cfg(test)]
mod page_fetch_tests {
    use axum::http::{StatusCode, header::LOCATION};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    /// Another site's font a preview's replay shows is fetched by rolld's guarded client only:
    /// never from an address written out as a private one (it never reaches the resolver), nor
    /// over `http:`, and never following a redirect (even where private addresses are allowed:
    /// the webhooks' local-development hook); a font answered whole is fetched, for roll to check.
    #[tokio::test(flavor = "multi_thread")]
    async fn another_sites_font_is_fetched_only_from_a_public_address_without_redirects() {
        let hits = Arc::new(AtomicUsize::new(0));
        let font = [b"wOF2\0\x01\0\0".as_slice(), &64u32.to_be_bytes(), &[0; 52]].concat();
        let (h, f) = (hits.clone(), font.clone());
        let app = axum::Router::new()
            .route(
                "/f.woff2",
                axum::routing::get(move || {
                    h.fetch_add(1, SeqCst);
                    let f = f.clone();
                    async move { f }
                }),
            )
            .route("/moved", axum::routing::get(|| async { (StatusCode::FOUND, [(LOCATION, "/f.woff2")]) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let get = |allow_private: bool, url: String| tokio::task::spawn_blocking(move || crate::secrets::page_fetch(allow_private).get(&url, 384 << 10).map_err(|e| e.to_string()));
        for url in [format!("https://127.0.0.1:{port}/f.woff2"), format!("https://localhost:{port}/f.woff2"), format!("https://[::1]:{port}/f.woff2"), format!("http://127.0.0.1:{port}/f.woff2")] {
            let e = get(false, url.clone()).await.unwrap().unwrap_err();
            assert!(e.contains("private address") || e.contains("public https://"), "{url}: {e}");
        }
        assert_eq!(hits.load(SeqCst), 0, "nothing reached");
        let e = get(true, format!("http://127.0.0.1:{port}/moved")).await.unwrap().unwrap_err();
        assert!(e.contains("302"), "{e}");
        assert_eq!(hits.load(SeqCst), 0, "the redirect not followed");
        let got = get(true, format!("http://127.0.0.1:{port}/f.woff2")).await.unwrap().unwrap();
        assert_eq!(roll_previews::recording::assets::outside_font(&got), Some("font/woff2"));
    }
}

/// Open the store and start the engine: branches through this node's API, services as
/// containers through roll code's isolation (Docker or Fargate), roll code's changes as the
/// source, and roll code's preview backend in front of its own single-container previews.
/// `ROLL_PREVIEWS_INTERCEPT_ALLOW_PRIVATE=<root.pem>`: intercepted connections may dial private
/// addresses and trust that root too. Local development only; said loudly when on.
fn intercept_private() -> Option<std::path::PathBuf> {
    let root = std::env::var("ROLL_PREVIEWS_INTERCEPT_ALLOW_PRIVATE").ok().filter(|v| !v.trim().is_empty())?;
    tracing::warn!(root = %root, "ROLL_PREVIEWS_INTERCEPT_ALLOW_PRIVATE is set: previews' intercepted connections may reach private addresses and trust this root (local development only)");
    Some(std::path::PathBuf::from(root))
}

pub fn start(
    args: &crate::Args,
    home: &Path,
    code: &crate::CodeNode,
    workspace: Arc<roll_workspace::Workspace>,
    cluster: Arc<roll_cluster::Cluster>,
    on: Products,
    apps: Option<Arc<apps_control::Apps>>,
) -> anyhow::Result<Running> {
    let store = open_store(args, home)?;
    // What previews keep sealed at rest with the deployment key, as roll's reviewer keys are
    // (and resealed after a rotation, `roll_previews::store::Resealed`); without one, a
    // preview's own variables are kept as written.
    if let Some(keys) = args.deployment_key() {
        match code_review::secret::Sealer::with_keys(keys) {
            Ok(s) => {
                store.set_sealer(Arc::new(s))?;
            }
            Err(e) => tracing::warn!(error = %e, "previews: a preview's own variables aren't sealed"),
        }
    }
    let api = Api::new(args.api).in_process(on.routes.clone());
    let mut branchers: Vec<Arc<dyn Brancher>> = Vec::new();
    if let Some(control) = &on.postgres {
        branchers.push(Arc::new(Postgres(api.clone(), data::Su::Internal(control.clone()))));
    }
    if on.redis {
        branchers.push(Arc::new(Redis(api.clone())));
    }
    if on.nosql {
        branchers.push(Arc::new(Nosql(api.clone())));
    }
    if on.storage {
        branchers.push(Arc::new(Bucket(api.clone())));
    }
    if on.streams {
        branchers.push(Arc::new(Stream(api.clone())));
    }
    if on.queues {
        branchers.push(Arc::new(Queue(api.clone())));
    }
    // roll search (feature/roll-search): its routes answer once it's in this rolld.
    branchers.push(Arc::new(Search(api.clone())));
    if on.tasks {
        let public = args.code_public_url.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.api.port()));
        branchers.push(Arc::new(Tasks { api: api.clone(), public }));
    }
    let domain = args.code_preview_domain.trim_matches('.').to_ascii_lowercase();
    let source = roll_previews::code::CodeSource::new(code.code.clone());
    source.builds_images(code.isolation.can().images);
    let runtime = roll_previews::runtime::Runtime::new(
        roll_previews::runtime::RuntimeConfig {
            domain: domain.clone(),
            dashboard: Some(code.code.config.web_url.clone()).filter(|w| !w.trim().is_empty()),
            // An idle service frozen this long before it's stopped (0: stopped at once), at most
            // this many on the node.
            warm_for: std::time::Duration::from_secs(60 * std::env::var("ROLL_PREVIEWS_WARM_MINUTES").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(8 * 60).min(24 * 60)),
            warm_max: std::env::var("ROLL_PREVIEWS_WARM_MAX").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(32).min(1000),
            // Each preview's interception socket (keys a fork's preview never holds).
            intercept_dir: Some(home.join("previews").join("intercept")),
            networks: args.previews_networks,
            // Local development only: a private TLS echo host for the live check.
            intercept_private: intercept_private(),
            // Kept builds (`[preview] build`) on this node, in GiB: the oldest go past it.
            images_max_bytes: std::env::var("ROLL_PREVIEWS_IMAGES_MAX_GB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(20).min(10_000) << 30,
            // What a running service's container may write to its own disk, in GiB (0: no bound).
            service_disk_max_bytes: std::env::var("ROLL_PREVIEWS_SERVICE_DISK_GB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(10).min(10_000) << 30,
            // A repo's own Dockerfile (`[preview] dockerfile`): its builds' directory, and what
            // each project's image builder may use.
            builds_dir: Some(home.join("previews").join("builds")),
            builder_memory_mb: std::env::var("ROLL_PREVIEWS_BUILDER_MEMORY_MB").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(4096).clamp(512, 64 << 10),
            builder_cpus: std::env::var("ROLL_PREVIEWS_BUILDER_CPUS").ok().and_then(|v| v.parse::<f64>().ok()).filter(|c| (0.25..=64.0).contains(c)).unwrap_or(2.0),
            ..Default::default()
        },
        code.isolation.clone(),
        source.clone(),
        store.clone(),
    );
    let clustered = cluster.backend_name() != "memory";
    if clustered {
        runtime.set_cluster(cluster.clone());
    }
    let leader = {
        let c = cluster.clone();
        Box::new(move || !clustered || c.singleton("previews")) as Box<dyn Fn() -> bool + Send + Sync>
    };
    // roll apps takes `feedback` on an environment, and adds the button itself.
    let mut roll_apps = RollApps::new(api.clone());
    roll_apps.feedback = apps.is_some();
    let apps_for_notes = apps.clone();
    let shots: Option<Arc<dyn fleet::Shoot>> = apps.clone().map(|a| Arc::new(services::AppsShots { reach: Arc::new(services::AppsReach(a)), runtime: runtime.clone() }) as Arc<dyn fleet::Shoot>);
    // And the holder's side of a report on a service's GitLab or Bitbucket repository.
    let apps_report: Option<Arc<dyn fleet::Report>> = apps.clone().map(|a| Arc::new(services::AppsReport(a)) as Arc<dyn fleet::Report>);
    let engine = roll_previews::Engine::new(
        {
            let mut c = roll_previews::engine::Config { domain, port: Some(args.api.port()), mail: Some(format!("127.0.0.1:{}", args.previews_smtp.port())), otlp: Some(format!("127.0.0.1:{}", args.api.port())), ..Default::default() };
            // Where a mail's one-click unsubscribe link reaches rolld (as roll apps' does).
            c.api_url = Some(args.code_public_url.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.api.port())).trim_end_matches('/').to_string());
            // Where a kept session's link opens its player.
            c.web_url = Some(code.code.config.web_url.clone()).filter(|w| !w.trim().is_empty());
            if let Some(a) = &apps_for_notes {
                c.uploads = a.cfg.uploads.clone();
            }
            c.files = home.join("previews/files");
            // What was on its way to a service when this node ended.
            let _ = std::fs::remove_dir_all(&c.files);
            // A masked base serves new branches this long (0: each masks its own copy), a week at most.
            if let Some(h) = std::env::var("ROLL_PREVIEWS_MASK_BASE_HOURS").ok().and_then(|v| v.parse::<u64>().ok()) {
                c.mask_base_for = std::time::Duration::from_secs(h.min(168) * 3600);
            }
            if let Some(s) = args.previews_compare_every {
                (c.routes_every, c.new_errors_every) = (std::time::Duration::from_secs(s), std::time::Duration::from_secs(s));
            }
            c
        },
        store.clone(),
        workspace,
        source.clone(),
        branchers,
        // roll apps' instances are screenshotted where roll apps says they run (`Apps::reachable`):
        // on a fleet, on their service's holder (`fleet`).
        Arc::new(Services { apps: roll_apps, apps_listen: args.apps.listen, runtime: runtime.clone(), shots: shots.clone(), fleet: clustered.then(|| cluster.clone()) }),
        Arc::new(Secrets(api.clone())),
        leader,
    );
    runtime.attach(&engine);
    // A replay's photos past 1 MiB shrunk outside rolld, in roll's browsers image.
    let _ = engine.shrinker.set(runtime.clone());
    // Its services' spans, read as roll apps reads its own.
    let _ = engine.span_reader.set(Arc::new(services::AppsSpans));
    // roll apps' proxy lists a preview page's notes from the engine (`Engine::notes_for`).
    if let Some(a) = &apps_for_notes {
        a.set_feedback_notes(Arc::new(services::Notes { engine: Arc::downgrade(&engine), apps: RollApps::new(api.clone()) }));
        // And a preview's share links, checked at every request as previews' proxy checks them.
        a.set_preview_shares(Arc::new(services::Shares { engine: Arc::downgrade(&engine), apps: RollApps::new(api.clone()) }));
        // And a team's snapshots from their tests, for a preview that runs on that service.
        a.set_preview_snapshots(Arc::new(services::Snapshots { engine: Arc::downgrade(&engine), apps: RollApps::new(api.clone()) }));
        // A project's own preview domain: names apps' ingress doesn't hold go to previews' router.
        a.set_preview_router(Arc::new(services::DomainRouter(runtime.clone())));
        // Its pushes to branches of a Git URL service: those branches' previews.
        a.set_git_pushes(Arc::new(services::GitPushes(Arc::downgrade(&engine))));
        // And their status and pull request comment, where the code lives (roll's GitHub App).
        let _ = engine.git_report.set(Arc::new(services::GitReport { api: api.clone(), code: code.code.clone(), elsewhere: Some(services::ThroughApps { local: Arc::new(services::AppsReport(a.clone())), cluster: clustered.then(|| cluster.clone()) }) }));
        // roll.toml services' output to the project's log drains that take previews'.
        let _ = engine.drains.set(Arc::new(services::AppsDrains { apps: a.clone(), wanted: Default::default() }));
    }
    if clustered {
        let _ = engine.cluster.set(cluster.clone());
    }
    let backend = roll_previews::code::Backend::new(code.previews.clone(), source);
    backend.attach(&engine);
    code.code.set_preview_backend(backend);
    // The mail catcher: previews' mail is kept with them, never sent on.
    match crate::listen::bind(args.previews_smtp) {
        Ok(l) => {
            tracing::info!(addr = %args.previews_smtp, "roll previews: catching previews' mail");
            tokio::spawn(roll_previews::mail::serve(l, Arc::new(roll_previews::mail::Store(store))));
        }
        Err(e) => tracing::warn!(addr = %args.previews_smtp, error = %e, "roll previews: no mail catcher (previews' mail fails)"),
    }
    // The fleet's egress proxy: a closed preview's Fargate task's one way out.
    if let Some(addr) = args.previews_egress {
        match crate::listen::bind(addr) {
            Ok(l) => {
                tracing::info!(%addr, "roll previews: the egress proxy for closed previews' tasks");
                tokio::spawn(runtime.clone().serve_fleet_egress(l));
            }
            Err(e) => {
                tracing::error!(%addr, error = %e, "roll previews: no egress proxy (closed previews don't start on this node)");
                runtime.fleet_egress_down(format!("{addr} couldn't be bound: {e}"));
            }
        }
    }
    drop(engine.start());
    crate::logs::PreviewMetrics::start(&engine);
    tracing::info!("roll previews: on");
    let internal = shots.filter(|_| clustered).zip(apps_report).map(|(s, r)| fleet::internal_router(s, r, cluster.clone()));
    Ok(Running { engine, runtime, internal })
}

pub fn open_store(args: &crate::Args, home: &Path) -> anyhow::Result<Arc<Store>> {
    let target = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => code_sql::Target::Postgres { url: url.to_string(), schema: "previews".into() },
        None => code_sql::Target::Sqlite(home.join("previews.db")),
    };
    let pg = code_sql::PgOptions { max_connections: args.db_budget()?.previews, ca: args.code.code_db_ca.clone(), ..Default::default() };
    Ok(Arc::new(tokio::task::block_in_place(|| Store::open(&target, pg))?))
}

/// This node's own API, as the operator.
#[derive(Clone)]
pub struct Api {
    base: String,
    token: Option<String>,
    http: reqwest::Client,
    /// rolld's product routes (no gate), set once it has built them: roll search's are called
    /// through them ([`Api::in_process`]).
    routes: Option<Arc<std::sync::OnceLock<axum::Router>>>,
}

/// An answer that isn't a 2xx: its status and the API's `error`.
#[derive(Debug)]
pub struct Refused {
    pub status: StatusCode,
    pub error: String,
    /// The API's machine-readable reason (`{"code": "mismatch"}`), when it gave one.
    pub code: Option<String>,
    /// What roll search's reset did (`{"reset": "dropped"}`), when it says.
    pub reset: Option<String>,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.error, self.status.as_u16())
    }
}

impl std::error::Error for Refused {}

fn status_of(e: &anyhow::Error) -> Option<StatusCode> {
    e.downcast_ref::<Refused>().map(|r| r.status)
}

fn is_404(e: &anyhow::Error) -> bool {
    status_of(e) == Some(StatusCode::NOT_FOUND)
}

/// How long roll's own call to roll search waits for rolld's routes while it starts.
const ROUTES_WAIT: Duration = Duration::from_secs(30);

/// rolld's product routes once built. roll's own calls to roll search never fall back to loopback
/// with the operator's token (search lets no loopback caller past a cluster's rules), so one made
/// while rolld starts waits for them, up to [`ROUTES_WAIT`].
async fn built(routes: &std::sync::OnceLock<axum::Router>) -> anyhow::Result<axum::Router> {
    let until = tokio::time::Instant::now() + ROUTES_WAIT;
    loop {
        if let Some(r) = routes.get() {
            return Ok(r.clone());
        }
        if tokio::time::Instant::now() >= until {
            anyhow::bail!("rolld's routes weren't built within {} s, and roll search is called only in process", ROUTES_WAIT.as_secs());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

impl Api {
    pub fn new(listen: std::net::SocketAddr) -> Api {
        let ip = if listen.ip().is_unspecified() { std::net::IpAddr::from([127, 0, 0, 1]) } else { listen.ip() };
        let base = format!("http://{}", std::net::SocketAddr::new(ip, listen.port()));
        let token = std::env::var("ROLL_ADMIN_TOKEN").ok().filter(|t| !t.trim().is_empty());
        let http = reqwest::Client::builder().timeout(Duration::from_secs(600)).no_proxy().build().expect("an HTTP client");
        Api { base, token, http, routes: None }
    }

    /// The same API, with roll search's routes (`/v1/search/…`) called through `routes` (rolld's
    /// product routes, no gate, once set) as roll's own work rather than over loopback with the
    /// operator's token: the operator, marked `search_control::audit::InProcess`, which nothing
    /// on the wire can carry, so search audits it as `roll` and no cluster's IP allowlist asks it.
    pub fn in_process(mut self, routes: Arc<std::sync::OnceLock<axum::Router>>) -> Api {
        self.routes = Some(routes);
        self
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
        self.call_with(method, path, body, None).await
    }

    /// [`Api::call`] with an `Idempotency-Key`.
    async fn call_with(&self, method: Method, path: &str, body: Option<Value>, key: Option<&str>) -> anyhow::Result<Value> {
        self.call_as(method, path, body, key, self.token.as_deref()).await
    }

    /// A `GET` as someone else (a tasks tenant's own token, for its own routes).
    async fn get_as(&self, path: &str, token: &str) -> anyhow::Result<Value> {
        self.call_as(Method::GET, path, None, None, Some(token)).await
    }

    async fn call_as(&self, method: Method, path: &str, body: Option<Value>, key: Option<&str>, token: Option<&str>) -> anyhow::Result<Value> {
        let own = token == self.token.as_deref();
        let routes = match &self.routes {
            Some(r) if own && path.starts_with("/v1/search/") => Some(built(r).await.map_err(|e| anyhow::anyhow!("{method} {path}: {e}"))?),
            _ => None,
        };
        let (status, text) = match routes {
            Some(routes) => {
                use http_body_util::BodyExt;
                let mut req = axum::http::Request::builder().method(method.as_str()).uri(path).header("content-type", "application/json");
                if let Some(k) = key {
                    req = req.header("idempotency-key", k);
                }
                let mut req = req.body(body.map_or(axum::body::Body::empty(), |b| axum::body::Body::from(b.to_string())))?;
                req.extensions_mut().insert(roll_auth::Operator);
                req.extensions_mut().insert(search_control::audit::InProcess);
                // As a task of its own, as an MCP call's request is.
                let resp = roll_auth::mcp::through_api(routes, req).await;
                let status = StatusCode::from_u16(resp.status().as_u16())?;
                let bytes = resp.into_body().collect().await.map_err(|e| anyhow::anyhow!("{method} {path}: {e}"))?.to_bytes();
                (status, String::from_utf8_lossy(&bytes).into_owned())
            }
            _ => {
                let mut req = self.http.request(method.clone(), format!("{}{path}", self.base));
                if let Some(k) = key {
                    req = req.header("idempotency-key", k);
                }
                if let Some(t) = token {
                    req = req.bearer_auth(t);
                }
                if let Some(b) = body {
                    req = req.json(&b);
                }
                let resp = req.send().await.map_err(|e| anyhow::anyhow!("{method} {path}: {e}"))?;
                let status = resp.status();
                (status, resp.text().await.unwrap_or_default())
            }
        };
        let v: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::String(text)) };
        if !status.is_success() {
            let error = v["error"].as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
            let (code, reset) = (v["code"].as_str().map(str::to_string), v["reset"].as_str().map(str::to_string));
            return Err(Refused { status, error, code, reset }.into());
        }
        Ok(v)
    }

    async fn get(&self, path: &str) -> anyhow::Result<Value> {
        self.call(Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Value) -> anyhow::Result<Value> {
        self.call(Method::POST, path, Some(body)).await
    }

    /// Delete, counting "already gone" as done.
    async fn delete(&self, path: &str) -> anyhow::Result<()> {
        match self.call(Method::DELETE, path, None).await {
            Ok(_) => Ok(()),
            Err(e) if is_404(&e) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// One segment of a path, whatever is in it.
pub(crate) fn seg(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn s(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn gb(bytes: i64) -> f64 {
    bytes.max(0) as f64 / 1e9
}

/// Pick up after a crash between "branched" and "recorded": a name that's taken is our branch
/// only when `ours` says so; anything else is a real conflict.
fn conflict_is_ours(e: &anyhow::Error) -> bool {
    status_of(e) == Some(StatusCode::CONFLICT)
}
