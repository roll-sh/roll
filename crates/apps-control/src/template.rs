//! Services made from a template (docs/apps/README.md, "MySQL" and "MongoDB"; Railway's templates,
//! Render's private services): a database roll has no product for, run as an image service of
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
}

/// The volume's mount: the official image's data directory.
const MYSQL_DATA: &str = "/var/lib/mysql";
/// A consistent dump, written beside the data files before each volume backup.
pub const MYSQL_DUMP: &str = "/var/lib/mysql/roll-dump.sql";
const MONGODB_DATA: &str = "/data/db";

impl Template {
    pub fn parse(name: &str) -> Result<Template> {
        match name {
            "mysql" => Ok(Template::Mysql),
            "mongodb" => Ok(Template::Mongodb),
            _ => Err(Error::BadRequest(format!("template is one of {}", apps_build::templates::TEMPLATES.join(", ")))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Template::Mysql => "mysql",
            Template::Mongodb => "mongodb",
        }
    }

    /// The port it listens on, on the project's network.
    pub fn port(self) -> u16 {
        match self {
            Template::Mysql => 3306,
            Template::Mongodb => 27017,
        }
    }

    /// The image a new service runs, pinned.
    pub fn image(self) -> &'static str {
        apps_build::templates::image(self.name()).expect("a template has an image")
    }

    /// Its run settings, under whatever the request gives. A database speaks TCP on the private
    /// network only, never sleeps (a database woken by its first query makes that query wait
    /// for its start, and a frozen server drops its clients' pings), and keeps its data on a
    /// volume backed up daily (the newest seven kept), one writer at a time.
    pub fn run(self) -> Value {
        let data = match self {
            Template::Mysql => MYSQL_DATA,
            Template::Mongodb => MONGODB_DATA,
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
            // A clean shutdown flushes InnoDB's (WiredTiger's) writes, so the next start has
            // nothing to recover.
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
            // The root user lives in `admin`; the URL's database is the app's.
            Template::Mongodb => vec![
                ("MONGO_INITDB_ROOT_USERNAME", "root".into()),
                ("MONGO_INITDB_ROOT_PASSWORD", crate::model::random(32)),
                ("MONGO_INITDB_DATABASE", "app".into()),
            ],
        }
    }

    /// Whether `run` is one this template's service may have: never public (a TCP service's
    /// public port is on the internet).
    pub fn check_run(self, name: &str, run: &crate::model::Run) -> Result<()> {
        let what = match self {
            Template::Mysql => "MySQL",
            Template::Mongodb => "MongoDB",
        };
        match run.public {
            true => Err(Error::BadRequest(format!("{name} is a {what} service: it stays on the project's private network (run.public is false); `roll apps proxy` reaches it from your machine"))),
            false => Ok(()),
        }
    }

    /// What a service that links this one gets in `env`, read from its variables there at each
    /// deploy (so a password set anew is in the next deploy): a URL and the parts of it
    /// (MySQL's `DATABASE_URL`, MongoDB's `MONGODB_URL`).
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
            // The root user, authenticated against `admin` where the image made it.
            Template::Mongodb => {
                let (user, password) = (get("MONGO_INITDB_ROOT_USERNAME")?, get("MONGO_INITDB_ROOT_PASSWORD")?);
                let db = own.get("MONGO_INITDB_DATABASE").filter(|v| !v.is_empty()).map_or("app", String::as_str);
                Ok(vec![
                    ("MONGODB_URL".into(), format!("mongodb://{}:{}@{host}:{port}/{}?authSource=admin", enc(user), enc(password), enc(db))),
                    ("MONGODB_HOST".into(), host.to_string()),
                    ("MONGODB_PORT".into(), port.to_string()),
                    ("MONGODB_USER".into(), user.clone()),
                    ("MONGODB_PASSWORD".into(), password.clone()),
                    ("MONGODB_DATABASE".into(), db.to_string()),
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
        }
    }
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
    fn a_mongodb_link_is_a_url_against_admin() {
        let own: BTreeMap<String, String> = [("MONGO_INITDB_ROOT_USERNAME", "root"), ("MONGO_INITDB_ROOT_PASSWORD", "p@ss/w:rd"), ("MONGO_INITDB_DATABASE", "app")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let v: BTreeMap<String, String> = Template::Mongodb.link_vars("db.production.internal", 27017, &own).unwrap().into_iter().collect();
        assert_eq!(v["MONGODB_URL"], "mongodb://root:p%40ss%2Fw%3Ard@db.production.internal:27017/app?authSource=admin");
        assert_eq!((v["MONGODB_PORT"].as_str(), v["MONGODB_PASSWORD"].as_str()), ("27017", "p@ss/w:rd"));
    }
}
