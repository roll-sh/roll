//! The Painless scripting language (and Mustache templates) for roll search.
//!
//! See `docs/search/architecture.md` and `docs/search/contracts.md`.

// `ScriptError` carries Elasticsearch's whole rendered error (stack, position, causes); it is
// only built on the cold path, so returning it by value costs nothing that matters.
#![allow(clippy::result_large_err)]

mod analyze;
mod ast;
mod bignum;
mod cast;
mod charblocks;
mod compile;
pub mod contexts;
mod defmath;
pub mod dissect;
mod dynamic;
mod engine;
mod fast;
mod fdlibm;
pub mod error;
pub mod es;
pub mod expression;
mod format;
mod func;
pub mod grok;
mod guard;
pub mod host;
mod ir;
mod jackson;
mod iter;
mod java;
mod lexer;
mod lib_coll;
mod lib_lang;
mod lib_util;
mod locale;
mod lookup;
pub mod mustache;
mod parser;
mod peephole;
mod regex;
mod sort;
mod stream;
mod time;
mod types;
mod unicode;
pub mod text;
pub mod value;
mod vm;
pub mod xcontent;

pub use contexts::Context;
pub use engine::{compile_painless, compiled_bytes, Compiled, Engine, Instance, Lang, MemoryCharge, RegexEnabled, Script, Settings, Stats, Vars};
pub use error::{Position, ScriptError};
/// `java.lang.Character`'s `digit` and `isJavaIdentifierPart`, for hosts that follow a Java parser.
pub use unicode::{digit as java_digit, java_identifier_part};
/// Unit tests run with executions' memory accounts, as hosts do.
#[cfg(test)]
#[global_allocator]
static TEST_ALLOC: guard::Counting<std::alloc::System> = guard::Counting(std::alloc::System);

pub use guard::{counting_installed, default_max_execution_bytes, set_default_max_execution_bytes, Counting};
pub use host::{DocKind, DocValues, Host, HostError, MemoryRefused, NoHost, TermStats, VectorElement, VectorView};
pub use value::Value;
#[doc(hidden)]
pub use lookup::dump as registry_dump;
/// `java.time` locale texts (months, days, quarters, eras, am/pm) for date formatters outside
/// Painless (date fields' `locale`).
pub use time::locale as time_locale;
