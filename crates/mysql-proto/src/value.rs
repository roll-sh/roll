//! Values as a row or a parameter carries them.
//!
//! A text row holds every value as MySQL prints it (`mysql-types` does), so [`text`] only frames
//! bytes. A binary row and a parameter hold each by its type: [`Row`], [`params`].

use crate::command::BadExecute;
use crate::wire::{put_lenenc, put_lenenc_bytes};
use crate::{Cursor, ty};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value<'a> {
    Null,
    Int(i64),
    UInt(u64),
    Float(f32),
    Double(f64),
    /// A DECIMAL, as text.
    Decimal(&'a [u8]),
    /// In the client's character set.
    Text(&'a [u8]),
    Blob(&'a [u8]),
    Date { year: u16, month: u8, day: u8 },
    DateTime { year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8, micros: u32 },
    /// `hours` goes on past 24.
    Time { negative: bool, hours: u32, minutes: u8, seconds: u8, micros: u32 },
}

/// The type a client bound a parameter with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParamType {
    pub kind: u8,
    pub unsigned: bool,
}

/// One value of a text row.
pub fn text(out: &mut Vec<u8>, value: Option<&[u8]>) {
    match value {
        Some(v) => put_lenenc_bytes(out, v),
        None => out.push(0xfb),
    }
}

/// A binary row being written: every column's value in turn.
pub struct Row<'o> {
    out: &'o mut Vec<u8>,
    /// Where the NULL map starts.
    nulls: usize,
    column: usize,
}

impl<'o> Row<'o> {
    pub fn new(out: &'o mut Vec<u8>, columns: usize) -> Row<'o> {
        out.push(0);
        let nulls = out.len();
        out.resize(nulls + (columns + 2).div_ceil(8), 0);
        Row { out, nulls, column: 0 }
    }

    /// The next column's value, as its column type `kind` lays it out. `false` when the type can't
    /// hold such a value; nothing was written then.
    #[must_use]
    pub fn push(&mut self, kind: u8, value: Value<'_>) -> bool {
        let out = &mut *self.out;
        match (kind, value) {
            (_, Value::Null) => {
                let bit = self.column + 2;
                out[self.nulls + bit / 8] |= 1 << (bit % 8);
            }
            (ty::TINY, v) => match int(v) {
                Some(n) => out.push(n as u8),
                None => return false,
            },
            (ty::SHORT | ty::YEAR, v) => match int(v) {
                Some(n) => out.extend_from_slice(&(n as u16).to_le_bytes()),
                None => return false,
            },
            (ty::LONG | ty::INT24, v) => match int(v) {
                Some(n) => out.extend_from_slice(&(n as u32).to_le_bytes()),
                None => return false,
            },
            (ty::LONGLONG, v) => match int(v) {
                Some(n) => out.extend_from_slice(&n.to_le_bytes()),
                None => return false,
            },
            (ty::FLOAT, Value::Float(f)) => out.extend_from_slice(&f.to_le_bytes()),
            (ty::DOUBLE, Value::Double(f)) => out.extend_from_slice(&f.to_le_bytes()),
            (ty::DATE | ty::DATETIME | ty::TIMESTAMP, Value::Date { year, month, day }) => datetime(out, year, [month, day, 0, 0, 0], 0),
            (ty::DATE | ty::DATETIME | ty::TIMESTAMP, Value::DateTime { year, month, day, hour, minute, second, micros }) => datetime(out, year, [month, day, hour, minute, second], micros),
            (ty::TIME, Value::Time { negative, hours, minutes, seconds, micros }) => time(out, negative, hours, minutes, seconds, micros),
            // Everything else is a string: DECIMAL, BIT, ENUM, SET, JSON, GEOMETRY too.
            (ty::DECIMAL | ty::VARCHAR | ty::BIT | ty::JSON..=ty::GEOMETRY, Value::Decimal(s) | Value::Text(s) | Value::Blob(s)) => put_lenenc_bytes(out, s),
            _ => return false,
        }
        self.column += 1;
        true
    }
}

fn int(v: Value<'_>) -> Option<u64> {
    match v {
        Value::Int(n) => Some(n as u64),
        Value::UInt(n) => Some(n),
        _ => None,
    }
}

/// As short as the value allows: 0, 4, 7 or 11 bytes after the length.
fn datetime(out: &mut Vec<u8>, year: u16, rest: [u8; 5], micros: u32) {
    let len = if micros != 0 {
        11
    } else if rest[2..] != [0; 3] {
        7
    } else if (year, rest[0], rest[1]) != (0, 0, 0) {
        4
    } else {
        0
    };
    let mut all = [0; 11];
    all[..2].copy_from_slice(&year.to_le_bytes());
    all[2..7].copy_from_slice(&rest);
    all[7..].copy_from_slice(&micros.to_le_bytes());
    out.push(len as u8);
    out.extend_from_slice(&all[..len]);
}

fn time(out: &mut Vec<u8>, negative: bool, hours: u32, minutes: u8, seconds: u8, micros: u32) {
    let len = if micros != 0 {
        12
    } else if (hours, minutes, seconds) != (0, 0, 0) {
        8
    } else {
        0
    };
    let mut all = [0; 12];
    all[0] = negative as u8;
    all[1..5].copy_from_slice(&(hours / 24).to_le_bytes());
    all[5..8].copy_from_slice(&[(hours % 24) as u8, minutes, seconds]);
    all[8..].copy_from_slice(&micros.to_le_bytes());
    out.push(len as u8);
    out.extend_from_slice(&all[..len]);
}

/// The values of parameters of `types`, those `nulls` marks NULL and those `long` holds left out
/// of `c`.
pub(crate) fn params<'a>(c: &mut Cursor<'a>, nulls: &[u8], types: &[ParamType], long: impl Fn(usize) -> Option<&'a [u8]>) -> Result<Vec<Value<'a>>, BadExecute> {
    let mut values = Vec::with_capacity(types.len());
    for (i, t) in types.iter().enumerate() {
        values.push(if let Some(data) = long(i) {
            if text_type(t.kind) { Value::Text(data) } else { Value::Blob(data) }
        } else if nulls[i / 8] & (1 << (i % 8)) != 0 {
            Value::Null
        } else {
            param(c, *t)?
        });
    }
    Ok(values)
}

fn text_type(kind: u8) -> bool {
    matches!(kind, ty::VARCHAR | ty::VAR_STRING | ty::STRING | ty::ENUM | ty::SET | ty::JSON)
}

fn param<'a>(c: &mut Cursor<'a>, t: ParamType) -> Result<Value<'a>, BadExecute> {
    let sized = |signed: i64, unsigned: u64| if t.unsigned { Value::UInt(unsigned) } else { Value::Int(signed) };
    Ok(match t.kind {
        ty::NULL => Value::Null,
        ty::TINY => {
            let n = c.u8()?;
            sized(n as i8 as i64, n as u64)
        }
        ty::SHORT | ty::YEAR => {
            let n = c.u16()?;
            sized(n as i16 as i64, n as u64)
        }
        ty::LONG | ty::INT24 => {
            let n = c.u32()?;
            sized(n as i32 as i64, n as u64)
        }
        ty::LONGLONG => {
            let n = c.u64()?;
            sized(n as i64, n)
        }
        ty::FLOAT => Value::Float(f32::from_le_bytes(c.array()?)),
        ty::DOUBLE => Value::Double(f64::from_le_bytes(c.array()?)),
        ty::DATE | ty::DATETIME | ty::TIMESTAMP => {
            let len = c.u8()? as usize;
            if !matches!(len, 0 | 4 | 7 | 11) || t.kind == ty::DATE && len > 4 {
                return Err(BadExecute::Malformed);
            }
            let mut b = [0; 11];
            b[..len].copy_from_slice(c.take(len)?);
            let (year, month, day) = (u16::from_le_bytes([b[0], b[1]]), b[2], b[3]);
            if t.kind == ty::DATE {
                Value::Date { year, month, day }
            } else {
                Value::DateTime { year, month, day, hour: b[4], minute: b[5], second: b[6], micros: u32::from_le_bytes([b[7], b[8], b[9], b[10]]) }
            }
        }
        ty::TIME => {
            let len = c.u8()? as usize;
            if !matches!(len, 0 | 8 | 12) {
                return Err(BadExecute::Malformed);
            }
            let mut b = [0; 12];
            b[..len].copy_from_slice(c.take(len)?);
            let days = u32::from_le_bytes([b[1], b[2], b[3], b[4]]);
            // Far past 838:59:59 is as good as any other time that is out of range.
            let hours = days.saturating_mul(24).saturating_add(b[5] as u32);
            Value::Time { negative: b[0] != 0, hours, minutes: b[6], seconds: b[7], micros: u32::from_le_bytes([b[8], b[9], b[10], b[11]]) }
        }
        ty::DECIMAL | ty::NEWDECIMAL => Value::Decimal(c.lenenc_bytes()?),
        k if text_type(k) => Value::Text(c.lenenc_bytes()?),
        ty::TINY_BLOB..=ty::BLOB | ty::GEOMETRY => Value::Blob(c.lenenc_bytes()?),
        _ => return Err(BadExecute::Arguments),
    })
}

/// How many columns a result has, in front of them.
pub fn column_count(out: &mut Vec<u8>, columns: usize) {
    put_lenenc(out, columns as u64);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows MySQL 8.4.13 sent for a table with a column of every type.
    #[test]
    fn binary_rows_are_the_real_servers() {
        let nulls = |n| std::iter::repeat_n((ty::LONG, Value::Null), n);
        // (3, 3, NULL…, f = 1e10, NULL…, '2024-02-03', '00:00:00', NULL, the same day, NULL…)
        let mut cells = vec![(ty::LONG, Value::Int(3)), (ty::LONG, Value::Int(3))];
        cells.extend(nulls(11));
        cells.push((ty::FLOAT, Value::Float(1e10)));
        cells.extend(nulls(6));
        let day = Value::Date { year: 2024, month: 2, day: 3 };
        cells.extend([(ty::DATE, day), (ty::TIME, Value::Time { negative: false, hours: 0, minutes: 0, seconds: 0, micros: 0 }), (ty::TIME, Value::Null), (ty::DATETIME, day)]);
        cells.extend(nulls(19));
        assert_eq!(cells.len(), 43);
        let mut out = Vec::new();
        let mut row = Row::new(&mut out, 43);
        assert!(cells.iter().all(|(k, v)| row.push(*k, *v)));
        assert_eq!(hex::encode(out), "00f07f3ffdff1f0300000003000000f902155004e80702030004e8070203");
    }

    /// Every type goes out and comes back, in as few bytes as MySQL uses.
    #[test]
    fn values_come_back_from_their_binary_form() {
        let t = |days: u32, hours: u32| Value::Time { negative: true, hours: days * 24 + hours, minutes: 1, seconds: 2, micros: 0 };
        let cases: &[(u8, bool, Value, &str)] = &[
            (ty::TINY, false, Value::Int(-1), "ff"),
            (ty::TINY, true, Value::UInt(255), "ff"),
            (ty::SHORT, false, Value::Int(-2), "feff"),
            (ty::YEAR, true, Value::UInt(2024), "e807"),
            (ty::INT24, false, Value::Int(-3), "fdffffff"),
            (ty::LONGLONG, true, Value::UInt(u64::MAX), "ffffffffffffffff"),
            (ty::LONGLONG, false, Value::Int(-7), "f9ffffffffffffff"),
            (ty::FLOAT, false, Value::Float(1.5), "0000c03f"),
            (ty::DOUBLE, false, Value::Double(2.25), "0000000000000240"),
            (ty::NEWDECIMAL, false, Value::Decimal(b"-12.345"), "072d31322e333435"),
            (ty::BIT, true, Value::Blob(b"\0\x05"), "020005"),
            (ty::DATE, false, Value::Date { year: 2024, month: 1, day: 2 }, "04e8070102"),
            (ty::TIME, false, t(4, 4), "080104000000040102"),
            (ty::TIME, false, Value::Time { negative: false, hours: 1, minutes: 2, seconds: 3, micros: 4 }, "0c000000000001020304000000"),
            (ty::DATETIME, false, Value::DateTime { year: 2024, month: 1, day: 2, hour: 3, minute: 4, second: 5, micros: 0 }, "07e8070102030405"),
            (ty::DATETIME, false, Value::DateTime { year: 2024, month: 1, day: 2, hour: 0, minute: 0, second: 0, micros: 678_000 }, "0be807010200000070580a00"),
            (ty::DATETIME, false, Value::DateTime { year: 0, month: 0, day: 0, hour: 0, minute: 0, second: 0, micros: 0 }, "00"),
            (ty::VAR_STRING, false, Value::Text("é".as_bytes()), "02c3a9"),
            (ty::JSON, false, Value::Text(b"{}"), "027b7d"),
            (ty::BLOB, false, Value::Blob(b""), "00"),
        ];
        for (kind, unsigned, value, want) in cases {
            let mut out = Vec::new();
            assert!(Row::new(&mut out, 1).push(*kind, *value));
            assert_eq!(hex::encode(&out[2..]), *want, "{value:?}");
            let types = [ParamType { kind: *kind, unsigned: *unsigned }];
            let mut c = Cursor(&out[2..]);
            if *kind == ty::BIT {
                // No parameter can be one.
                assert_eq!(params(&mut c, &[0], &types, |_| None), Err(BadExecute::Arguments));
                continue;
            }
            assert_eq!(params(&mut c, &[0], &types, |_| None), Ok(vec![*value]));
            assert!(c.is_empty());
            for cut in 0..out.len() - 2 {
                assert_eq!(params(&mut Cursor(&out[2..2 + cut]), &[0], &types, |_| None), Err(BadExecute::Malformed), "{value:?} cut at {cut}");
            }
        }
    }

    #[test]
    fn a_value_its_column_cant_hold_isnt_written() {
        let mut out = Vec::new();
        let mut row = Row::new(&mut out, 2);
        assert!(!row.push(ty::LONG, Value::Text(b"1")) && !row.push(ty::FLOAT, Value::Double(1.0)) && !row.push(ty::TIME, Value::Int(1)));
        assert!(row.push(ty::TINY, Value::Int(1)));
        assert_eq!(out, [0, 0, 1]);
    }
}
