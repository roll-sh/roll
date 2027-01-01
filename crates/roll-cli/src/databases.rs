//! `roll sqlite …` and `roll mysql …` (docs/sqlite/http-api.md, docs/mysql/http-api.md): what the
//! two share, and what each has of its own.

use crate::{Api, ago, bytes, parse_window, s};
use anyhow::{Context, bail};
use clap::{Args, Subcommand, ValueEnum};
use reqwest::Method;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

/// What both do the same way.
#[derive(Subcommand)]
pub enum Shared {
    /// List databases, newest first.
    #[command(alias = "ls")]
    List {
        /// Only those with this in the name.
        search: Option<String>,
        /// The deleted ones that can still be undeleted.
        #[arg(long)]
        deleted: bool,
    },
    /// Show a database: where it is, its size and how far back it can go.
    Show { db: String },
    /// Change a database's name, history or protection.
    Set {
        db: String,
        #[arg(long)]
        rename: Option<String>,
        /// How far back it can be restored or branched, e.g. 7d (at most 30d).
        #[arg(long)]
        history: Option<String>,
        /// Only its workspace project's admins change it.
        #[arg(long)]
        protected: Option<bool>,
    },
    /// Delete a database. It can be undeleted for 7 days.
    #[command(alias = "rm")]
    Delete {
        db: String,
        /// For good, and at once: nobody can bring it back. Of one that is deleted already, too.
        #[arg(long)]
        forever: bool,
        /// Don't ask before it's deleted for good.
        #[arg(long, short = 'y', requires = "forever")]
        yes: bool,
    },
    /// Bring a deleted database back.
    Undelete { db: String },
    /// Databases branched from this one.
    Branches { db: String },
    /// Put a database back to a past moment, in place. What it held until now can be undeleted.
    Restore {
        db: String,
        /// How long ago (30s, 15m, 2h, 1d), or Unix milliseconds.
        #[arg(long)]
        at: String,
    },
    /// Queries, rows read and written, storage and an estimated cost.
    Usage {
        db: String,
        #[arg(long, default_value_t = 30)]
        days: u32,
    },
}

#[derive(Args)]
pub struct Make {
    name: String,
    /// Make it in this workspace project (id or name): your role there decides. Without it, in
    /// the project of the app this directory is linked to, if it is to one.
    #[arg(long)]
    project: Option<String>,
    /// How far back it can be restored or branched, e.g. 7d (the default; at most 30d).
    #[arg(long)]
    history: Option<String>,
    /// Only its workspace project's admins change it.
    #[arg(long)]
    protected: bool,
}

#[derive(Args)]
pub struct Branch {
    db: String,
    /// The branch's name (default <name>-branch).
    name: Option<String>,
    /// How long ago (30s, 15m, 2h, 1d), or Unix milliseconds. Default now.
    #[arg(long)]
    at: Option<String>,
}

#[derive(Args)]
pub struct Sql {
    db: String,
    /// One statement; `-` reads it from standard input.
    sql: String,
    /// A value for each `?`, in order. A number, true, false and null are taken as such;
    /// anything else, and anything in quotes, is text.
    params: Vec<String>,
    /// The database itself refuses to write.
    #[arg(long)]
    read_only: bool,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Format {
    /// A SQLite database file.
    Sqlite,
    /// SQL text.
    Sql,
}

#[derive(Subcommand)]
pub enum Sqlite {
    #[command(flatten)]
    Shared(Shared),
    /// Create a database, and print its URL and first token.
    Create(Make),
    /// Branch a database: an instant copy, now or of a past moment.
    Branch(Branch),
    /// Run SQL.
    Query(Sql),
    /// Type SQL, one statement after another. `.help` lists the commands.
    Shell {
        db: String,
        /// SQLite refuses to write.
        #[arg(long)]
        read_only: bool,
    },
    /// List the tokens that open a database.
    Tokens { db: String },
    /// Make a token, and print it.
    Token {
        db: String,
        /// What it's for.
        #[arg(long)]
        name: Option<String>,
        /// It may only read.
        #[arg(long)]
        read_only: bool,
        /// Stops working after this long, e.g. 24h or 30d.
        #[arg(long)]
        expires: Option<String>,
    },
    /// Refuse a token from now on (its id, sqt_…).
    Revoke { db: String, token: String },
    /// Put a SQLite file into an empty database, or run a file of SQL. All of it or nothing.
    Import {
        db: String,
        file: PathBuf,
        /// What the file is (default: by its first bytes).
        #[arg(long)]
        format: Option<Format>,
    },
    /// Write the whole database to a file, or to standard output.
    Dump {
        db: String,
        /// Where to (left out: standard output).
        file: Option<PathBuf>,
        /// Default: sql for a file that ends in .sql or standard output, else sqlite.
        #[arg(long)]
        format: Option<Format>,
    },
}

#[derive(Subcommand)]
pub enum Mysql {
    #[command(flatten)]
    Shared(Shared),
    /// Create a database, and print its connection URL.
    Create(Make),
    /// Branch a database: an instant copy, now or of a past moment.
    Branch(Branch),
    /// Run SQL. For a shell, use any MySQL client with the URL.
    Query {
        #[command(flatten)]
        sql: Sql,
        /// The current database, as USE sets it (default app).
        #[arg(long)]
        schema: Option<String>,
    },
    /// List the users that may connect.
    Users { db: String },
    /// Make a user, and print its connection URL.
    User {
        db: String,
        name: String,
        /// It may only read.
        #[arg(long)]
        read_only: bool,
    },
    /// Give a user a new password, and print its connection URL.
    Password { db: String, user: String },
    /// Delete a user. Its connections close.
    DeleteUser { db: String, user: String },
}

#[derive(Clone, Copy, PartialEq)]
enum Product {
    Sqlite,
    Mysql,
}

impl Product {
    fn name(self) -> &'static str {
        if self == Product::Sqlite { "sqlite" } else { "mysql" }
    }

    fn all(self) -> String {
        format!("/v1/{}/databases", self.name())
    }

    fn one(self, id: &str) -> String {
        format!("{}/{}", self.all(), enc(id))
    }

    /// The id of the database called `db`: an id, or a name only one of them has.
    async fn id(self, api: &Api, db: &str, deleted: bool) -> anyhow::Result<String> {
        let prefix = if self == Product::Sqlite { "sq-" } else { "my-" };
        match the_one(db, self.list(api, Some(db), deleted).await?)? {
            Some(d) => Ok(s(&d["id"])),
            None if db.starts_with(prefix) => Ok(db.to_string()),
            None => bail!("no {}database called {db}", if deleted { "deleted " } else { "" }),
        }
    }

    /// Every page of the list.
    async fn list(self, api: &Api, q: Option<&str>, deleted: bool) -> anyhow::Result<Vec<Value>> {
        let base = format!("{}?limit=200&deleted={deleted}&q={}", self.all(), enc(q.unwrap_or_default()));
        let (mut all, mut after) = (Vec::new(), String::new());
        loop {
            let (page, next) = api.get_page(&format!("{base}{after}")).await?;
            all.extend(page.as_array().into_iter().flatten().cloned());
            match next {
                Some(n) => after = format!("&after={}", enc(&n)),
                None => return Ok(all),
            }
        }
    }
}

/// Which of them `db` is, an id or a name.
fn the_one(db: &str, all: Vec<Value>) -> anyhow::Result<Option<Value>> {
    let mut found: Vec<Value> = all.into_iter().filter(|d| d["id"] == db || d["name"] == db).collect();
    if found.len() > 1 {
        let ids = found.iter().map(|d| format!("{}{}", s(&d["id"]), if d["deleted_ms"].is_null() { "" } else { ", deleted" })).collect::<Vec<_>>();
        bail!("{} databases are called {db}: name one by its id ({})", found.len(), ids.join("; "));
    }
    Ok(found.pop())
}

fn enc(v: &str) -> String {
    urlencoding::encode(v).into_owned()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `--at`: Unix milliseconds, or how long ago (`90s`, `15m`, `2h`, `1d`).
fn moment(v: &str) -> anyhow::Result<i64> {
    let (n, unit) = v.split_at(v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len()));
    let n: i64 = n.parse().with_context(|| format!("{v:?} isn't a moment: say how long ago (15m, 2h, 1d), or Unix milliseconds"))?;
    let seconds = match unit {
        // Unix seconds would be a moment in 1970.
        "" if n < 100_000_000_000 => bail!("{v} isn't a moment in Unix milliseconds: say how long ago (15m, 2h, 1d), or milliseconds"),
        "" => return Ok(n),
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => bail!("{v:?} isn't a moment: say how long ago (30s, 15m, 2h, 1d), or Unix milliseconds"),
    };
    Ok(now_ms() - n * seconds * 1000)
}

/// `7d` as whole days.
fn days(v: &str) -> anyhow::Result<i64> {
    let secs = parse_window(v)?;
    anyhow::ensure!(secs % 86_400 == 0, "history is in whole days, e.g. 7d");
    Ok(secs / 86_400)
}

/// A value for a `?`: what it looks like, unless it is in quotes.
fn value(v: &str) -> Value {
    let quoted = v.len() >= 2 && (v.starts_with('"') && v.ends_with('"') || v.starts_with('\'') && v.ends_with('\''));
    match v {
        _ if quoted => json!(v[1..v.len() - 1]),
        "null" => Value::Null,
        "true" => json!(true),
        "false" => json!(false),
        // Only what reads back as it was typed: 007 and +1 are text.
        _ if v.parse::<i64>().is_ok_and(|n| n.to_string() == v) => if v.parse::<i64>().unwrap_or(0).unsigned_abs() > 1 << 53 { json!({ "integer": v }) } else { json!(v.parse::<i64>().unwrap_or(0)) },
        _ if v.contains('.') && v.parse::<f64>().is_ok_and(|n| n.is_finite() && n.to_string() == v) => json!(v.parse::<f64>().unwrap_or(0.0)),
        _ => json!(v),
    }
}

fn when(v: &Value) -> String {
    v.as_i64().map_or("never".into(), |ms| ago(ms / 1000))
}

fn row(d: &Value) {
    let branch = d["parent_id"].as_str().map(|p| format!("  branch of {p}")).unwrap_or_default();
    let used = match d["deleted_ms"].as_i64() {
        Some(at) => format!("deleted {}", ago(at / 1000)),
        None => format!("used {}", when(&d["last_used_ms"])),
    };
    let restoring = match (d["restoring_ms"].is_i64(), d["restoring_failed_ms"].as_i64()) {
        (false, _) => String::new(),
        (true, None) => "  being restored".into(),
        (true, Some(at)) => format!("  being restored: that failed {}, and is tried again", ago(at / 1000)),
    };
    println!("{:<24} {:<16} {:>10}  {used}{branch}{restoring}", s(&d["name"]), s(&d["id"]), bytes(d["size_bytes"].as_f64().unwrap_or(0.0)));
}

/// What a client needs: the credential is in the answer only this once.
fn connect(p: Product, d: &Value) {
    match p {
        Product::Sqlite => {
            println!("DATABASE_URL={}", s(&d["url"]));
            if d["auth"]["token"].is_string() {
                println!("DATABASE_AUTH_TOKEN={}", crate::revealed_or_why(&d["auth"]["token"]));
            }
        }
        Product::Mysql => {
            if d["user"]["url"].is_string() {
                println!("DATABASE_URL={}", crate::revealed_or_why(&d["user"]["url"]));
            }
        }
    }
}

/// A cell as text: a table's, never JSON's quotes.
fn cell(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Object(o) => match o.iter().next() {
            Some((kind, v)) if kind == "blob" => format!("base64:{}", s(v)),
            Some((_, v)) => s(v),
            None => String::new(),
        },
        // One line a row, and nothing that moves a terminal's cursor.
        v => s(v).chars().map(|c| if c.is_control() { ' ' } else { c }).collect(),
    }
}

/// Rows as a table with its columns lined up; a long cell isn't cut.
fn print_answer(a: &Value) {
    for r in a["results"].as_array().into_iter().flatten() {
        let columns: Vec<String> = r["columns"].as_array().into_iter().flatten().map(|c| cell(&c["name"])).collect();
        let rows: Vec<Vec<String>> = r["rows"].as_array().into_iter().flatten().map(|r| r.as_array().into_iter().flatten().map(cell).collect()).collect();
        if columns.is_empty() {
            let n = r["changes"].as_i64().or(r["affected_rows"].as_i64()).unwrap_or(0);
            println!("{n} row{} changed", if n == 1 { "" } else { "s" });
        } else {
            // A very long value would push every row to its width.
            let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).chain([columns[i].chars().count()]).max().unwrap_or(0).min(40);
            let widths: Vec<usize> = (0..columns.len()).map(width).collect();
            let line = |cells: &[String]| cells.iter().zip(&widths).map(|(c, w)| format!("{c:<w$}")).collect::<Vec<_>>().join("  ").trim_end().to_string();
            println!("{}", line(&columns));
            println!("{}", widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("  "));
            rows.iter().for_each(|r| println!("{}", line(r)));
            println!("({} row{})", rows.len(), if rows.len() == 1 { "" } else { "s" });
        }
        if r["truncated"] == true {
            eprintln!("roll: there are more rows than one answer holds: add a LIMIT, or ask for fewer columns");
        }
        for w in r["warnings"].as_array().into_iter().flatten() {
            eprintln!("{} {}: {}", s(&w["level"]), s(&w["errno"]), s(&w["message"]));
        }
    }
}

fn show(as_json: bool, v: Value, print: impl FnOnce(&Value)) -> anyhow::Result<()> {
    if as_json { println!("{}", serde_json::to_string_pretty(&v)?) } else { print(&v) }
    Ok(())
}

async fn create(p: Product, api: &Api, as_json: bool, m: Make) -> anyhow::Result<()> {
    let mut body = json!({ "name": m.name, "protected": m.protected });
    if let Some(h) = &m.history {
        body["history_days"] = json!(days(h)?);
    }
    let project = match m.project {
        Some(p) => Some(p),
        None => crate::apps::project_here(api).await,
    };
    let v = crate::apps::create_in(api, project.as_deref(), &p.all(), p.name(), body).await?;
    show(as_json, v, |d| {
        println!("created {} ({})", s(&d["name"]), s(&d["id"]));
        connect(p, d);
    })
}

async fn branch(p: Product, api: &Api, as_json: bool, b: Branch) -> anyhow::Result<()> {
    let id = p.id(api, &b.db, false).await?;
    let mut body = json!({});
    if let Some(n) = b.name {
        body["name"] = json!(n);
    }
    if let Some(at) = &b.at {
        body["at_ms"] = json!(moment(at)?);
    }
    let v = api.post(&format!("{}/branches", p.one(&id)), body).await?;
    show(as_json, v, |d| {
        println!("branch {} ({}) of {id}", s(&d["name"]), s(&d["id"]));
        connect(p, d);
    })
}

async fn query(p: Product, api: &Api, as_json: bool, q: Sql, schema: Option<String>) -> anyhow::Result<()> {
    let id = p.id(api, &q.db, false).await?;
    let sql = if q.sql == "-" { std::io::read_to_string(std::io::stdin())? } else { q.sql };
    let mut body = json!({ "sql": sql, "params": q.params.iter().map(|v| value(v)).collect::<Vec<_>>(), "read_only": q.read_only });
    if let Some(schema) = schema {
        body["schema"] = json!(schema);
    }
    show(as_json, api.post(&format!("{}/query", p.one(&id)), body).await?, print_answer)
}

async fn shared(p: Product, api: &Api, as_json: bool, cmd: Shared) -> anyhow::Result<()> {
    match cmd {
        Shared::List { search, deleted } => {
            let all = p.list(api, search.as_deref(), deleted).await?;
            show(as_json, Value::Array(all), |v| {
                let all = v.as_array().map_or(&[][..], Vec::as_slice);
                all.iter().for_each(row);
                if all.is_empty() {
                    println!("no databases (roll {} create <name> makes one)", p.name());
                }
            })
        }
        Shared::Show { db } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.get(&p.one(&id)).await?, |d| {
                row(d);
                match p {
                    Product::Sqlite => println!("url      {}\ntokens   {}", s(&d["url"]), s(&d["tokens"])),
                    Product::Mysql => {
                        let c = &d["connection"];
                        println!("host     {}:{}\nusers    {}", s(&c["host"]), s(&c["port"]), d["users"].as_array().into_iter().flatten().map(|u| s(&u["login"])).collect::<Vec<_>>().join(", "));
                    }
                }
                println!("history  {} days, back to {}", s(&d["history_days"]), when(&d["restorable_from_ms"]));
                if d["protected"] == true {
                    println!("protected: only its project's admins change it");
                }
            })
        }
        Shared::Set { db, rename, history, protected } => {
            let id = p.id(api, &db, false).await?;
            let mut body = serde_json::Map::new();
            rename.map(|n| body.insert("name".into(), json!(n)));
            history.map(|h| anyhow::Ok(body.insert("history_days".into(), json!(days(&h)?)))).transpose()?;
            protected.map(|on| body.insert("protected".into(), json!(on)));
            anyhow::ensure!(!body.is_empty(), "nothing to change: give --rename, --history or --protected");
            show(as_json, api.call(Method::PATCH, &p.one(&id), Some(Value::Object(body))).await?, row)
        }
        Shared::Delete { db, forever: true, yes } => {
            // Nobody can take it back: a name is to mean one database only, those in the trash among them.
            let mut all = p.list(api, Some(&db), false).await?;
            all.extend(p.list(api, Some(&db), true).await?);
            let Some(d) = the_one(&db, all)? else { bail!("no database called {db}, nor a deleted one") };
            let (id, name) = (s(&d["id"]), s(&d["name"]));
            let since = if d["deleted_ms"].is_null() { "not deleted yet".into() } else { format!("deleted {}", when(&d["deleted_ms"])) };
            let what = format!("the {} database {name} ({id}, {}, {since}) for good, with its history: nobody can bring it back", p.name(), bytes(d["size_bytes"].as_f64().unwrap_or(0.0)));
            crate::apps::confirm(yes, &name, &what)?;
            if d["deleted_ms"].is_null() {
                api.call(Method::DELETE, &p.one(&id), None).await?;
            }
            api.call(Method::DELETE, &format!("{}/trash", p.one(&id)), None).await?;
            show(as_json, json!({ "id": id }), |_| println!("deleted {name} ({id}) for good"))
        }
        Shared::Delete { db, forever: false, .. } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.call(Method::DELETE, &p.one(&id), None).await?, |d| println!("deleted {}. Until it's gone for good in 7 days: roll {} undelete {id}", s(&d["name"]), p.name()))
        }
        Shared::Undelete { db } => {
            let id = p.id(api, &db, true).await?;
            show(as_json, api.post(&format!("{}/undelete", p.one(&id)), json!({})).await?, row)
        }
        Shared::Branches { db } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.get(&format!("{}/branches", p.one(&id))).await?, |v| v.as_array().into_iter().flatten().for_each(row))
        }
        Shared::Restore { db, at } => {
            let id = p.id(api, &db, false).await?;
            let v = api.post(&format!("{}/restore", p.one(&id)), json!({ "at_ms": moment(&at)? })).await?;
            show(as_json, v, |v| {
                println!("{} is as it was {}. What it held until now: roll {} undelete {}", s(&v["database"]["name"]), when(&v["restored_to_ms"]), p.name(), s(&v["previous"]));
                if v["database"]["restoring_ms"].is_i64() {
                    println!("It's being got ready, which may take most of a minute: who connects before that waits, or is told to try again");
                }
            })
        }
        Shared::Usage { db, days } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.get(&format!("{}/usage?days={days}", p.one(&id))).await?, |u| {
                let n = |k: &str| u[k].as_f64().unwrap_or(0.0);
                // (There are no prices yet.)
                let usd = |k: &str| u["cost"][k].as_f64().map(|usd| format!("   ${usd:.4}")).unwrap_or_default();
                println!("last {} days", s(&u["days"]));
                println!("  queries       {:>14}", n("queries"));
                println!("  rows read     {:>14}{}", n("rows_read"), usd("rows_read_usd"));
                println!("  rows written  {:>14}{}", n("rows_written"), usd("rows_written_usd"));
                // (It has no price.)
                println!("  working time  {:>14}", format!("{:.1} s", n("work_ms") / 1000.0));
                println!("  storage       {:>14}{}", bytes(n("storage_bytes")), usd("storage_usd"));
                if u["cost"].is_object() {
                    println!("  total                       {}", usd("total_usd"));
                }
                let a = &u["account"];
                if a.is_object() {
                    let of = |k: &str| a[k].as_f64().unwrap_or(0.0);
                    let has = a["plan"].as_str().map_or("an account may have".into(), |plan| format!("the {plan} plan has"));
                    println!("{has} {} roll {} databases and {}; this account has {}, with {}", of("max_databases"), p.name(), bytes(of("max_stored_bytes")), of("databases"), bytes(of("stored_bytes")));
                }
            })
        }
    }
}

pub async fn sqlite(api: &Api, as_json: bool, cmd: Sqlite) -> anyhow::Result<()> {
    let p = Product::Sqlite;
    match cmd {
        Sqlite::Shared(c) => shared(p, api, as_json, c).await,
        Sqlite::Create(m) => create(p, api, as_json, m).await,
        Sqlite::Branch(b) => branch(p, api, as_json, b).await,
        Sqlite::Query(q) => query(p, api, as_json, q, None).await,
        Sqlite::Shell { db, read_only } => {
            let id = p.id(api, &db, false).await?;
            shell(api, &id, &db, read_only).await
        }
        Sqlite::Tokens { db } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.get(&format!("{}/tokens", p.one(&id))).await?, |v| {
                for t in v.as_array().into_iter().flatten() {
                    let ends = t["expires_ms"].as_i64().map(|ms| if ms < now_ms() { "  expired".into() } else { format!("  expires in {}h", (ms - now_ms()) / 3_600_000) }).unwrap_or_default();
                    println!("{:<18} {:<24} {:<10} …{}  used {}{ends}", s(&t["id"]), s(&t["name"]), s(&t["access"]), s(&t["hint"]), when(&t["last_used_ms"]));
                }
            })
        }
        Sqlite::Token { db, name, read_only, expires } => {
            let id = p.id(api, &db, false).await?;
            let expires = expires.map(|e| anyhow::Ok(now_ms() + parse_window(&e)? * 1000)).transpose()?;
            let mut body = json!({ "access": if read_only { "read_only" } else { "full" }, "expires_ms": expires });
            if let Some(n) = name {
                body["name"] = json!(n);
            }
            show(as_json, api.post(&format!("{}/tokens", p.one(&id)), body).await?, |t| println!("{}", s(&t["token"])))
        }
        Sqlite::Revoke { db, token } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.call(Method::DELETE, &format!("{}/tokens/{}", p.one(&id), enc(&token)), None).await?, |_| println!("revoked {token}"))
        }
        Sqlite::Import { db, file, format } => {
            let id = p.id(api, &db, false).await?;
            let v = import(api, &p.one(&id), &file, format).await?;
            show(as_json, v, |v| println!("imported {}: the database is {}", file.display(), bytes(v["size_bytes"].as_f64().unwrap_or(0.0))))
        }
        Sqlite::Dump { db, file, format } => {
            let id = p.id(api, &db, false).await?;
            dump(api, &p.one(&id), file.as_deref(), format).await
        }
    }
}

pub async fn mysql(api: &Api, as_json: bool, cmd: Mysql) -> anyhow::Result<()> {
    let p = Product::Mysql;
    let url = |u: &Value| println!("DATABASE_URL={}", s(&u["url"]));
    match cmd {
        Mysql::Shared(c) => shared(p, api, as_json, c).await,
        Mysql::Create(m) => create(p, api, as_json, m).await,
        Mysql::Branch(b) => branch(p, api, as_json, b).await,
        Mysql::Query { sql, schema } => query(p, api, as_json, sql, schema).await,
        Mysql::Users { db } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.get(&format!("{}/users", p.one(&id))).await?, |v| {
                for u in v.as_array().into_iter().flatten() {
                    println!("{:<32} {:<10} password made {}", s(&u["login"]), u["access"].as_str().unwrap_or("in SQL"), when(&u["password_ms"]));
                }
            })
        }
        Mysql::User { db, name, read_only } => {
            let id = p.id(api, &db, false).await?;
            let body = json!({ "name": name, "access": if read_only { "read_only" } else { "full" } });
            show(as_json, api.post(&format!("{}/users", p.one(&id)), body).await?, url)
        }
        Mysql::Password { db, user } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.post(&format!("{}/users/{}/password", p.one(&id), enc(&user)), json!({})).await?, url)
        }
        Mysql::DeleteUser { db, user } => {
            let id = p.id(api, &db, false).await?;
            show(as_json, api.call(Method::DELETE, &format!("{}/users/{}", p.one(&id), enc(&user)), None).await?, |_| println!("deleted {user}"))
        }
    }
}

async fn import(api: &Api, one: &str, file: &Path, format: Option<Format>) -> anyhow::Result<Value> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut f = tokio::fs::File::open(file).await.with_context(|| format!("can't open {}", file.display()))?;
    let len = f.metadata().await?.len();
    let mut head = Vec::new();
    (&mut f).take(16).read_to_end(&mut head).await?;
    f.rewind().await?;
    let kind = match format {
        Some(Format::Sql) => "application/sql",
        Some(Format::Sqlite) => "application/vnd.sqlite3",
        None if head == b"SQLite format 3\0" => "application/vnd.sqlite3",
        None => "application/sql",
    };
    let req = api.http.post(format!("{}{one}/import", api.base)).header("content-type", kind).header("content-length", len);
    Ok(api.raw(req.body(reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(f)))).await?.json().await?)
}

/// Into a file beside `file`, put in its place once it's whole.
async fn dump(api: &Api, one: &str, file: Option<&Path>, format: Option<Format>) -> anyhow::Result<()> {
    let sql = match format {
        Some(f) => matches!(f, Format::Sql),
        None => file.is_none_or(|p| p.extension().is_some_and(|e| e == "sql")),
    };
    let mut res = api.raw(api.http.get(format!("{}{one}/dump?format={}", api.base, if sql { "sql" } else { "sqlite" }))).await?;
    let Some(file) = file else {
        let mut out = tokio::io::stdout();
        while let Some(part) = res.chunk().await? {
            out.write_all(&part).await?;
        }
        return Ok(out.flush().await?);
    };
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let part = tempfile::NamedTempFile::new_in(dir).with_context(|| format!("can't write to {}", dir.display()))?;
    let mut out = tokio::fs::File::from_std(part.reopen()?);
    let mut n = 0;
    while let Some(bytes) = res.chunk().await? {
        n += bytes.len();
        out.write_all(&bytes).await?;
    }
    out.sync_all().await?;
    part.persist(file).with_context(|| format!("can't write {}", file.display()))?;
    println!("wrote {} ({})", file.display(), bytes(n as f64));
    Ok(())
}

/// Whether what was typed is a whole statement: it ends with `;`, and a trigger's with `END;`.
fn whole(sql: &str) -> bool {
    let t = sql.trim_end().to_ascii_lowercase();
    let mut words = t.split_whitespace();
    let trigger = words.next() == Some("create") && words.take(2).any(|w| w == "trigger");
    match t.strip_suffix(';') {
        Some(rest) if trigger => rest.trim_end().ends_with("end"),
        ends => ends.is_some(),
    }
}

async fn shell(api: &Api, id: &str, name: &str, read_only: bool) -> anyhow::Result<()> {
    use rustyline::error::ReadlineError;
    const HELP: &str = "Type SQL, and end it with a semicolon. Each statement is a transaction of its own: BEGIN doesn't reach the next one.\n.tables   the tables and views\n.schema   their SQL\n.quit     leave";
    let one = Product::Sqlite.one(id);
    let mut editor = rustyline::DefaultEditor::new()?;
    println!("{name} ({id}). .help lists the commands.");
    let mut typed = String::new();
    loop {
        // Reading a line blocks: nothing else runs here meanwhile.
        let line = match editor.readline(if typed.is_empty() { "sqlite> " } else { "   ...> " }) {
            Ok(l) => l,
            Err(ReadlineError::Interrupted) => {
                typed.clear();
                continue;
            }
            Err(ReadlineError::Eof) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if typed.is_empty() {
            match line.trim() {
                "" => continue,
                ".quit" | ".exit" => return Ok(()),
                ".help" => {
                    println!("{HELP}");
                    continue;
                }
                cmd @ (".tables" | ".schema") => {
                    match api.get(&format!("{one}/schema")).await {
                        Ok(v) => v["tables"].as_array().into_iter().flatten().for_each(|t| println!("{}", if cmd == ".tables" { s(&t["name"]) } else { format!("{};", s(&t["sql"])) })),
                        Err(e) => eprintln!("{e:#}"),
                    }
                    continue;
                }
                other if other.starts_with('.') => {
                    println!("no command {other}. {HELP}");
                    continue;
                }
                _ => {}
            }
        }
        typed += &line;
        typed.push('\n');
        if !whole(&typed) {
            continue;
        }
        let sql = std::mem::take(&mut typed);
        let _ = editor.add_history_entry(sql.trim_end());
        match api.post(&format!("{one}/query"), json!({ "sql": sql, "read_only": read_only })).await {
            Ok(a) => print_answer(&a),
            Err(e) => eprintln!("{e:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_moments_are_what_they_look_like() {
        let v = ["1", "-2.5", "null", "true", "007", "'1'", "a b", "9223372036854775807"].map(value);
        assert_eq!(json!(v), json!([1, -2.5, null, true, "007", "1", "a b", { "integer": "9223372036854775807" }]));
        assert!((now_ms() - moment("2h").unwrap() - 7_200_000).abs() < 1000);
        assert_eq!(moment("1766700000000").unwrap(), 1_766_700_000_000);
        assert!(moment("1766700000").is_err() && moment("2w").is_err() && moment("x").is_err());
        assert_eq!(cell(&json!("a\u{1b}[2J\nb")), "a [2J b");
    }

    #[test]
    fn a_name_that_several_databases_have_is_none_of_them() {
        let d = |id: &str, name: &str, deleted_ms: Value| json!({ "id": id, "name": name, "deleted_ms": deleted_ms });
        let live = [d("sq-a", "shop", Value::Null), d("sq-b", "shop2", Value::Null)];
        let with_trash = [&live[..], &[d("sq-c", "shop", json!(5)), d("sq-d", "old", json!(5))]].concat();
        let is = |db: &str, of: &[Value]| the_one(db, of.to_vec()).map(|d| d.map(|d| s(&d["id"])));
        assert_eq!(is("shop", &live).unwrap().as_deref(), Some("sq-a"));
        assert_eq!(is("shop", &with_trash).unwrap_err().to_string(), "2 databases are called shop: name one by its id (sq-a; sq-c, deleted)");
        assert_eq!((is("sq-c", &with_trash).unwrap().as_deref(), is("old", &with_trash).unwrap().as_deref()), (Some("sq-c"), Some("sq-d")));
        assert_eq!(is("sho", &with_trash).unwrap(), None);
    }

    /// Whatever can't be told, or isn't one database, deletes none.
    #[tokio::test]
    async fn deleting_for_good_needs_both_lists_and_one_database() {
        use axum::http::{Method, StatusCode, Uri};
        use std::sync::{Arc, Mutex};
        // (What the lists of those there are and of the deleted ones answer, and what was deleted.)
        type Lists = Arc<Mutex<[Option<Value>; 2]>>;
        let (lists, gone) = (Lists::default(), Arc::new(Mutex::new(Vec::<String>::new())));
        let (l, g) = (lists.clone(), gone.clone());
        let app = axum::Router::new().fallback(move |method: Method, uri: Uri| async move {
            if method == Method::DELETE {
                g.lock().unwrap().push(uri.path().replace("/v1/mysql/databases/", ""));
                return (StatusCode::OK, axum::Json(json!({})));
            }
            let deleted = uri.query().unwrap_or_default().contains("deleted=true");
            match &l.lock().unwrap()[deleted as usize] {
                Some(v) => (StatusCode::OK, axum::Json(v.clone())),
                None => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({ "error": "down" }))),
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = Api { base: format!("http://{}", listener.local_addr().unwrap()), http: crate::http().build().unwrap(), key: None, headers: Vec::new(), login: None };
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let d = |id: &str, deleted_ms: Value| json!({ "id": id, "name": "shop", "size_bytes": 5, "deleted_ms": deleted_ms });
        let run = async |there: Option<Value>, deleted: Option<Value>, db: &str, yes: bool| {
            *lists.lock().unwrap() = [there, deleted];
            let r = shared(Product::Mysql, &api, true, Shared::Delete { db: db.into(), forever: true, yes }).await;
            (r.map_err(|e| format!("{e:#}")), std::mem::take(&mut *gone.lock().unwrap()))
        };
        let (none, live, trash) = (json!([]), json!([d("my-a", Value::Null)]), json!([d("my-c", json!(5))]));
        let two = json!([d("my-a", Value::Null), d("my-b", Value::Null)]);
        for (there, deleted, says) in [
            (None, Some(trash.clone()), "down"),
            (Some(live.clone()), None, "down"),
            (Some(none.clone()), None, "down"),
            (Some(two), Some(trash.clone()), "my-a; my-b; my-c, deleted"),
            (Some(live.clone()), Some(trash.clone()), "my-a; my-c, deleted"),
            (Some(none.clone()), Some(none.clone()), "no database called shop"),
        ] {
            let (r, gone) = run(there, deleted, "shop", true).await;
            assert!(r.as_ref().unwrap_err().contains(says) && gone.is_empty(), "{says}: {r:?} {gone:?}");
        }
        // (No terminal, nobody to ask.)
        let (r, gone) = run(Some(none.clone()), Some(trash.clone()), "shop", false).await;
        assert!(r.as_ref().unwrap_err().contains("the mysql database shop (my-c, 5 B, deleted ") && gone.is_empty(), "{r:?} {gone:?}");
        assert_eq!(run(Some(none), Some(trash.clone()), "shop", true).await, (Ok(()), vec!["my-c/trash".to_string()]));
        assert_eq!(run(Some(live), Some(trash), "my-a", true).await, (Ok(()), vec!["my-a".to_string(), "my-a/trash".to_string()]));
    }

    #[test]
    fn a_statement_is_whole_at_its_semicolon_and_a_trigger_at_its_end() {
        assert!(whole("SELECT 1;\n") && !whole("SELECT 1\n"));
        let t = "CREATE TEMP TRIGGER t AFTER INSERT ON a BEGIN DELETE FROM b;";
        assert!(!whole(t) && whole(&format!("{t} END;")));
    }
}
