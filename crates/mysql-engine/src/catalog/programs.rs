//! Stored programs as the catalog keeps them: their text, and beside it everything of the session
//! that made them which changes what the text means. They run with that, never with their caller's.

use super::{StoredType, View};
use crate::names::Name;
use crate::programs::Program;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::{Arc, OnceLock};

/// What a text was read with when it was made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Made {
    /// `user@host`
    pub definer: String,
    pub sql_mode: String,
    /// `character_set_client`
    pub client: String,
    /// `collation_connection`
    pub connection: String,
    /// The collation of its database.
    pub database: String,
    /// Microseconds since 1970, UTC.
    pub created: i64,
}

impl Default for Made {
    /// Of a definition that was stored before these were kept.
    fn default() -> Made {
        let collation = "utf8mb4_0900_ai_ci".to_string();
        Made {
            definer: "root@%".into(), sql_mode: crate::vars::MODE.into(), client: "utf8mb4".into(), connection: collation.clone(), database: collation, created: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowEvent {
    Insert,
    Update,
    Delete,
}

impl RowEvent {
    pub fn sql(self) -> &'static str {
        match self {
            RowEvent::Insert => "INSERT",
            RowEvent::Update => "UPDATE",
            RowEvent::Delete => "DELETE",
        }
    }
}

/// A trigger, kept in its table's definition: it goes where the table goes. Those of one time and
/// event run in the order they stand there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trigger {
    pub name: String,
    /// BEFORE; without it, AFTER.
    pub before: bool,
    pub event: RowEvent,
    pub body: String,
    pub made: Made,
    #[serde(skip)]
    pub program: Compiled,
}

/// A procedure or a function.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Routine {
    pub schema: String,
    pub name: String,
    pub params: Vec<Param>,
    /// What stood between its parentheses.
    pub params_text: String,
    /// A function's; a procedure has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<StoredType>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deterministic: bool,
    /// `CONTAINS SQL`, `NO SQL`, `READS SQL DATA`, `MODIFIES SQL DATA`
    pub data: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub invoker: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    pub body: String,
    pub made: Made,
    /// As [`Made::created`].
    pub altered: i64,
    #[serde(skip)]
    pub program: Compiled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub mode: ParamMode,
    pub name: String,
    pub ty: StoredType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamMode {
    In,
    Out,
    InOut,
}

impl ParamMode {
    pub fn sql(self) -> &'static str {
        match self {
            ParamMode::In => "IN",
            ParamMode::Out => "OUT",
            ParamMode::InOut => "INOUT",
        }
    }
}

impl Routine {
    pub fn kind(&self) -> Kind {
        if self.returns.is_some() { Kind::Function } else { Kind::Procedure }
    }

    /// `test.f`, as errors name it.
    pub fn full_name(&self) -> String {
        format!("{}.{}", self.schema, self.name)
    }
}

/// `CREATE EVENT`: kept and shown, never run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub schema: String,
    pub name: String,
    pub schedule: Schedule,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserve: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    pub body: String,
    pub made: Made,
    pub altered: i64,
    pub time_zone: String,
}

/// Times are as they are shown: `2030-01-01 00:00:00`, in the event's time zone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Schedule {
    At(String),
    /// The unit as SQL has it: `DAY_HOUR`.
    Every { value: String, unit: String, starts: Option<String>, ends: Option<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Procedure,
    Function,
    Event,
    /// Of triggers only the names are locked: they are in their tables.
    Trigger,
}

impl Kind {
    pub fn sql(self) -> &'static str {
        match self {
            Kind::Procedure => "PROCEDURE",
            Kind::Function => "FUNCTION",
            Kind::Event => "EVENT",
            Kind::Trigger => "TRIGGER",
        }
    }

    /// Its name among those of tables, for locks and keys: they are other names than a table's, and
    /// the same in any case. (Nothing a client can name has a NUL in it.)
    pub fn name(self, schema: &str, name: &str) -> Name {
        let mark = match self {
            Kind::Procedure => 'p',
            Kind::Function => 'f',
            Kind::Event => 'e',
            Kind::Trigger => 't',
        };
        Name { schema: schema.into(), name: format!("\0{mark}{}", name.to_lowercase()) }
    }
}

/// A name [`Kind::name`] made of a function.
pub fn is_function(n: &Name) -> bool {
    n.name.starts_with("\0f")
}

impl View {
    /// The session it was made with.
    pub fn made(&self) -> Made {
        Made { definer: self.definer.clone(), sql_mode: self.sql_mode.clone(), client: self.client.clone(), connection: self.connection.clone(), ..Made::default() }
    }
}

/// What a text was compiled to, the first time it ran: every copy of its definition shares it.
#[derive(Clone, Default)]
pub struct Compiled(Arc<OnceLock<Arc<Program>>>);

impl Compiled {
    pub fn get(&self, make: impl FnOnce() -> Result<Program, mysql_types::Error>) -> Result<Arc<Program>, mysql_types::Error> {
        if let Some(p) = self.0.get() {
            return Ok(p.clone());
        }
        let made = Arc::new(make()?);
        Ok(self.0.get_or_init(|| made).clone())
    }
}

impl PartialEq for Compiled {
    /// It is made of what stands beside it.
    fn eq(&self, _: &Compiled) -> bool {
        true
    }
}

impl fmt::Debug for Compiled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Compiled")
    }
}
