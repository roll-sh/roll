//! What a client asks for, one packet a command.

use crate::handshake::ChangeUser;
use crate::value::{self, ParamType, Value};
use crate::{Cursor, Malformed, cap};

#[derive(Clone, Debug, PartialEq)]
pub enum Command<'a> {
    Quit,
    InitDb(&'a [u8]),
    /// Its query attributes were read past: only a component roll doesn't have can see them.
    Query(&'a [u8]),
    FieldList { table: &'a [u8], pattern: &'a [u8] },
    Statistics,
    Debug,
    Ping,
    ChangeUser(ChangeUser),
    Prepare(&'a [u8]),
    /// The body [`Execute::decode`] reads, once the statement's parameters are known.
    Execute { statement: u32, body: &'a [u8] },
    /// Never answered.
    LongData { statement: u32, param: u16, data: &'a [u8] },
    /// Never answered.
    CloseStatement(u32),
    ResetStatement(u32),
    /// Multiple statements in one query: on or off.
    SetMultiStatements(bool),
    Fetch { statement: u32, rows: u32 },
    ResetConnection,
    /// MySQL has it or had it; 8.4 answers 1047 or refuses it to all but replicas.
    Unknown(u8),
}

impl<'a> Command<'a> {
    pub fn decode(payload: &'a [u8], capabilities: u32) -> Result<Command<'a>, Malformed> {
        let mut c = Cursor(payload);
        let Ok(kind) = c.u8() else { return Ok(Command::Unknown(0)) };
        Ok(match kind {
            0x01 => Command::Quit,
            0x02 => Command::InitDb(c.rest()),
            0x03 => {
                if capabilities & cap::QUERY_ATTRIBUTES != 0 {
                    skip_attributes(&mut c)?;
                }
                Command::Query(c.rest())
            }
            0x04 => Command::FieldList { table: c.nul()?, pattern: c.rest() },
            0x09 => Command::Statistics,
            0x0d => Command::Debug,
            0x0e => Command::Ping,
            0x11 => Command::ChangeUser(ChangeUser::decode(c.rest(), capabilities)?),
            0x16 => Command::Prepare(c.rest()),
            0x17 => Command::Execute { statement: c.u32()?, body: c.rest() },
            0x18 => Command::LongData { statement: c.u32()?, param: c.u16()?, data: c.rest() },
            0x19 => Command::CloseStatement(c.u32()?),
            0x1a => Command::ResetStatement(c.u32()?),
            0x1b => match c.u16()? {
                0 => Command::SetMultiStatements(true),
                1 => Command::SetMultiStatements(false),
                _ => Command::Unknown(kind),
            },
            0x1c => Command::Fetch { statement: c.u32()?, rows: c.u32()? },
            0x1f => Command::ResetConnection,
            _ => Command::Unknown(kind),
        })
    }
}

/// As many parameters and attributes as one command may bring: MySQL's limit of a statement's.
const MAX_PARAMS: usize = 65_535;

fn count(c: &mut Cursor<'_>) -> Result<usize, Malformed> {
    usize::try_from(c.lenenc()?).ok().filter(|n| *n <= MAX_PARAMS).ok_or(Malformed)
}

/// The attributes in front of a query: a count, how many sets of them (always 1), NULLs, types
/// with names, values.
fn skip_attributes(c: &mut Cursor<'_>) -> Result<(), Malformed> {
    let count = count(c)?;
    if c.lenenc()? != 1 {
        return Err(Malformed);
    }
    if count == 0 {
        return Ok(());
    }
    let nulls = c.take(count.div_ceil(8))?;
    if c.u8()? != 1 {
        return Err(Malformed);
    }
    let types = param_types(c, count, true)?;
    value::params(c, nulls, &types, |_| None).map_err(|_| Malformed)?;
    Ok(())
}

fn param_types(c: &mut Cursor<'_>, count: usize, named: bool) -> Result<Vec<ParamType>, Malformed> {
    // Two bytes each are there, or it ends early: nothing is reserved for a count that lies.
    let mut types = Vec::new();
    for _ in 0..count {
        let [kind, flags] = c.array()?;
        types.push(ParamType { kind, unsigned: flags & 0x80 != 0 });
        if named {
            c.lenenc_bytes()?;
        }
    }
    Ok(types)
}

/// Why an execute can't be run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadExecute {
    Malformed,
    /// Too few parameters, or of a type no client sends: 1210.
    Arguments,
}

impl From<Malformed> for BadExecute {
    fn from(_: Malformed) -> BadExecute {
        BadExecute::Malformed
    }
}

/// `COM_STMT_EXECUTE`'s body.
#[derive(Clone, Debug, PartialEq)]
pub struct Execute<'a> {
    /// Keep the rows for `COM_STMT_FETCH`.
    pub cursor: bool,
    pub params: Vec<Value<'a>>,
}

impl<'a> Execute<'a> {
    /// `types` are those the client bound at an earlier execute, and are replaced when it binds
    /// new ones. `long(i)` is what `COM_STMT_SEND_LONG_DATA` sent for parameter `i`.
    pub fn decode(body: &'a [u8], capabilities: u32, params: usize, types: &mut Vec<ParamType>, long: impl Fn(usize) -> Option<&'a [u8]>) -> Result<Execute<'a>, BadExecute> {
        let mut c = Cursor(body);
        let flags = c.u8()?;
        // How many times to run it: always 1.
        c.u32()?;
        let cursor = flags & 1 != 0;
        let named = capabilities & cap::QUERY_ATTRIBUTES != 0;
        let mut given = params;
        if named && (params > 0 || flags & 8 != 0) {
            given = count(&mut c)?;
            if given < params {
                return Err(BadExecute::Arguments);
            }
        }
        if given == 0 {
            return Ok(Execute { cursor, params: Vec::new() });
        }
        let nulls = c.take(given.div_ceil(8))?;
        if c.u8()? == 1 {
            *types = param_types(&mut c, given, named)?;
        } else if types.len() != given {
            return Err(BadExecute::Malformed);
        }
        let mut values = value::params(&mut c, nulls, types, |i| if i < params { long(i) } else { None })?;
        // What follows the statement's own parameters are the query's attributes.
        values.truncate(params);
        Ok(Execute { cursor, params: values })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ty;

    #[test]
    fn commands_are_told_apart_by_their_first_byte() {
        let d = |p: &'static [u8]| Command::decode(p, 0);
        assert_eq!(d(b"\x03select 1"), Ok(Command::Query(b"select 1")));
        assert_eq!(d(b"\x04ty\0i%"), Ok(Command::FieldList { table: b"ty", pattern: b"i%" }));
        assert_eq!(d(b"\x17\x01\0\0\0\0\x01\0\0\0"), Ok(Command::Execute { statement: 1, body: b"\0\x01\0\0\0" }));
        assert_eq!(d(b"\x18\x02\0\0\0\x01\0abc"), Ok(Command::LongData { statement: 2, param: 1, data: b"abc" }));
        assert_eq!(d(b"\x1b\0\0"), Ok(Command::SetMultiStatements(true)));
        assert_eq!(d(b"\x1c\x01\0\0"), Err(Malformed));
        assert_eq!((d(b""), d(b"\x7f")), (Ok(Command::Unknown(0)), Ok(Command::Unknown(0x7f))));
    }

    /// As MySQL 8.4.13 took them.
    #[test]
    fn a_querys_attributes_are_read_past() {
        let d = |p: &'static [u8]| Command::decode(p, cap::QUERY_ATTRIBUTES);
        assert_eq!(d(b"\x03\0\x01select 2"), Ok(Command::Query(b"select 2")));
        assert_eq!(d(b"\x03\x01\x01\0\x01\xfe\0\x01n\x01vselect 1"), Ok(Command::Query(b"select 1")));
        assert_eq!(d(b"\x03\x01\x01\0\x01\xfe\0\x01n\xf0vselect 1"), Err(Malformed));
        assert_eq!(d(b"\x03\xfe\xff\xff\xff\xff\xff\xff\xff\xff\x01select 1"), Err(Malformed));
    }

    #[test]
    fn an_execute_binds_types_once_and_then_only_values() {
        let mut types = Vec::new();
        let none = |_| None;
        let e = Execute::decode(b"\x01\x01\0\0\0\0\x01\x03\0\x05\0\0\0", 0, 1, &mut types, none).unwrap();
        assert_eq!(e, Execute { cursor: true, params: vec![Value::Int(5)] });
        assert_eq!(types, [ParamType { kind: ty::LONG, unsigned: false }]);
        let e = Execute::decode(b"\0\x01\0\0\0\0\0\xfe\xff\xff\xff", 0, 1, &mut types, none).unwrap();
        assert_eq!(e.params, [Value::Int(-2)]);
        assert_eq!(Execute::decode(b"\0\x01\0\0\0\x01\0", 0, 1, &mut types, none).unwrap().params, [Value::Null]);
        // No types yet, no NULL map, cut short.
        assert_eq!(Execute::decode(b"\0\x01\0\0\0\0\0\x05\0\0\0", 0, 1, &mut Vec::new(), none), Err(BadExecute::Malformed));
        assert_eq!(Execute::decode(b"\0\x01\0\0\0", 0, 1, &mut types, none), Err(BadExecute::Malformed));
        assert_eq!(Execute::decode(b"\0\x01\0\0\0\0\x01\x03\0\x05\0\0", 0, 1, &mut types, none), Err(BadExecute::Malformed));
        // A type nobody has.
        assert_eq!(Execute::decode(b"\0\x01\0\0\0\0\x01\x63\0\x05", 0, 1, &mut types, none), Err(BadExecute::Arguments));
    }

    #[test]
    fn long_data_stands_for_a_parameter_and_attributes_follow_them() {
        let e = Execute::decode(b"\0\x01\0\0\0\0\x01\xfc\0\xfd\0\x02zz", 0, 2, &mut Vec::new(), |i| (i == 0).then_some(b"abcdef")).unwrap();
        assert_eq!(e.params, [Value::Blob(b"abcdef"), Value::Text(b"zz")]);
        let q = cap::QUERY_ATTRIBUTES;
        let e = Execute::decode(b"\x08\x01\0\0\0\x02\0\x01\xfe\0\0\xfe\0\x01n\x01a\x01b", q, 1, &mut Vec::new(), |_| None).unwrap();
        assert_eq!(e.params, [Value::Text(b"a")]);
        assert_eq!(Execute::decode(b"\0\x01\0\0\0\0\x01\xfe\0\0\x01a", q, 1, &mut Vec::new(), |_| None), Err(BadExecute::Arguments));
        assert_eq!(Execute::decode(b"\0\x01\0\0\0", q, 0, &mut Vec::new(), |_| None).unwrap().params, []);
    }
}
