//! MySQL's values: types, casts, character sets, collations, decimals, dates, JSON, functions over values (docs/databases/README.md).
//!
//! No storage and no SQL tree here. What the engine uses:
//!
//! - [`Value`] and [`Type`]: a value means nothing without its type; `value`'s table says which goes
//!   with which. [`value::text`] is what a client reads.
//! - [`Env`]: a statement's settings, its clock and its [`Warnings`].
//! - [`cast::store`] (assignment to a column), [`cast::cast`] (`CAST`), [`cast::to_bool`] (a condition).
//! - [`compare::Comparator`] (two types), [`compare::order`] (one type: sorting), [`compare::unify`]
//!   (the type of a UNION's column).
//! - [`codec`]: a row as bytes, and keys whose bytes sort as the values do.
//! - [`func::resolve`]: functions and operators by name, bound to their arguments' types;
//!   [`func::cast_to`], [`func::using`] and [`func::collate`] for what has syntax of its own.
//! - [`agg`]: aggregates and window functions.
//! - [`Work`]: what a statement gives evaluation of its memory and time.
//!
//! What roll hasn't got is an error (1235) that says so. Answers are compared with a MySQL 8.4.13's
//! (`tests/server.rs`); nothing is taken from MySQL's source.

pub mod agg;
pub mod cast;
pub mod charset;
pub mod codec;
pub mod collation;
pub mod compare;
pub mod decimal;
pub mod env;
pub mod error;
pub mod func;
pub mod json;
pub mod json_path;
pub mod temporal;
pub mod types;
mod unicode;
pub mod value;
pub mod work;
pub mod zone;

pub use charset::Charset;
pub use collation::Collation;
pub use compare::Coercibility;
pub use decimal::Decimal;
pub use env::Env;
pub use error::{Error, Result, Warnings};
pub use json::{Doc, Json};
pub use temporal::{DateTime, Time};
pub use types::{Kind, Type};
pub use value::{Row, Value};
pub use work::{Host, Work};
pub use zone::Zone;

#[cfg(debug_assertions)]
#[path = "../../mysql-engine/src/measured.rs"]
mod watched;

#[track_caller]
pub(crate) fn on_stack<T>(least: usize, more: usize, f: impl FnOnce() -> T) -> T {
    #[cfg(debug_assertions)]
    if let Some(mode) = watched::MODE.as_deref() {
        return watched::stack(mode, std::panic::Location::caller(), least, more, f);
    }
    stacker::maybe_grow(least, more, f)
}
