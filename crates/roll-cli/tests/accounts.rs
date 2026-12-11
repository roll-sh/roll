//! `roll accounts invite`, the real binary against roll's accounts behind rolld's gate in process
//! (docs/accounts.md, "Invite"): the operator's token invites the first person on a roll with no
//! mail, the answer never shows the invite's token unless `--link` asks for its link, and that
//! link is the invite's own; `--handle` naming the operator's owner says the account claims it.

use roll_accounts::{Accounts, Config, FoundOwner, MailConfig, Owners};
use roll_auth::{Access, AdminToken, Gate, Origins, Rule};
use serde_json::{Value, json};
use std::process::{Command, Output};
use std::sync::Arc;

const OPERATOR: &str = "operator-token-0123456789abcdef-0123";
const WEB: &str = "http://web.test";

fn roll(api: &str, args: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_roll"));
    c.env_clear().env("PATH", std::env::var("PATH").unwrap_or_default()).env("ROLL_API_URL", api).env("ROLL_ADMIN_TOKEN", OPERATOR);
    c.args(args).output().unwrap()
}

/// roll code with one owner, `meszmate`, that the operator's token made.
struct OperatorsOwner;

impl Owners for OperatorsOwner {
    fn available(&self, handle: &str) -> Result<bool, String> {
        Ok(handle != "meszmate")
    }

    fn find(&self, handle: &str) -> Result<Option<FoundOwner>, String> {
        Ok((handle == "meszmate").then(|| FoundOwner { id: "own_meszmate".into(), org: false }))
    }

    fn create(&self, _handle: &str, _name: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

fn stdout(o: &Output) -> String {
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout.clone()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_operator_invites_the_first_person_from_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    // A first run: no mail, no providers.
    let config = Config { api_url: api.clone(), web_url: WEB.into(), mail: MailConfig::Off, github: None, google: None, secret_key: Some("0123456789abcdef0123456789abcdef".into()), open: false, sso_allow_private: false };
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("accounts.db")), "accounts").unwrap();
    let accounts = Arc::new(Accounts::new(db, config, Some(Arc::new(OperatorsOwner))).await.unwrap());
    let gate = Gate::with_sessions(Some(AdminToken::new(OPERATOR).unwrap()), vec![Rule { route: "/v1/accounts", access: Access::Product("accounts") }], accounts.sessions(), Origins::parse(WEB).unwrap(), &api);
    let router = roll_accounts::router(accounts).layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let quiet: Value = serde_json::from_str(&stdout(&roll(&api, &["--json", "accounts", "invite", "ada@example.com"]))).unwrap();
    assert_eq!((quiet["email"].as_str(), quiet["mailed"].as_bool()), (Some("ada@example.com"), Some(false)), "{quiet}");
    assert!(quiet.get("token").is_none() && quiet.get("url").is_none(), "no token without --link: {quiet}");
    let said = stdout(&roll(&api, &["accounts", "invite", "bob@example.com"]));
    assert!(said.contains("Invited bob@example.com.") && said.contains(&format!("{WEB}/signin")) && !said.contains("invite="), "{said}");

    let linked = stdout(&roll(&api, &["accounts", "invite", "cy@example.com", "--link"]));
    let url = linked.lines().find(|l| l.starts_with(&format!("{WEB}/signin?invite="))).unwrap_or_else(|| panic!("{linked}"));
    let token = url.split_once("invite=").unwrap().1;
    let peek: Value = reqwest::Client::new().post(format!("{api}/v1/accounts/invites/peek")).json(&json!({ "token": token })).send().await.unwrap().json().await.unwrap();
    assert_eq!(peek["email"], "cy@example.com", "the link is the invite's own: {peek}");

    // The operator becoming a person who holds the owner they've been using: said so.
    let said = stdout(&roll(&api, &["accounts", "invite", "me@example.com", "--admin", "--handle", "meszmate"]));
    assert!(said.contains("Invited me@example.com as an admin.") && said.contains("claim the roll code owner meszmate"), "{said}");
    let said = stdout(&roll(&api, &["accounts", "invite", "dee@example.com", "--handle", "dee"]));
    assert!(said.contains("Their handle will be dee"), "{said}");
}
