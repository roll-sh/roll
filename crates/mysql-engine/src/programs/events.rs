//! Events: kept and shown, and never run. A database sleeps while nobody uses it, and a schedule would
//! have to wake it: an event that is enabled is refused, so that nobody waits for one that never comes.

use crate::catalog::programs::Kind;
use crate::catalog::{Event, Made, Schedule};
use crate::ddl;
use crate::names::Name;
use crate::session::Session;
use mysql_parser::{ast, print};
use mysql_types::error::Level;
use mysql_types::{Error, Kind as TypeKind, Result, Type, Value, cast, value};

fn asleep() -> Error {
    Error::unsupported("an enabled event: this database sleeps while nobody uses it, and nothing would wake it for the event's schedule. Create it with DISABLE, or run the statement from a scheduler of your own")
}

fn unknown(n: &Name) -> Error {
    Error::new(1539, format!("Unknown event '{}'", n.name))
}

impl Session {
    pub(super) async fn create_event(&mut self, c: &ast::CreateEvent, body: String) -> Result<()> {
        let n = self.full_name(&c.name)?;
        ddl::check_name(&n.name)?;
        // As SHOW CREATE EVENT writes one, with its definer and ENABLE: a dump's, which is to load whole.
        let dumped = c.definer.is_some() && c.status == Some(ast::EventStatus::Enable);
        if dumped {
            self.warnings.warn(1235, format!("Event '{}' is kept DISABLED: this database sleeps while nobody uses it, and nothing would wake it for the event's schedule", n.name));
        } else if matches!(c.status, None | Some(ast::EventStatus::Enable)) {
            return Err(asleep());
        }
        let (key, _held) = self.lock_program(Kind::Event, &n).await?;
        if self.engine.catalog.event(&key).await?.is_some() {
            let e = Error::new(1537, format!("Event '{}' already exists", n.name));
            if !c.if_not_exists {
                return Err(e);
            }
            self.warnings.push(Level::Note, e.code, e.message);
            return Ok(());
        }
        let schedule = self.schedule(&c.schedule).await?;
        let made = self.made(c.definer.as_ref(), self.collation_of(&n.schema).await?)?;
        let e = Event {
            schema: n.schema, name: n.name, schedule, preserve: c.preserve == Some(true), comment: text(c.comment.as_ref()), body,
            altered: made.created, made, time_zone: self.time_zone(),
        };
        self.put_event(key, Some(&e)).await
    }

    pub(super) async fn alter_event(&mut self, a: &ast::AlterEvent, body: Option<String>) -> Result<()> {
        let n = self.full_name(&a.name)?;
        if a.status == Some(ast::EventStatus::Enable) {
            return Err(asleep());
        }
        let (key, _held) = self.lock_program(Kind::Event, &n).await?;
        let mut e = self.engine.catalog.event(&key).await?.ok_or_else(|| unknown(&n))?;
        if let Some(s) = &a.schedule {
            e.schedule = self.schedule(s).await?;
            e.time_zone = self.time_zone();
        }
        // All of its text is read with one session's settings: a new body brings its own.
        let database = self.collation_of(&n.schema).await?;
        let made = self.made(a.definer.as_ref(), database)?;
        if let Some(b) = body {
            e = Event { body: b, made: Made { created: e.made.created, ..made }, ..e };
        } else {
            e.made.definer = made.definer;
        }
        e.preserve = a.preserve.unwrap_or(e.preserve);
        if a.comment.is_some() {
            e.comment = text(a.comment.as_ref());
        }
        e.altered = self.env().now_utc;
        let Some(to) = a.rename.as_ref().map(|r| self.full_name(r)).transpose()? else { return self.put_event(key, Some(&e)).await };
        ddl::check_name(&to.name)?;
        let (new, _held) = self.lock_program(Kind::Event, &to).await?;
        if new == key || self.engine.catalog.event(&new).await?.is_some() {
            return Err(Error::new(1537, format!("Event '{}' already exists", to.name)));
        }
        (e.schema, e.name) = (to.schema, to.name);
        let mut change = self.engine.catalog.change()?;
        change.put_program::<Event>(key, None).await?;
        change.put_program(new, Some(&e)).await?;
        change.commit().await
    }

    pub(super) async fn drop_event(&mut self, name: &ast::ObjectName, if_exists: bool) -> Result<()> {
        let n = self.full_name(name)?;
        let (key, _held) = self.lock_program(Kind::Event, &n).await?;
        if self.engine.catalog.event(&key).await?.is_none() {
            if !if_exists {
                return Err(unknown(&n));
            }
            self.warnings.push(Level::Note, 1305, format!("Event {} does not exist", n.name));
            return Ok(());
        }
        self.put_event(key, None).await
    }

    async fn put_event(&self, key: Name, e: Option<&Event>) -> Result<()> {
        let mut change = self.engine.catalog.change()?;
        change.put_program(key, e).await?;
        change.commit().await
    }

    fn time_zone(&self) -> String {
        self.vars.text("time_zone").ok().flatten().unwrap_or_else(|| "SYSTEM".into())
    }

    async fn schedule(&mut self, s: &ast::Schedule) -> Result<Schedule> {
        Ok(match s {
            ast::Schedule::At(e) => Schedule::At(self.time("AT", e).await?),
            ast::Schedule::Every { amount, unit, starts, ends } => {
                let (v, ty) = self.values(std::slice::from_ref(amount), &[]).await?.pop().expect("one value");
                let value = value::text(&v, &ty, &self.env().zone).map(|b| String::from_utf8_lossy(&b).into_owned());
                let number = cast::to_i64(&v, &ty, &mut self.env())?;
                let value = value.filter(|_| number > 0).ok_or_else(|| Error::new(1542, "INTERVAL is either not positive or too big"))?;
                let starts = match starts {
                    Some(e) => Some(self.time("STARTS", e).await?),
                    // It begins when it is made.
                    None => Some(self.env().now().text(0)),
                };
                let ends = match ends {
                    Some(e) => Some(self.time("ENDS", e).await?),
                    None => None,
                };
                if ends.as_ref().is_some_and(|e| Some(e) <= starts.as_ref()) {
                    return Err(Error::new(1543, "ENDS is either invalid or before STARTS"));
                }
                Schedule::Every { value, unit: print::unit(*unit).into(), starts, ends }
            }
        })
    }

    /// A time as it's shown.
    async fn time(&mut self, what: &str, e: &ast::Expr) -> Result<String> {
        let (v, ty) = self.values(std::slice::from_ref(e), &[]).await?.pop().expect("one value");
        let to = Type::new(TypeKind::DateTime);
        let mut env = self.env();
        let at = cast::cast(&v, &ty, &to, &mut env)?;
        if at == Value::Null {
            let given = value::text(&v, &ty, &env.zone).map_or("NULL".into(), |b| String::from_utf8_lossy(&b).into_owned());
            return Err(Error::new(1525, format!("Incorrect {what} value: '{given}'")));
        }
        Ok(value::text(&at, &to, &env.zone).map_or(String::new(), |b| String::from_utf8_lossy(&b).into_owned()))
    }
}

fn text(comment: Option<&Vec<u8>>) -> String {
    comment.map_or(String::new(), |c| String::from_utf8_lossy(c).into_owned())
}
