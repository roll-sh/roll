//! What a server answers.

use crate::wire::{put_lenenc, put_lenenc_bytes};
use crate::{cap, status};

/// What a statement changed in its session, for clients that track it
/// (`session_track_*`, [`cap::SESSION_TRACK`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Variable { name: String, value: String },
    Schema(String),
    /// `session_track_state_change`: something changed.
    State,
    /// `session_track_transaction_info`: `T_______` and its like.
    Transaction(String),
    /// The statements that start such a transaction again.
    Characteristics(String),
}

impl Change {
    fn encode(&self, out: &mut Vec<u8>) {
        let mut data = Vec::new();
        let kind = match self {
            Change::Variable { name, value } => {
                put_lenenc_bytes(&mut data, name.as_bytes());
                put_lenenc_bytes(&mut data, value.as_bytes());
                0
            }
            Change::Schema(name) => {
                put_lenenc_bytes(&mut data, name.as_bytes());
                1
            }
            Change::State => {
                // Not a string with its length, unlike all the others.
                data.push(b'1');
                2
            }
            Change::Characteristics(sql) => {
                put_lenenc_bytes(&mut data, sql.as_bytes());
                4
            }
            Change::Transaction(state) => {
                put_lenenc_bytes(&mut data, state.as_bytes());
                5
            }
        };
        out.push(kind);
        put_lenenc_bytes(out, &data);
    }
}

/// The end of a statement that went well.
#[derive(Clone, Debug, Default)]
pub struct Ok<'a> {
    pub affected: u64,
    pub last_insert_id: u64,
    pub status: u16,
    pub warnings: u16,
    /// `Rows matched: 1  Changed: 1  Warnings: 0` and its like.
    pub info: &'a str,
    pub changes: &'a [Change],
}

impl Ok<'_> {
    pub fn encode(&self, out: &mut Vec<u8>, capabilities: u32) {
        out.push(0);
        self.body(out, capabilities);
    }

    /// The end of a result's rows: an OK in a client that asked for that
    /// ([`cap::DEPRECATE_EOF`]), else an EOF.
    pub fn end_of_rows(&self, out: &mut Vec<u8>, capabilities: u32) {
        if capabilities & cap::DEPRECATE_EOF == 0 {
            return eof(out, self.warnings, self.status);
        }
        out.push(0xfe);
        self.body(out, capabilities);
    }

    fn body(&self, out: &mut Vec<u8>, capabilities: u32) {
        put_lenenc(out, self.affected);
        put_lenenc(out, self.last_insert_id);
        let tracked = capabilities & cap::SESSION_TRACK != 0 && !self.changes.is_empty();
        let flags = if tracked { self.status | status::SESSION_STATE_CHANGED } else { self.status };
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&self.warnings.to_le_bytes());
        if tracked || !self.info.is_empty() {
            put_lenenc_bytes(out, self.info.as_bytes());
        }
        if tracked {
            let mut all = Vec::new();
            self.changes.iter().for_each(|c| c.encode(&mut all));
            put_lenenc_bytes(out, &all);
        }
    }
}

pub fn eof(out: &mut Vec<u8>, warnings: u16, status: u16) {
    out.push(0xfe);
    out.extend_from_slice(&warnings.to_le_bytes());
    out.extend_from_slice(&status.to_le_bytes());
}

/// `state` is the SQLSTATE's five characters; `None` before the client said what it understands.
pub fn error(out: &mut Vec<u8>, code: u16, state: Option<&str>, message: &str) {
    out.push(0xff);
    out.extend_from_slice(&code.to_le_bytes());
    if let Some(state) = state {
        out.push(b'#');
        out.extend_from_slice(state.as_bytes());
    }
    out.extend_from_slice(message.as_bytes());
}

/// A result's column, as clients see it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Column {
    pub schema: String,
    /// As the query names it.
    pub table: String,
    pub org_table: String,
    pub name: String,
    pub org_name: String,
    /// A collation's id; 63 is binary.
    pub charset: u16,
    pub length: u32,
    /// Of [`crate::ty`].
    pub kind: u8,
    /// Of [`crate::flag`].
    pub flags: u16,
    /// 31 where the number of decimals isn't fixed.
    pub decimals: u8,
}

impl Column {
    pub fn encode(&self, out: &mut Vec<u8>) {
        for s in ["def", &self.schema, &self.table, &self.org_table, &self.name, &self.org_name] {
            put_lenenc_bytes(out, s.as_bytes());
        }
        out.push(0x0c);
        out.extend_from_slice(&self.charset.to_le_bytes());
        out.extend_from_slice(&self.length.to_le_bytes());
        out.push(self.kind);
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.push(self.decimals);
        out.extend_from_slice(&[0, 0]);
    }

    /// What `COM_STMT_PREPARE` says of a parameter: nothing yet.
    pub fn param() -> Column {
        Column { name: "?".into(), charset: 63, kind: crate::ty::VAR_STRING, flags: crate::flag::BINARY, ..Column::default() }
    }
}

/// The head of `COM_STMT_PREPARE`'s answer. The parameters follow, then the columns, each with an
/// EOF for clients that want one.
pub fn prepared(out: &mut Vec<u8>, statement: u32, columns: u16, params: u16, warnings: u16) {
    out.push(0);
    out.extend_from_slice(&statement.to_le_bytes());
    out.extend_from_slice(&columns.to_le_bytes());
    out.extend_from_slice(&params.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&warnings.to_le_bytes());
}

/// Ask the client for a file (`LOAD DATA LOCAL`). It answers with the file in as many packets as
/// it likes and an empty one, whatever the file is.
pub fn local_file(out: &mut Vec<u8>, name: &str) {
    out.push(0xfb);
    out.extend_from_slice(name.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{flag, ty};

    const ALL: u32 = cap::SESSION_TRACK | cap::DEPRECATE_EOF;

    fn hexed(f: impl FnOnce(&mut Vec<u8>)) -> String {
        let mut out = Vec::new();
        f(&mut out);
        hex::encode(out)
    }

    /// All as MySQL 8.4.13 sent them.
    #[test]
    fn answers_are_the_real_servers() {
        fn ok<'a>(affected: u64, last_insert_id: u64, info: &'a str, changes: &'a [Change]) -> Ok<'a> {
            Ok { affected, last_insert_id, status: status::AUTOCOMMIT, warnings: 0, info, changes }
        }
        assert_eq!(hexed(|o| ok(1, 1, "", &[]).encode(o, ALL)), "00010102000000");
        assert_eq!(hexed(|o| ok(3, 4, "Records: 3  Duplicates: 0  Warnings: 0", &[]).encode(o, ALL)), format!("0003040200000026{}", hex::encode("Records: 3  Duplicates: 0  Warnings: 0")));
        assert_eq!(hexed(|o| ok(0, 0, "", &[Change::Schema("w2".into())]).encode(o, ALL)), "0000000240000000050103027732");
        assert_eq!(hexed(|o| ok(0, 0, "", &[Change::Schema("w2".into())]).encode(o, 0)), "00000002000000");
        let off = [Change::Variable { name: "autocommit".into(), value: "OFF".into() }];
        assert_eq!(hexed(|o| Ok { changes: &off, ..Ok::default() }.encode(o, ALL)), "000000004000000011000f0a6175746f636f6d6d6974034f4646");
        let end = [Change::Transaction("________".into()), Change::Characteristics(String::new())];
        assert_eq!(hexed(|o| ok(0, 0, "", &end).encode(o, ALL)), "00000002400000000e0509085f5f5f5f5f5f5f5f040100");
        assert_eq!(hexed(|o| ok(0, 0, "", &[Change::State]).encode(o, ALL)), "000000024000000003020131");
        assert_eq!(hexed(|o| ok(0, 0, "", &[]).end_of_rows(o, ALL)), "fe000002000000");
        assert_eq!(hexed(|o| Ok { warnings: 1, ..Ok::default() }.end_of_rows(o, 0)), "fe01000000");
        assert_eq!(hexed(|o| error(o, 1065, Some("42000"), "Query was empty")), "ff290423343230303051756572792077617320656d707479");
        assert_eq!(hexed(|o| error(o, 1040, None, "Too many connections")), format!("ff1004{}", hex::encode("Too many connections")));
        assert_eq!(hexed(|o| prepared(o, 1, 2, 2, 0)), "000100000002000200000000");
        assert_eq!(hexed(|o| local_file(o, "/x")), "fb2f78");
        let id = Column { schema: "w".into(), table: "ty".into(), org_table: "ty".into(), name: "id".into(), org_name: "id".into(), charset: 63, length: 11, kind: ty::LONG, flags: flag::NOT_NULL | flag::PRI_KEY | flag::AUTO_INCREMENT | 0x4000, decimals: 0 };
        assert_eq!(hexed(|o| id.encode(o)), "0364656601770274790274790269640269640c3f000b000000030342000000");
    }
}
