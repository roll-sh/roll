//! rv-wire's fifth look, what `logins.rs` doesn't have of it: which account wins, and what came with the fixes.
//! Each test says what should hold.

mod common;

use common::{Node, Shared};
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use mysql_engine::{LoginRecord, Verifier};
use std::time::Duration;

const ONE: &str = "Tr1cky-enough-words";
const TWO: &str = "An0ther-long-password";

fn code(e: mysql_async::Error) -> u16 {
    match e {
        mysql_async::Error::Server(e) => e.code,
        e => panic!("{e}"),
    }
}

async fn login(n: &Node, id: &str, user: &str, password: &str) -> Result<Conn, u16> {
    n.connect(&format!("mysql://{user}.{id}:{password}@127.0.0.1:{}/app", n.port)).await.map_err(code)
}

/// "`LoginRecord::choose` takes the narrowest host that fits", in whatever order the catalog has them.
#[test]
fn of_two_networks_the_narrower_is_the_accounts_in_any_order() {
    let record = |host: &str| LoginRecord { id: 1, user: "u".into(), host: host.into(), verifier: Verifier::None, locked: false, require_tls: false, max_connections: 0 };
    let from = "10.1.2.3".parse().unwrap();
    let mut wrong = vec![];
    for (narrow, wide) in [("10.1.0.0/16", "10.0.0.0/8"), ("10.1.2.0/255.255.255.0", "10.1.0.0/255.255.0.0"), ("10.1.2.0/24", "0.0.0.0/0")] {
        for all in [[record(narrow), record(wide)], [record(wide), record(narrow)]] {
            let got = LoginRecord::choose(&all, from).unwrap().host.clone();
            if got != narrow {
                wrong.push(format!("{got} before {narrow}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The same through the whole of it: a network that is shut out stays out.
#[tokio::test(flavor = "multi_thread")]
async fn a_locked_network_isnt_let_in_by_a_wider_one() {
    let shared = Shared::new("rv5_net");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    admin.query_drop(format!("CREATE USER c@'0.0.0.0/0' IDENTIFIED BY '{ONE}'")).await.unwrap();
    admin.query_drop(format!("CREATE USER c@'127.0.0.0/8' IDENTIFIED BY '{ONE}' ACCOUNT LOCK")).await.unwrap();
    admin.query_drop("GRANT SELECT ON app.* TO c@'0.0.0.0/0'").await.unwrap();
    let got = match login(&n, &id, "c", ONE).await {
        Ok(mut c) => format!("in, as {}", c.query_first::<String, _>("SELECT CURRENT_USER()").await.unwrap().unwrap()),
        Err(e) => e.to_string(),
    };
    println!("127.0.0.0/8 is locked and 0.0.0.0/0 isn't: a client at 127.0.0.1 is {got}");
    assert_eq!(got, "1045");
}

/// `/0` is everybody, as `%` is: a narrower host goes before it, however that is written.
#[test]
fn everybody_comes_last_however_it_is_written() {
    let record = |host: &str| LoginRecord { id: 1, user: "u".into(), host: host.into(), verifier: Verifier::None, locked: false, require_tls: false, max_connections: 0 };
    let mut wrong = vec![];
    for narrow in ["10.1.2.3", "10.0.0.0/8", "10.1.2.3/255.255.255.255", "10.0.0.0/255.0.0.0", "10.1.%"] {
        for all in ["0.0.0.0/0", "0.0.0.0/0.0.0.0"] {
            let both = [record(narrow), record(all)];
            let got = LoginRecord::choose(&both, "10.1.2.3".parse().unwrap()).unwrap().host.clone();
            if got != narrow {
                wrong.push(format!("{got} before {narrow}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The API made `clerk` and the engine hasn't read it yet: a user of SQL's isn't renamed to that name.
#[tokio::test(flavor = "multi_thread")]
async fn a_rename_doesnt_take_a_name_the_api_has() {
    use mysql_engine::Directory;
    let shared = Shared::new("rv5_rename");
    let n = shared.node("test", None).await;
    let (id, _) = n.create("shop").await;
    let sql = mysql_control::users::Logins { users: n.mysql.users.clone(), db: id.clone() };
    let record = |user: &str, host: &str| LoginRecord { id: 77, user: user.into(), host: host.into(), verifier: Verifier::Unchanged, locked: false, require_tls: false, max_connections: 0 };
    sql.put(record("mine", "10.%")).await.unwrap();
    n.mysql.users.create(&id, "clerk", mysql_control::users::Access::Full).unwrap();
    let renamed = sql.put(record("clerk", "10.%")).await.map_err(|e| e.code);
    println!("mine@10.% becomes clerk@10.%: {renamed:?}");
    assert_eq!(renamed, Err(1396));
}

/// The same from a procedure of theirs, and prepared.
#[tokio::test(flavor = "multi_thread")]
async fn who_changes_their_own_password_in_any_way_stays() {
    let shared = Shared::new("rv5_own_ways");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    let mut got = vec![];
    for (user, before, sql) in [
        ("one", format!("CREATE PROCEDURE again() ALTER USER USER() IDENTIFIED BY '{TWO}'"), "CALL again()"),
        ("two", format!("PREPARE p FROM \"SET PASSWORD = '{TWO}'\""), "EXECUTE p"),
    ] {
        admin.query_drop(format!("CREATE USER {user} IDENTIFIED BY '{ONE}'")).await.unwrap();
        admin.query_drop(format!("GRANT ALL ON app.* TO {user}")).await.unwrap();
        let mut c = login(&n, &id, user, ONE).await.unwrap();
        let ready = c.query_drop(before).await.map_err(code);
        let done = c.query_drop(sql).await.map_err(code);
        tokio::time::sleep(Duration::from_millis(900)).await;
        got.push((sql, ready, done, c.query_drop("SELECT 1 + 1").await.map_err(|e| e.to_string())));
    }
    println!("{got:#?}");
    assert!(got.iter().all(|g| g.1.is_err() || g.2.is_err() || g.3.is_ok()), "{got:?}");
}
