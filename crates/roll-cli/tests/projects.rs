//! `roll projects …` against the real `/v1/workspace` router in process (docs/members.md), as a
//! signed-in admin `ana`: invite, accept (in process: accepting is a person's session), list,
//! change a role, remove.

use std::sync::Arc;

struct People;

impl roll_workspace::People for People {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        let handle = user.strip_prefix("usr_")?;
        Some(roll_workspace::Person { handle: handle.into(), email: Some(format!("{handle}@example.com")), admin: handle == "ana" })
    }
}

struct Server {
    api: String,
    ws: Arc<roll_workspace::Workspace>,
    _home: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

fn server() -> Server {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(home.path().join("ws.db")), Default::default()).unwrap());
    ws.set_people(Arc::new(People));
    ws.set_web_url("https://roll.example");
    ws.create("", "shop", "", None).unwrap();
    let w = ws.clone();
    let api = rt.block_on(async move {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let ana = roll_auth::SignedIn { user: "usr_ana".into(), handle: "ana".into(), admin: true, code_owner: None, fresh_until: 0, session: "ses_ana".into() };
        let router = roll_workspace::router(w).layer(axum::Extension(ana));
        tokio::spawn(async move { axum::serve(l, router).await });
        format!("http://{addr}")
    });
    Server { api, ws, _home: home, _rt: rt }
}

impl Server {
    fn roll(&self, args: &[&str]) -> String {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_roll")).env("ROLL_API_URL", &self.api).env("HOME", self._home.path()).env_remove("ROLL_TOKEN").env_remove("ROLL_ADMIN_TOKEN").args(args).output().unwrap();
        let (out, err) = (String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).to_string());
        assert!(o.status.success(), "roll {args:?}: {out}{err}");
        out
    }
}

#[test]
fn members_are_invited_listed_changed_and_removed() {
    let s = server();
    let out = s.roll(&["projects", "members", "invite", "bob@example.com", "--role", "developer", "--env", "staging,production", "-p", "shop"]);
    assert!(out.contains("invited bob@example.com as developer") && out.contains("https://roll.example/dashboard/invites?token=rlv_"), "{out}");
    let token = out.split("token=").nth(1).unwrap().trim().to_string();
    assert!(s.roll(&["projects", "invites", "list", "-p", "shop"]).contains("bob@example.com"));
    s.ws.accept("usr_bob", &token, None).unwrap();

    let list = s.roll(&["projects", "members", "list", "-p", "shop"]);
    assert!(list.contains("bob") && list.contains("developer") && list.contains("staging,production"), "{list}");
    let changed = s.roll(&["projects", "members", "set-role", "bob", "--role", "viewer", "-p", "shop"]);
    assert!(changed.contains("viewer"), "{changed}");
    assert!(s.roll(&["projects", "invites", "list", "-p", "shop"]).trim().is_empty(), "the invite was used");
    s.roll(&["projects", "members", "remove", "bob", "-p", "shop"]);
    assert!(s.roll(&["projects", "members", "list", "-p", "shop"]).trim().is_empty());
    let roles = s.roll(&["projects", "roles"]);
    assert!(roles.contains("developer") && roles.contains("where not protected"), "{roles}");
    assert!(s.roll(&["invites", "accept", "pit_x"]).contains("/dashboard/invites?token=pit_x"));
}

/// `roll org …` (docs/orgs.md): ana makes an org (its owner), invites bob by email (he accepts in
/// process: it's his session's), gives him a role, changes the base permission, moves a project
/// in, and takes him out.
#[test]
fn an_org_is_made_joined_and_changed_from_the_cli() {
    let s = server();
    assert!(s.roll(&["org", "create", "acme"]).contains("made acme"));
    let out = s.roll(&["org", "invite", "acme", "bob@example.com"]);
    assert!(out.contains("invited bob@example.com to acme as member") && out.contains("org_invite=rlv_"), "{out}");
    let token = out.split("org_invite=").nth(1).unwrap().trim().to_string();
    assert!(s.roll(&["org", "invites", "acme"]).contains("bob@example.com"));
    s.ws.answer_org_invite("usr_bob", &token, true, None).unwrap();
    let members = s.roll(&["org", "members", "acme"]);
    assert!(members.contains("ana") && members.contains("owner") && members.contains("bob"), "{members}");
    assert!(s.roll(&["org", "set-role", "acme", "bob", "--role", "admin"]).contains("admin"));
    let set = s.roll(&["org", "set", "acme", "--base-repo", "write", "--base-project", "developer"]);
    assert!(set.contains("repos:write") && set.contains("projects:developer"), "{set}");
    assert!(s.roll(&["org", "share", "shop", "acme", "--role", "viewer"]).contains("shop is shared with acme (viewer)"));
    assert!(s.roll(&["org", "unshare", "shop", "acme"]).contains("shop isn't shared with acme any more"));
    // One thing of it with another project.
    let (shop, team) = (s.ws.list(roll_workspace::Scope::All).unwrap()[0].id.clone(), s.ws.create("", "team", "", None).unwrap().id);
    s.ws.place(roll_workspace::Scope::All, &shop, roll_workspace::Kind::Redis, "cache", 0.0, 0.0).unwrap();
    s.ws.set_home(&roll_workspace::Actor::operator(), &shop, roll_workspace::Kind::Redis, "cache", false).unwrap();
    assert!(s.roll(&["projects", "share", "redis", "cache", "--with", "team", "--access", "use"]).contains("redis cache is shared with team (use)"));
    assert_eq!(s.ws.shared_to(roll_workspace::Kind::Redis, "cache").unwrap(), [team]);
    assert!(s.roll(&["projects", "unshare", "redis", "cache", "--with", "team"]).contains("isn't shared with team any more"));
    assert!(s.roll(&["org", "transfer-project", "shop", "acme"]).contains("shop is acme's now"));
    s.roll(&["org", "remove", "acme", "bob"]);
    assert!(!s.roll(&["org", "members", "acme"]).contains("bob"));
    let list = s.roll(&["org", "list"]);
    assert!(list.contains("acme") && list.contains("1 members"), "{list}");
}

/// docs/members-v1-1.md, "Dashboard and CLI": a project's elevation policy is shown and changed
/// with `roll projects elevation-policy`, and `roll access request` opens the dashboard's request
/// sheet filled in (asking takes a session).
#[test]
fn an_elevation_policy_is_set_and_a_request_opens_the_dashboard() {
    let s = server();
    assert!(s.roll(&["projects", "elevation-policy", "-p", "shop"]).contains("elevation: off"), "off by default (D13)");
    let set = s.roll(&["projects", "elevation-policy", "-p", "shop", "--enable", "--approvals", "1", "--approver", "role:owner", "--max", "4h"]);
    assert!(set.contains("elevation: on") && set.contains("approvers: role:owner") && set.contains("longest:   4h"), "{set}");
    let asked = s.roll(&["access", "request", "-p", "shop", "--role", "admin", "--env", "production", "--for", "1h", "--reason", "rotate the key"]);
    assert!(asked.contains("/dashboard/projects/prj_") && asked.contains("elevate=admin") && asked.contains("env=production") && asked.contains("reason=rotate+the+key"), "{asked}");
    assert!(asked.contains("your other tokens don't"), "{asked}");
}
