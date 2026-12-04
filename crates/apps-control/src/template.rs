//! Services made from a template (docs/apps/README.md, "MySQL"; Railway's MySQL template,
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
}

/// The volume's mount: the official image's data directory.
const MYSQL_DATA: &str = "/var/lib/mysql";
/// A consistent dump, written beside the data files before each volume backup.
pub const MYSQL_DUMP: &str = "/var/lib/mysql/roll-dump.sql";

impl Template {
    pub fn parse(name: &str) -> Result<Template> {
        match name {
            "mysql" => Ok(Template::Mysql),
            _ => Err(Error::BadRequest(format!("template is one of {}", apps_build::templates::TEMPLATES.join(", ")))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Template::Mysql => "mysql",
        }
    }

    /// The image a new service runs, pinned.
    pub fn image(self) -> &'static str {
        apps_build::templates::image(self.name()).expect("a template has an image")
    }

    /// Its run settings, under whatever the request gives. MySQL speaks TCP on the private
    /// network only, never sleeps (a database woken by its first query makes that query wait
    /// for InnoDB's start, and a frozen mysqld drops its clients' pings), and keeps its data on a
    /// volume backed up daily (the newest seven kept), one writer at a time.
    pub fn run(self) -> Value {
        match self {
            Template::Mysql => json!({
                "port": 3306,
                "tcp": true,
                "public": false,
                "min_instances": 1,
                "max_instances": 1,
                "cpu": 1,
                "memory_mb": 1024,
                // The first start initializes the data directory before it listens.
                "health_timeout_s": 300,
                // A clean shutdown flushes InnoDB, so the next start has nothing to recover.
                "drain_s": 60,
                "volume": { "mount": MYSQL_DATA, "size_gb": 10, "backups": { "every_hours": 24, "keep": 7 } },
            }),
        }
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
        }
    }

    /// Whether `run` is one this template's service may have: never public (a TCP service's
    /// public port is on the internet).
    pub fn check_run(self, name: &str, run: &crate::model::Run) -> Result<()> {
        match self {
            Template::Mysql if run.public => Err(Error::BadRequest(format!("{name} is a MySQL service: it stays on the project's private network (run.public is false); `roll apps proxy` reaches it from your machine"))),
            Template::Mysql => Ok(()),
        }
    }

    /// What a service that links this one gets in `env`, read from its variables there at each
    /// deploy (so a password set anew is in the next deploy): `DATABASE_URL` and the parts of it.
    pub fn link_vars(self, host: &str, port: u16, own: &BTreeMap<String, String>) -> anyhow::Result<Vec<(String, String)>> {
        match self {
            Template::Mysql => {
                let get = |k: &str| own.get(k).filter(|v| !v.is_empty()).ok_or_else(|| anyhow::anyhow!("{k} isn't set on it"));
                let (user, password, db) = (get("MYSQL_USER")?, get("MYSQL_PASSWORD")?, get("MYSQL_DATABASE")?);
                // Everything but RFC 3986's unreserved characters, as drivers decode a URL's parts.
                const PART: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
                let enc = |s: &str| percent_encoding::utf8_percent_encode(s, PART).to_string();
                Ok(vec![
                    ("DATABASE_URL".into(), format!("mysql://{}:{}@{host}:{port}/{}", enc(user), enc(password), enc(db))),
                    ("MYSQL_HOST".into(), host.to_string()),
                    ("MYSQL_PORT".into(), port.to_string()),
                    ("MYSQL_USER".into(), user.clone()),
                    ("MYSQL_PASSWORD".into(), password.clone()),
                    ("MYSQL_DATABASE".into(), db.clone()),
                ])
            }
        }
    }

    /// A command run in a running instance before its volume is backed up: a consistent copy
    /// (files copied while mysqld writes can disagree). The password goes in by the instance's
    /// own environment, never on a command line.
    pub fn before_backup(self) -> &'static str {
        match self {
            Template::Mysql => concat!(
                "MYSQL_PWD=\"$MYSQL_ROOT_PASSWORD\" mysqldump -uroot --single-transaction --routines --events --triggers --all-databases --set-gtid-purged=OFF ",
                "> /var/lib/mysql/roll-dump.sql.tmp && mv /var/lib/mysql/roll-dump.sql.tmp /var/lib/mysql/roll-dump.sql",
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
}
