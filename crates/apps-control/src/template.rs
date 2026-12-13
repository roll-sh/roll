//! Services made from a template (docs/apps/README.md, "MySQL", "MongoDB" and "RabbitMQ"; Railway's
//! templates, Render's private services): a database or broker roll has no product for, run as an image service of
//! the project. `POST …/services {template}` fills in the image, run settings and generated
//! variables; the service keeps its template's name, which is what makes it private for good
//! and what a link to it reads ([`Template::link_vars`]).

use crate::{Error, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    /// MySQL 8.4 on a volume, on the project's network only (`<name>.<env>.internal:3306`).
    Mysql,
    /// MongoDB 8 on a volume, on the project's network only (`<name>.<env>.internal:27017`).
    Mongodb,
    /// RabbitMQ 4 on a volume, on the project's network only (`<name>.<env>.internal:5672`, and
    /// its management UI and HTTP API on 15672, never public).
    Rabbitmq,
}

/// The account the data tab reads as ([`Template::reader`]).
pub const READER: &str = "roll_read";

/// The volume's mount: the official image's data directory.
const MYSQL_DATA: &str = "/var/lib/mysql";
/// A consistent dump, written beside the data files before each volume backup.
pub const MYSQL_DUMP: &str = "/var/lib/mysql/roll-dump.sql";
const MONGODB_DATA: &str = "/data/db";
/// RabbitMQ's data directory and its `$HOME`: the node's database, its message stores, and the
/// Erlang cookie it makes on its first start (`.erlang.cookie`, which `rabbitmqctl` in the
/// instance reads; the image links root's to it).
const RABBITMQ_DATA: &str = "/var/lib/rabbitmq";

impl Template {
    pub fn parse(name: &str) -> Result<Template> {
        match name {
            "mysql" => Ok(Template::Mysql),
            "mongodb" => Ok(Template::Mongodb),
            "rabbitmq" => Ok(Template::Rabbitmq),
            _ => Err(Error::BadRequest(format!("template is one of {}", apps_build::templates::TEMPLATES.join(", ")))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Template::Mysql => "mysql",
            Template::Mongodb => "mongodb",
            Template::Rabbitmq => "rabbitmq",
        }
    }

    /// The variable its official image starts without authentication, or not at all, without
    /// (on an empty data directory): an environment of it never runs until it has one
    /// ([`crate::Apps::template_env_off`]).
    pub fn root_password(self) -> &'static str {
        match self {
            Template::Mysql => "MYSQL_ROOT_PASSWORD",
            Template::Mongodb => "MONGO_INITDB_ROOT_PASSWORD",
            Template::Rabbitmq => "RABBITMQ_DEFAULT_PASS",
        }
    }

    /// The port it listens on, on the project's network.
    pub fn port(self) -> u16 {
        match self {
            Template::Mysql => 3306,
            Template::Mongodb => 27017,
            Template::Rabbitmq => 5672,
        }
    }

    /// The image a new service runs, pinned.
    pub fn image(self) -> &'static str {
        apps_build::templates::image(self.name()).expect("a template has an image")
    }

    /// Its run settings, under whatever the request gives. A database (or broker) speaks TCP on the private
    /// network only, never sleeps (a database woken by its first query makes that query wait
    /// for its start, and a frozen server drops its clients' pings), and keeps its data on a
    /// volume backed up daily (the newest seven kept), one writer at a time.
    pub fn run(self) -> Value {
        let data = match self {
            Template::Mysql => MYSQL_DATA,
            Template::Mongodb => MONGODB_DATA,
            Template::Rabbitmq => RABBITMQ_DATA,
        };
        json!({
            "port": self.port(),
            "tcp": true,
            "public": false,
            "min_instances": 1,
            "max_instances": 1,
            "cpu": 1,
            "memory_mb": 1024,
            // The first start initializes the data directory before it listens.
            "health_timeout_s": 300,
            // A clean shutdown flushes InnoDB's (WiredTiger's, RabbitMQ's message stores') writes,
            // so the next start has nothing to recover.
            "drain_s": 60,
            "volume": { "mount": data, "size_gb": 10, "backups": { "every_hours": 24, "keep": 7 } },
        })
    }

    /// Its variables, made now, every one sealed: the official image reads them on its first
    /// start (an empty data directory) to make the database and its user.
    pub fn variables(self) -> Vec<(&'static str, String)> {
        match self {
            Template::Mysql => vec![
                ("MYSQL_ROOT_PASSWORD", crate::model::random(32)),
                ("MYSQL_DATABASE", "app".into()),
                ("MYSQL_USER", "app".into()),
                ("MYSQL_PASSWORD", crate::model::random(32)),
            ],
            // The root user lives in `admin`, for backups and you; links get the app user, made in
            // the app's database with `readWrite` on it once a deploy is live
            // (`Apps::template_app_user`).
            Template::Mongodb => vec![
                ("MONGO_INITDB_ROOT_USERNAME", "root".into()),
                ("MONGO_INITDB_ROOT_PASSWORD", crate::model::random(32)),
                ("MONGO_INITDB_DATABASE", "app".into()),
                ("MONGO_APP_USERNAME", "app".into()),
                ("MONGO_APP_PASSWORD", crate::model::random(32)),
            ],
            // The server makes the default user, an administrator with every permission on the
            // vhost, on its first start (no `guest`), for backups and you; links get the app user,
            // made with no tags and every permission on the vhost once a deploy is live
            // (`Apps::template_app_user`). Its node's data is kept under its node name, which is
            // otherwise the host name, a new one each deploy: `rabbit@localhost` keeps the
            // volume's queues and definitions the node's. The Erlang cookie isn't one of them:
            // the server makes it on the volume (`RABBITMQ_ERLANG_COOKIE` is deprecated).
            Template::Rabbitmq => vec![
                ("RABBITMQ_DEFAULT_USER", "admin".into()),
                ("RABBITMQ_DEFAULT_PASS", crate::model::random(32)),
                ("RABBITMQ_DEFAULT_VHOST", "/".into()),
                ("RABBITMQ_NODENAME", "rabbit@localhost".into()),
                ("RABBITMQ_APP_USERNAME", "app".into()),
                ("RABBITMQ_APP_PASSWORD", crate::model::random(32)),
            ],
        }
    }

    /// The variables the server took on its first start, or that name a user it holds since (its
    /// users and passwords live in its data directory, not in what it's deployed with): a
    /// rollback of the service keeps them as they are now (finding 1 of review 19), so links never
    /// get back a password the server no longer takes.
    pub fn server_held(self) -> &'static [&'static str] {
        match self {
            Template::Mysql => &["MYSQL_ROOT_PASSWORD", "MYSQL_DATABASE", "MYSQL_USER", "MYSQL_PASSWORD", "MYSQL_READ_PASSWORD"],
            Template::Mongodb => &["MONGO_INITDB_ROOT_USERNAME", "MONGO_INITDB_ROOT_PASSWORD", "MONGO_INITDB_DATABASE", "MONGO_APP_USERNAME", "MONGO_APP_PASSWORD", "MONGO_READ_PASSWORD"],
            Template::Rabbitmq => &["RABBITMQ_DEFAULT_USER", "RABBITMQ_DEFAULT_PASS", "RABBITMQ_DEFAULT_VHOST", "RABBITMQ_NODENAME", "RABBITMQ_APP_USERNAME", "RABBITMQ_APP_PASSWORD"],
        }
    }

    /// Whether `run` is one this template's service may have: never public (a TCP service's
    /// public port is on the internet).
    pub fn check_run(self, name: &str, run: &crate::model::Run) -> Result<()> {
        let what = match self {
            Template::Mysql => "MySQL",
            Template::Mongodb => "MongoDB",
            Template::Rabbitmq => "RabbitMQ",
        };
        match run.public {
            true => Err(Error::BadRequest(format!("{name} is a {what} service: it stays on the project's private network (run.public is false); `roll apps proxy` reaches it from your machine"))),
            false => Ok(()),
        }
    }

    /// What a service that links this one gets in `env`, read from its variables there at each
    /// deploy (so a password set anew is in the next deploy): a URL and the parts of it
    /// (MySQL's `DATABASE_URL`, MongoDB's `MONGODB_URL`, RabbitMQ's `AMQP_URL`).
    pub fn link_vars(self, host: &str, port: u16, own: &BTreeMap<String, String>) -> anyhow::Result<Vec<(String, String)>> {
        let get = |k: &str| own.get(k).filter(|v| !v.is_empty()).ok_or_else(|| anyhow::anyhow!("{k} isn't set on it"));
        // Everything but RFC 3986's unreserved characters, as drivers decode a URL's parts.
        const PART: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, PART).to_string();
        match self {
            Template::Mysql => {
                let (user, password, db) = (get("MYSQL_USER")?, get("MYSQL_PASSWORD")?, get("MYSQL_DATABASE")?);
                Ok(vec![
                    ("DATABASE_URL".into(), format!("mysql://{}:{}@{host}:{port}/{}", enc(user), enc(password), enc(db))),
                    ("MYSQL_HOST".into(), host.to_string()),
                    ("MYSQL_PORT".into(), port.to_string()),
                    ("MYSQL_USER".into(), user.clone()),
                    ("MYSQL_PASSWORD".into(), password.clone()),
                    ("MYSQL_DATABASE".into(), db.clone()),
                ])
            }
            // The app user, authenticated against the app's database where it lives; a service made
            // before it had one links root (against `admin`) until its next deploy makes it.
            Template::Mongodb => {
                let db = own.get("MONGO_INITDB_DATABASE").filter(|v| !v.is_empty()).map_or("app", String::as_str);
                let (user, password, auth) = match (get("MONGO_APP_USERNAME"), get("MONGO_APP_PASSWORD")) {
                    (Ok(u), Ok(p)) => (u, p, ""),
                    _ => (get("MONGO_INITDB_ROOT_USERNAME")?, get("MONGO_INITDB_ROOT_PASSWORD")?, "?authSource=admin"),
                };
                Ok(vec![
                    ("MONGODB_URL".into(), format!("mongodb://{}:{}@{host}:{port}/{}{auth}", enc(user), enc(password), enc(db))),
                    ("MONGODB_HOST".into(), host.to_string()),
                    ("MONGODB_PORT".into(), port.to_string()),
                    ("MONGODB_USER".into(), user.clone()),
                    ("MONGODB_PASSWORD".into(), password.clone()),
                    ("MONGODB_DATABASE".into(), db.to_string()),
                ])
            }
            // The vhost is the URL's path, percent-encoded as the AMQP URI spec says (`/` is `%2F`).
            // The app user; a service made before it had one links the administrator until its
            // next deploy makes it.
            Template::Rabbitmq => {
                let (user, password) = match (get("RABBITMQ_APP_USERNAME"), get("RABBITMQ_APP_PASSWORD")) {
                    (Ok(u), Ok(p)) => (u, p),
                    _ => (get("RABBITMQ_DEFAULT_USER")?, get("RABBITMQ_DEFAULT_PASS")?),
                };
                let vhost = own.get("RABBITMQ_DEFAULT_VHOST").filter(|v| !v.is_empty()).map_or("/", String::as_str);
                Ok(vec![
                    ("AMQP_URL".into(), format!("amqp://{}:{}@{host}:{port}/{}", enc(user), enc(password), enc(vhost))),
                    ("RABBITMQ_HOST".into(), host.to_string()),
                    ("RABBITMQ_PORT".into(), port.to_string()),
                    ("RABBITMQ_USER".into(), user.clone()),
                    ("RABBITMQ_PASSWORD".into(), password.clone()),
                    ("RABBITMQ_VHOST".into(), vhost.to_string()),
                ])
            }
        }
    }

    /// A command run in a running instance before its volume is backed up: a consistent copy
    /// (files copied while the server writes can disagree). The password goes in by the
    /// instance's own environment, never on a command line: `MYSQL_PWD` for mysqldump, and
    /// mongodump's prompt read from a pipe (`printf` is the shell's own, so no process has it in
    /// its arguments). MongoDB's is gzipped, and only made when the volume has room for as much
    /// as the database's files take (else it fails saying so, before writing anything); a failed
    /// one leaves no partial file, and the last good one stays until a new one is whole.
    /// It's in the data directory because the volume is the backup: mongod's dbpath is the volume.
    /// RabbitMQ's is its definitions (users and their password hashes, vhosts, permissions,
    /// queues, exchanges, bindings and policies; not messages) from `rabbitmqctl`, which signs
    /// in with the Erlang cookie, so no password is in it at all; readable by root only, and
    /// made only when the volume has room for twice the last one and a MiB.
    pub fn before_backup(self) -> &'static str {
        match self {
            Template::Mysql => concat!(
                "MYSQL_PWD=\"$MYSQL_ROOT_PASSWORD\" mysqldump -uroot --single-transaction --routines --events --triggers --all-databases --set-gtid-purged=OFF ",
                "> /var/lib/mysql/roll-dump.sql.tmp && mv /var/lib/mysql/roll-dump.sql.tmp /var/lib/mysql/roll-dump.sql",
            ),
            Template::Mongodb => concat!(
                "d=/data/db; f=\"$d/roll-dump.archive.gz\"; rm -f \"$f.tmp\"; ",
                "need=$(du -sk --exclude=roll-dump.archive.gz --exclude=roll-dump.archive \"$d\" | cut -f1); free=$(df -Pk \"$d\" | awk 'NR == 2 { print $4 }'); ",
                "if [ \"$free\" -lt \"$need\" ]; then echo \"no room for the dump: $free KiB free on the volume, and the database's files take $need KiB; grow the volume\" >&2; exit 28; fi; ",
                "printf '%s\\n' \"$MONGO_INITDB_ROOT_PASSWORD\" | mongodump --quiet --gzip --username \"$MONGO_INITDB_ROOT_USERNAME\" --authenticationDatabase admin ",
                "--archive=\"$f.tmp\" && mv \"$f.tmp\" \"$f\" && rm -f \"$d/roll-dump.archive\" || { r=$?; rm -f \"$f.tmp\"; exit $r; }",
            ),
            Template::Rabbitmq => concat!(
                "umask 077; d=/var/lib/rabbitmq; f=\"$d/roll-definitions.json\"; rm -f \"$f.tmp\"; ",
                "last=$(du -k \"$f\" 2>/dev/null | cut -f1); need=$(( ${last:-0} * 2 + 1024 )); free=$(df -Pk \"$d\" | awk 'NR == 2 { print $4 }'); ",
                "if [ \"$free\" -lt \"$need\" ]; then echo \"no room for the definitions: $free KiB free on the volume, and they need $need KiB; grow the volume\" >&2; exit 28; fi; ",
                "rabbitmqctl --quiet export_definitions \"$f.tmp\" >/dev/null && mv \"$f.tmp\" \"$f\" || { r=$?; rm -f \"$f.tmp\"; exit $r; }",
            ),
        }
    }

    /// The variables naming the user a link hands out, and its password: what a rotation changes.
    pub fn link_user(self) -> (&'static str, &'static str) {
        match self {
            Template::Mysql => ("MYSQL_USER", "MYSQL_PASSWORD"),
            Template::Mongodb => ("MONGO_APP_USERNAME", "MONGO_APP_PASSWORD"),
            Template::Rabbitmq => ("RABBITMQ_APP_USERNAME", "RABBITMQ_APP_PASSWORD"),
        }
    }

    /// The variables naming the server's administrator (MySQL's is `root`, no variable) and its
    /// password: what the server took on its first start, for backups and you, never a link.
    pub fn admin(self) -> (Option<&'static str>, &'static str) {
        match self {
            Template::Mysql => (None, "MYSQL_ROOT_PASSWORD"),
            Template::Mongodb => (Some("MONGO_INITDB_ROOT_USERNAME"), "MONGO_INITDB_ROOT_PASSWORD"),
            Template::Rabbitmq => (Some("RABBITMQ_DEFAULT_USER"), "RABBITMQ_DEFAULT_PASS"),
        }
    }

    /// The variable holding the password of [`READER`], the account the data tab reads as
    /// (`template_data.rs`); RabbitMQ has no data tab query, and no reader.
    pub fn reader_password(self) -> Option<&'static str> {
        match self {
            Template::Mysql => Some("MYSQL_READ_PASSWORD"),
            Template::Mongodb => Some("MONGO_READ_PASSWORD"),
            Template::Rabbitmq => None,
        }
    }

    /// Run in the running instance as its administrator (the instance's own environment's
    /// password, as [`Template::grant`]'s), with `ROLL_READ_PASSWORD` (MySQL's SQL-quoted in
    /// `ROLL_READ_QUOTED`) in its environment: [`READER`] made, or given that password again, with
    /// nothing but reads, whatever it had before. MySQL's is `'roll_read'@'localhost'` (the
    /// instance's own socket only) with `SELECT, SHOW VIEW` on every schema and at most five
    /// connections (a query that outlives its client can't take the app's): no write, `FILE`, `PROCESS`, `SUPER` or any other
    /// administrative privilege, so a statement the data tab's checks miss still only reads.
    /// MongoDB's is in `admin` with `readAnyDatabase` alone, from 127.0.0.1 only. Run again, it
    /// changes nothing.
    pub fn reader(self) -> Option<&'static str> {
        match self {
            Template::Mysql => Some(concat!(
                "printf \"CREATE USER IF NOT EXISTS 'roll_read'@'localhost' IDENTIFIED BY '%s'; ALTER USER 'roll_read'@'localhost' IDENTIFIED BY '%s' WITH MAX_USER_CONNECTIONS 5; ",
                "REVOKE ALL PRIVILEGES, GRANT OPTION FROM 'roll_read'@'localhost'; GRANT SELECT, SHOW VIEW ON *.* TO 'roll_read'@'localhost';\\n\" \"$ROLL_READ_QUOTED\" \"$ROLL_READ_QUOTED\" ",
                "| MYSQL_PWD=\"$MYSQL_ROOT_PASSWORD\" mysql -uroot",
            )),
            Template::Mongodb => Some(MONGODB_READER),
            Template::Rabbitmq => None,
        }
    }

    /// The name of the app user made for a service that had none: `app`, or `client` where
    /// the administrator is `app` or `app_2` (a RabbitMQ made before links had a user of their
    /// own), so neither it nor the user a rotation swaps it for is ever the administrator.
    pub fn first_app_user(admin: Option<&str>) -> &'static str {
        ["app", "client"].into_iter().find(|u| admin != Some(*u) && admin != Some(Template::next_user(u).as_str())).expect("two names")
    }

    /// Whether the server holds two passwords for one user (MySQL's dual passwords, 8.0.14 on):
    /// a rotation adds the new one and later discards the old. MongoDB and RabbitMQ hold one, so a
    /// rotation makes a second user like the first ([`Template::next_user`]) and later drops the
    /// first.
    pub fn dual(self) -> bool {
        self == Template::Mysql
    }

    /// The user a swap makes in place of `user`: `app` and `app_2` take turns, so the names stay
    /// two (only one rotation's old user waits at a time).
    pub fn next_user(user: &str) -> String {
        match user.strip_suffix("_2") {
            Some(base) if !base.is_empty() => base.to_string(),
            _ => format!("{user}_2"),
        }
    }

    /// A user name a rotation's commands take: letters, digits, `_`, `-` and `.`, as the
    /// templates make them (a name in a MySQL statement is quoted, never escaped).
    pub fn user_ok(user: &str) -> bool {
        (1..=32).contains(&user.len()) && user.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    }

    /// Run in the running instance with `ROLL_USER` and `ROLL_PASSWORD` in its environment (never
    /// on a command line): MySQL's user gets the password beside its current one; MongoDB's and
    /// RabbitMQ's user is made with it (or given it, when a try before made it), with the roles,
    /// tags and permissions `ROLL_OLD_USER` has (none named: MongoDB's `readWrite` on `ROLL_DB`,
    /// RabbitMQ's every permission on `ROLL_VHOST` and no tags).
    /// A MySQL password comes SQL-quoted ([`sql_quoted`]); the server's own credentials are the
    /// instance's environment's, as its dumps' are.
    pub fn grant(self) -> &'static str {
        match self {
            Template::Mysql => concat!(
                "printf \"ALTER USER '%s'@'%%' IDENTIFIED BY '%s' RETAIN CURRENT PASSWORD;\\n\" \"$ROLL_USER\" \"$ROLL_PASSWORD\" ",
                "| MYSQL_PWD=\"$MYSQL_ROOT_PASSWORD\" mysql -uroot",
            ),
            Template::Mongodb => MONGODB_GRANT,
            Template::Rabbitmq => concat!(
                "set -e; tab=$(printf '\\t'); l() { rabbitmqctl --quiet --no-table-headers \"$@\"; }; ",
                "if l list_users | cut -f1 | grep -qxF \"$ROLL_USER\"; then printf '%s' \"$ROLL_PASSWORD\" | rabbitmqctl --quiet change_password \"$ROLL_USER\" >/dev/null; ",
                "else printf '%s' \"$ROLL_PASSWORD\" | rabbitmqctl --quiet add_user \"$ROLL_USER\" >/dev/null; fi; ",
                "tags=$(l list_users | while IFS= read -r x; do [ \"${x%%\"$tab\"*}\" = \"$ROLL_OLD_USER\" ] || continue; t=${x#*\"$tab\"}; t=${t#[}; t=${t%]}; printf '%s' \"$t\" | tr ',' ' '; done); ",
                "rabbitmqctl --quiet set_user_tags \"$ROLL_USER\" $tags >/dev/null; ",
                "if [ -z \"$ROLL_OLD_USER\" ]; then rabbitmqctl --quiet set_permissions -p \"$ROLL_VHOST\" \"$ROLL_USER\" '.*' '.*' '.*' >/dev/null; exit 0; fi; ",
                "l list_user_permissions \"$ROLL_OLD_USER\" | while IFS= read -r x; do v=${x%%\"$tab\"*}; r=${x#*\"$tab\"}; c=${r%%\"$tab\"*}; r=${r#*\"$tab\"}; w=${r%%\"$tab\"*}; r=${r#*\"$tab\"}; ",
                "rabbitmqctl --quiet set_permissions -p \"$v\" \"$ROLL_USER\" \"$c\" \"$w\" \"$r\" >/dev/null; done",
            ),
        }
    }

    /// Run once nothing holds the old password: MySQL's `ROLL_USER` keeps only its new one;
    /// MongoDB's and RabbitMQ's `ROLL_DROP_USER` is dropped (none: nothing to do). Run again, it
    /// changes nothing.
    pub fn revoke(self) -> &'static str {
        match self {
            Template::Mysql => "printf \"ALTER USER '%s'@'%%' DISCARD OLD PASSWORD;\\n\" \"$ROLL_USER\" | MYSQL_PWD=\"$MYSQL_ROOT_PASSWORD\" mysql -uroot",
            Template::Mongodb => MONGODB_DROP,
            Template::Rabbitmq => "if rabbitmqctl --quiet --no-table-headers list_users | cut -f1 | grep -qxF \"$ROLL_DROP_USER\"; then rabbitmqctl --quiet delete_user \"$ROLL_DROP_USER\" >/dev/null; fi",
        }
    }

    /// Run after its volume was restored (a backup from before a rotation, or another
    /// environment's): the server's administrator and link user given the variables' passwords,
    /// so the variables and the server agree again. Signs in as the administrator with
    /// `ROLL_ROOT_PASSWORD` (the variables'), else `ROLL_SOURCE_ROOT_*` (the backup's
    /// environment's); RabbitMQ's `rabbitmqctl` signs in with the Erlang cookie on the volume.
    /// `ROLL_USER` (none: the administrator alone) gets `ROLL_PASSWORD`, beside the one it had
    /// when `ROLL_KEEP_OLD` is 1 (a rotation's old password still waits: MySQL's dual
    /// passwords). A MySQL password comes SQL-quoted ([`sql_quoted`]) in `ROLL_ROOT_QUOTED` and
    /// `ROLL_PASSWORD`.
    pub fn converge(self) -> &'static str {
        match self {
            Template::Mysql => concat!(
                "ok() { MYSQL_PWD=\"$1\" mysql -uroot -e 'SELECT 1' >/dev/null 2>&1; }; ",
                "if ok \"$ROLL_ROOT_PASSWORD\"; then p=$ROLL_ROOT_PASSWORD; elif [ -n \"$ROLL_SOURCE_ROOT_PASSWORD\" ] && ok \"$ROLL_SOURCE_ROOT_PASSWORD\"; then p=$ROLL_SOURCE_ROOT_PASSWORD; ",
                "else echo \"root signs in with neither the environment's MYSQL_ROOT_PASSWORD nor the backup's environment's\" >&2; exit 1; fi; ",
                "{ printf \"ALTER USER 'root'@'localhost' IDENTIFIED BY '%s'; ALTER USER IF EXISTS 'root'@'%%' IDENTIFIED BY '%s';\\n\" \"$ROLL_ROOT_QUOTED\" \"$ROLL_ROOT_QUOTED\"; ",
                // (A server already holding the new password as the user's own keeps it: `RETAIN`
                // there would make that the old one and drop the one the rotation still waits on.)
                "if [ -z \"$ROLL_USER\" ]; then :; elif [ \"$ROLL_KEEP_OLD\" = 1 ]; then MYSQL_PWD=\"$ROLL_PASSWORD_RAW\" mysql -u\"$ROLL_USER\" -e 'SELECT 1' >/dev/null 2>&1 || ",
                "printf \"ALTER USER '%s'@'%%' IDENTIFIED BY '%s' RETAIN CURRENT PASSWORD;\\n\" \"$ROLL_USER\" \"$ROLL_PASSWORD\"; ",
                "else printf \"ALTER USER '%s'@'%%' IDENTIFIED BY '%s'; ALTER USER '%s'@'%%' DISCARD OLD PASSWORD;\\n\" \"$ROLL_USER\" \"$ROLL_PASSWORD\" \"$ROLL_USER\"; fi; } ",
                "| MYSQL_PWD=\"$p\" mysql -uroot",
            ),
            Template::Mongodb => MONGODB_CONVERGE,
            Template::Rabbitmq => concat!(
                "set -e; u() { if rabbitmqctl --quiet --no-table-headers list_users | cut -f1 | grep -qxF \"$1\"; then printf '%s' \"$2\" | rabbitmqctl --quiet change_password \"$1\" >/dev/null; ",
                "else printf '%s' \"$2\" | rabbitmqctl --quiet add_user \"$1\" >/dev/null; fi; rabbitmqctl --quiet set_permissions -p \"$ROLL_VHOST\" \"$1\" '.*' '.*' '.*' >/dev/null; }; ",
                "u \"$ROLL_ROOT_USER\" \"$ROLL_ROOT_PASSWORD\"; rabbitmqctl --quiet set_user_tags \"$ROLL_ROOT_USER\" administrator >/dev/null; ",
                "if [ -n \"$ROLL_USER\" ] && [ \"$ROLL_USER\" != \"$ROLL_ROOT_USER\" ]; then u \"$ROLL_USER\" \"$ROLL_PASSWORD\"; rabbitmqctl --quiet set_user_tags \"$ROLL_USER\" >/dev/null; fi",
            ),
        }
    }

    /// A grant undone (its new value wasn't stored): MySQL's `ROLL_USER` back to `ROLL_OLD_PASSWORD`
    /// alone; a swap's new user (`ROLL_DROP_USER`) dropped, as [`Template::revoke`] drops one.
    pub fn undo(self) -> &'static str {
        match self {
            Template::Mysql => concat!(
                "printf \"ALTER USER '%s'@'%%' IDENTIFIED BY '%s' RETAIN CURRENT PASSWORD; ALTER USER '%s'@'%%' DISCARD OLD PASSWORD;\\n\" \"$ROLL_USER\" \"$ROLL_OLD_PASSWORD\" \"$ROLL_USER\" ",
                "| MYSQL_PWD=\"$MYSQL_ROOT_PASSWORD\" mysql -uroot",
            ),
            Template::Mongodb | Template::Rabbitmq => self.revoke(),
        }
    }
}

/// `body` run by mongosh as root (the instance's own `MONGO_INITDB_ROOT_*`), signed in from its
/// script so no password is in its arguments; `d` is `ROLL_DB`.
macro_rules! mongosh {
    ($body:literal) => {
        concat!(
            "mongosh --quiet --norc mongodb://127.0.0.1:27017/admin --eval '
const e = process.env;
db.getSiblingDB(\"admin\").auth(e.MONGO_INITDB_ROOT_USERNAME, e.MONGO_INITDB_ROOT_PASSWORD);
const d = db.getSiblingDB(e.ROLL_DB);
",
            $body,
            "'"
        )
    };
}

const MONGODB_GRANT: &str = mongosh!(
    "const was = e.ROLL_OLD_USER ? d.getUser(e.ROLL_OLD_USER) : null;
if (d.getUser(e.ROLL_USER)) d.updateUser(e.ROLL_USER, { pwd: e.ROLL_PASSWORD });
else d.createUser({ user: e.ROLL_USER, pwd: e.ROLL_PASSWORD, roles: was ? was.roles : [{ role: \"readWrite\", db: e.ROLL_DB }] });
"
);

/// [`Template::converge`]'s: root signed in with this environment's password, else the backup's
/// environment's, then given this environment's; the app user as [`MONGODB_GRANT`] makes it.
const MONGODB_CONVERGE: &str = "mongosh --quiet --norc mongodb://127.0.0.1:27017/admin --eval '
const e = process.env;
const a = db.getSiblingDB(\"admin\");
let ok = false;
for (const [u, p] of [[e.ROLL_ROOT_USER, e.ROLL_ROOT_PASSWORD], [e.ROLL_SOURCE_ROOT_USER, e.ROLL_SOURCE_ROOT_PASSWORD]]) {
  if (ok || !u || !p) continue;
  try { const r = a.auth(u, p); ok = r === 1 || r === true || (r && r.ok === 1); } catch (x) {}
}
if (!ok) throw new Error(\"root signs in with neither the environment password nor the one of the backup environment\");
if (a.getUser(e.ROLL_ROOT_USER)) a.updateUser(e.ROLL_ROOT_USER, { pwd: e.ROLL_ROOT_PASSWORD });
else a.createUser({ user: e.ROLL_ROOT_USER, pwd: e.ROLL_ROOT_PASSWORD, roles: [{ role: \"root\", db: \"admin\" }] });
if (e.ROLL_USER) {
const d = db.getSiblingDB(e.ROLL_DB);
const was = e.ROLL_OLD_USER ? d.getUser(e.ROLL_OLD_USER) : null;
if (d.getUser(e.ROLL_USER)) d.updateUser(e.ROLL_USER, { pwd: e.ROLL_PASSWORD });
else d.createUser({ user: e.ROLL_USER, pwd: e.ROLL_PASSWORD, roles: was ? was.roles : [{ role: \"readWrite\", db: e.ROLL_DB }] });
}
'";

const MONGODB_READER: &str = mongosh!(
    "const a = db.getSiblingDB(\"admin\");
const spec = { pwd: e.ROLL_READ_PASSWORD, roles: [{ role: \"readAnyDatabase\", db: \"admin\" }], authenticationRestrictions: [{ clientSource: [\"127.0.0.1\", \"::1\"] }] };
if (a.getUser(\"roll_read\")) a.updateUser(\"roll_read\", spec);
else a.createUser({ user: \"roll_read\", ...spec });
"
);

const MONGODB_DROP: &str = mongosh!("if (e.ROLL_DROP_USER && d.getUser(e.ROLL_DROP_USER)) d.dropUser(e.ROLL_DROP_USER);\n");

/// `s` inside a MySQL single-quoted string (the server's default `sql_mode`, where `\` escapes).
pub fn sql_quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "''")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mysql_link_is_a_url_with_its_parts() {
        let own: BTreeMap<String, String> = [("MYSQL_USER", "app"), ("MYSQL_PASSWORD", "p@ss/word"), ("MYSQL_DATABASE", "app")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let v: BTreeMap<String, String> = Template::Mysql.link_vars("db.production.internal", 3306, &own).unwrap().into_iter().collect();
        assert_eq!(v["DATABASE_URL"], "mysql://app:p%40ss%2Fword@db.production.internal:3306/app");
        assert_eq!(v["MYSQL_PASSWORD"], "p@ss/word");
        assert!(Template::Mysql.link_vars("h", 3306, &BTreeMap::new()).is_err());
        let run = crate::model::Run::default().merged(Some(&Template::Mysql.run())).unwrap();
        assert!(run.tcp && !run.public && run.volume.is_some());
        assert!(Template::Mysql.image().contains("@sha256:"));
    }

    #[test]
    fn a_mongodb_link_is_the_app_user_and_root_only_before_it_had_one() {
        let mut own: BTreeMap<String, String> = [("MONGO_INITDB_ROOT_USERNAME", "root"), ("MONGO_INITDB_ROOT_PASSWORD", "p@ss/w:rd"), ("MONGO_INITDB_DATABASE", "app")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let v: BTreeMap<String, String> = Template::Mongodb.link_vars("db.production.internal", 27017, &own).unwrap().into_iter().collect();
        assert_eq!(v["MONGODB_URL"], "mongodb://root:p%40ss%2Fw%3Ard@db.production.internal:27017/app?authSource=admin");
        own.extend([("MONGO_APP_USERNAME".to_string(), "app_2".to_string()), ("MONGO_APP_PASSWORD".to_string(), "s3cr:t".to_string())]);
        let v: BTreeMap<String, String> = Template::Mongodb.link_vars("db.production.internal", 27017, &own).unwrap().into_iter().collect();
        assert_eq!(v["MONGODB_URL"], "mongodb://app_2:s3cr%3At@db.production.internal:27017/app");
        assert_eq!((v["MONGODB_USER"].as_str(), v["MONGODB_PASSWORD"].as_str()), ("app_2", "s3cr:t"));
        assert_eq!((Template::next_user("app"), Template::next_user("app_2")), ("app_2".to_string(), "app".to_string()));
        assert_eq!(sql_quoted(r"it's\"), r"it''s\\");
    }

    #[test]
    fn a_rabbitmq_link_is_an_amqp_url_with_its_vhost_encoded() {
        let own: BTreeMap<String, String> = [("RABBITMQ_DEFAULT_USER", "app"), ("RABBITMQ_DEFAULT_PASS", "p@ss/w:rd"), ("RABBITMQ_DEFAULT_VHOST", "/")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let v: BTreeMap<String, String> = Template::Rabbitmq.link_vars("mq.production.internal", 5672, &own).unwrap().into_iter().collect();
        assert_eq!(v["AMQP_URL"], "amqp://app:p%40ss%2Fw%3Ard@mq.production.internal:5672/%2F");
        assert_eq!((v["RABBITMQ_VHOST"].as_str(), v["RABBITMQ_PASSWORD"].as_str()), ("/", "p@ss/w:rd"));
        // A new one's links get the app user, never the administrator.
        let own: BTreeMap<String, String> = Template::Rabbitmq.variables().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        let v: BTreeMap<String, String> = Template::Rabbitmq.link_vars("mq.production.internal", 5672, &own).unwrap().into_iter().collect();
        assert_eq!((v["RABBITMQ_USER"].as_str(), own["RABBITMQ_DEFAULT_USER"].as_str()), ("app", "admin"));
        assert_eq!((Template::first_app_user(Some("admin")), Template::first_app_user(Some("app")), Template::first_app_user(Some("app_2"))), ("app", "client", "client"));
        for t in [Template::Mysql, Template::Mongodb, Template::Rabbitmq] {
            assert!(t.variables().iter().all(|(k, _)| t.server_held().contains(k)), "{t:?}: a rollback keeps what the server holds");
        }
    }
}
