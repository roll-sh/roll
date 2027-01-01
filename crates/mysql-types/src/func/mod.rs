//! Functions and operators: found by name, bound to their arguments' types once, then called for
//! each row.
//!
//! The binder asks [`resolve`] with a name (`"concat"`, or an operator: `"+"`, `"like"`) and what it
//! knows of the arguments. What it gets says the result's type and evaluates it.

mod aes;
mod date;
mod json;
mod look;
mod math;
mod misc;
pub(crate) mod op;
mod pike;
mod regexp;
mod schema;
mod string;

pub use date::Unit;
pub use json::json_value;
pub(crate) use op::numeric;
pub use string::mix_all;

use crate::collation::Collation;
use crate::compare::{self, Coercibility, mix};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::types::{Kind, Type};
use crate::value::Value;
use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock};

/// What the binder knows of an argument.
#[derive(Clone, Debug)]
pub struct Arg {
    pub ty: Type,
    pub coercibility: Coercibility,
    pub nullable: bool,
    /// Its value, when it is a constant: `ROUND(x, 2)`'s result has two decimals.
    pub value: Option<Value>,
    /// It is a table's column: a constant compared with it is read as its type.
    pub column: bool,
}

impl Arg {
    /// A table's column.
    pub fn column(ty: Type, nullable: bool) -> Arg {
        Arg { nullable, column: true, ..Arg::of(ty) }
    }

    /// A computed value; a [`Call`]'s own is [`Call::as_arg`].
    pub fn of(ty: Type) -> Arg {
        let coercibility = if ty.kind == Kind::Null {
            Coercibility::Ignorable
        } else if ty.is_numeric() && ty.kind != Kind::Bit || ty.is_temporal() {
            Coercibility::Numeric
        } else {
            Coercibility::Implicit
        };
        Arg { ty, coercibility, nullable: true, value: None, column: false }
    }

    /// A literal.
    pub fn constant(value: Value, ty: Type) -> Arg {
        let coercibility = if ty.is_string() { Coercibility::Literal } else { Arg::of(ty.clone()).coercibility };
        Arg { nullable: value.is_null(), ty, coercibility, value: Some(value), column: false }
    }

    /// The collation it has as a string.
    fn collation(&self, env: &Env) -> (Collation, Coercibility) {
        let c = if self.ty.kind == Kind::Null { Collation::BINARY } else { crate::cast::text_collation(&self.ty, env) };
        (c, self.coercibility)
    }
}

/// How often a function must be called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Volatility {
    /// Its arguments decide its result: constant arguments, constant result.
    Immutable,
    /// The same all through one statement: `NOW()`, `DATABASE()`.
    Statement,
    /// Anew for each row: `RAND()`, `UUID()`.
    Volatile,
}

type Eval = fn(&Call, &[Value], &mut Env) -> Result<Value>;

/// A row of the registry.
pub(crate) struct Def {
    pub name: &'static str,
    pub min: usize,
    pub max: usize,
    /// The result is NULL when an argument is, without calling it.
    pub null_in: bool,
    pub volatility: Volatility,
    /// Decides the result's type (and what else [`Call`] keeps).
    pub bind: fn(&mut Call, &Env) -> Result<()>,
    pub eval: Eval,
}

/// Shorthand for the usual: NULL in, NULL out, immutable.
pub(crate) const fn def(name: &'static str, min: usize, max: usize, bind: fn(&mut Call, &Env) -> Result<()>, eval: Eval) -> Def {
    Def { name, min, max, null_in: true, volatility: Volatility::Immutable, bind, eval }
}

impl Def {
    /// It sees NULL arguments itself.
    pub(crate) const fn nulls(mut self) -> Def {
        self.null_in = false;
        self
    }

    pub(crate) const fn vol(mut self, v: Volatility) -> Def {
        self.volatility = v;
        self
    }
}

static REGISTRY: LazyLock<HashMap<&'static str, &'static Def>> = LazyLock::new(|| {
    [op::DEFS, string::DEFS, math::DEFS, date::DEFS, json::DEFS, misc::DEFS, regexp::DEFS, aes::DEFS, schema::DEFS].into_iter().flatten().map(|d| (d.name, d)).collect()
});

/// A function bound to its arguments.
#[derive(Clone)]
pub struct Call {
    pub(crate) def: &'static Def,
    pub args: Vec<Arg>,
    /// The result's type.
    pub ty: Type,
    pub coercibility: Coercibility,
    pub nullable: bool,
    /// The collation strings are compared or joined in.
    pub collation: Collation,
    /// The expression as error 1690 shows it, `(1 + x)`: the binder's to set.
    pub text: String,
    /// What binding prepared: a pattern, a path, a comparator.
    pub(crate) data: Option<Arc<dyn Any + Send + Sync>>,
    /// It goes through documents level by level.
    deep: bool,
    /// Its number goes straight into a text column, with the digits it has: `COALESCE(n, 0)` is `0` there, and not the `0.00` of its type.
    pub kept: bool,
}

impl Call {
    /// `LEAST(t, 5) + 0`: of a time and a number it is a text, but where a number is asked for the two are compared as numbers.
    pub fn compares_numbers(&mut self) {
        self.ty = Type::double();
    }
}

impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{:?} -> {:?}", self.def.name, self.args, self.ty)
    }
}

/// The server's functions that aren't here: some are the engine's own (it must take them before it
/// asks), the others roll hasn't got.
const ELSEWHERE: &str = "benchmark extractvalue get_lock grouping gtid_subset gtid_subtract icu_version is_free_lock is_used_lock \
    json_storage_size json_value ps_current_thread_id ps_thread_id \
    release_all_locks release_lock roles_graphml sleep statement_digest statement_digest_text updatexml validate_password_strength";

/// Those whose result is NULL for a NULL argument alone: a client learns NOT NULL from them.
const NEVER_NULL: &str = "+ - * & | ^ << >> ~ = <> < <= > >= xor not neg like regexp rlike regexp_like regexp_instr abs ceil ceiling floor round truncate \
    sign crc32 bit_count length octet_length char_length character_length bit_length ascii ord find_in_set strcmp locate position instr \
    from_days unix_timestamp degrees radians period_add period_diff is_ipv4 is_ipv6 is_ipv4_compat is_ipv4_mapped json_overlaps json_schema_valid";

/// Whether a name is a function (or operator) of the server's.
pub fn exists(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    REGISTRY.contains_key(name.as_str()) || ELSEWHERE.split_whitespace().any(|n| n == name)
}

/// Whether it is about dates and times: it reads a number as one, and not as its text.
pub fn takes_days(name: &str) -> bool {
    date::DEFS.iter().any(|d| d.name == name)
}

/// Every function and operator, with the fewest and the most arguments it takes.
pub fn all() -> impl Iterator<Item = (&'static str, usize, usize)> {
    REGISTRY.values().map(|d| (d.name, d.min, d.max))
}

/// How often a function must be called; `None` for a name that has none here.
pub fn volatility(name: &str) -> Option<Volatility> {
    REGISTRY.get(name).map(|d| d.volatility)
}

/// Finds a function and binds it. 1305 when there is none, 1235 when roll hasn't got it, 1582 for a
/// wrong number of arguments.
pub fn resolve(name: &str, args: Vec<Arg>, env: &Env) -> Result<Call> {
    let Some(&def) = REGISTRY.get(name.to_ascii_lowercase().as_str()) else {
        if exists(name) {
            return Err(Error::unsupported(format_args!("{}()", name.to_ascii_uppercase())));
        }
        let db = env.info.database.as_deref().map(|d| format!("{d}.")).unwrap_or_default();
        return Err(Error::new(1305, format!("FUNCTION {db}{name} does not exist")));
    };
    if !(def.min..=def.max).contains(&args.len()) {
        return Err(Error::new(1582, format!("Incorrect parameter count in the call to native function '{name}'")));
    }
    // What can never be a document isn't one because it is NULL.
    let document = matches!(def.name, "->" | "->>" | "json_extract" | "json_keys" | "json_length" | "json_depth" | "json_type" | "json_contains" | "json_contains_path" | "json_search" | "json_set"
        | "json_insert" | "json_replace" | "json_remove" | "json_array_append" | "json_array_insert" | "json_merge" | "json_merge_patch" | "json_merge_preserve" | "json_pretty");
    if document && args[0].value.is_none() && (args[0].ty.is_numeric() || args[0].ty.is_temporal()) {
        return Err(json::no_document(def.name, 1));
    }
    let nullable = args.iter().any(|a| a.nullable) || def.null_in && def.name != "member of" && !NEVER_NULL.split_whitespace().any(|n| n == def.name);
    let mut call = Call {
        def, args, ty: Type::new(Kind::Null), coercibility: Coercibility::Numeric, nullable,
        collation: env.collation, text: name.to_string(), data: None,
        deep: def.name.contains("json") || matches!(def.name, "->" | "->>" | "member of"), kept: false,
    };
    (def.bind)(&mut call, env)?;
    Ok(call)
}

/// `CAST(x AS ty)`. A CHAR or BINARY without a length has `u32::MAX`.
pub fn cast_to(arg: Arg, ty: Type, env: &Env) -> Result<Call> {
    let nullable = arg.nullable || !(ty.is_numeric() && ty.kind != Kind::Year);
    let mut call = resolve("cast", vec![arg], env)?;
    call.coercibility = if ty.is_string() || ty.kind == Kind::Json { Coercibility::Implicit } else { Coercibility::Numeric };
    call.data = Some(Arc::new(ty.clone()));
    call.ty = match ty.kind {
        // CHAR(n) and BINARY(n) are as long as they turn out; without a length as long as the argument.
        Kind::Char | Kind::VarChar => {
            call.collation = ty.collation;
            let have = string::width_in(&call, 0, env);
            let n = if ty.length == u32::MAX { have } else { ty.length };
            string::string(&mut call, n, ty.collation)?;
            call.ty.clone()
        }
        Kind::Json => Type { collation: Collation::UTF8MB4_BIN, ..ty },
        Kind::Year => Type { zerofill: false, ..ty },
        Kind::BigInt => Type { length: 21, ..ty },
        Kind::Double => Type { length: 23, ..ty },
        Kind::Float => Type { length: 23, ..ty },
        _ => ty,
    };
    call.nullable = nullable;
    Ok(call)
}

/// `CONVERT(x USING cs)`.
pub fn using(arg: Arg, cs: crate::charset::Charset, env: &Env) -> Result<Call> {
    let mut call = resolve("convert using", vec![arg], env)?;
    let chars = crate::cast::text_width(call.arg(0));
    string::string(&mut call, chars, Collation::default_of(cs))?;
    call.coercibility = Coercibility::Implicit;
    Ok(call)
}

/// `x COLLATE c`: the argument with that collation, explicitly. No call: the value stays, unless it
/// wasn't a string, which must be cast to the returned type first.
pub fn collate(arg: Arg, c: Collation, env: &Env) -> Result<Arg> {
    string::collate(arg, c, env)
}

impl Call {
    pub fn name(&self) -> &'static str {
        self.def.name
    }

    pub fn volatility(&self) -> Volatility {
        self.def.volatility
    }

    pub fn eval(&self, args: &[Value], env: &mut Env) -> Result<Value> {
        // A document has 100 levels, of up to 2 KB each unoptimised, and nobody knows what is left where this is called.
        if self.deep { stacker::maybe_grow(256 << 10, 1 << 20, || self.eval_here(args, env)) } else { self.eval_here(args, env) }
    }

    #[inline]
    fn eval_here(&self, args: &[Value], env: &mut Env) -> Result<Value> {
        if self.def.null_in && args.iter().any(Value::is_null) {
            // (A text that is no number ends a strict change beside a NULL too.)
            if env.writing && env.mode.strict && matches!(self.def.name, "+" | "-" | "*" | "/" | "%" | "mod") {
                for (n, v) in args.iter().enumerate().filter(|(_, v)| matches!(v, Value::Bytes(_))) {
                    crate::cast::to_f64(v, self.arg(n), env)?;
                }
            }
            return Ok(Value::Null);
        }
        // A long text is gone through in one piece: whether the statement is to end is asked before each.
        env.work.begins();
        env.work.before(args.iter().map(|a| if let Value::Bytes(b) = a { b.len() } else { 0 }).sum())?;
        match (self.def.eval)(self, args, env) {
            // (A calculation that comes to nothing has no digits at all, but for a sum of two zeros.)
            Ok(Value::Decimal(d)) if self.kept => {
                let bare = d.is_zero() && match self.def.name {
                    "-" | "*" | "/" | "%" => true,
                    "+" => !args.iter().all(|a| matches!(a, Value::Decimal(d) if d.is_zero()) || matches!(a, Value::Int(0) | Value::UInt(0))),
                    _ => false,
                };
                Ok(Value::Decimal(if bare { crate::Decimal::ZERO } else { d }))
            }
            // Only what chooses hands a number on as it is, `1` of a DECIMAL(3, 2).
            Ok(Value::Decimal(d)) if !matches!(self.def.name, "if" | "case" | "nullif") => Ok(Value::Decimal(d.padded(self.ty.scale))),
            Ok(v) => env.work.done(v, args),
            Err(e) => {
                env.work.forget();
                Err(e)
            }
        }
    }

    /// Evaluates `rows` rows given by column; a column of one value is a constant. Appends to `out`.
    pub fn eval_batch(&self, columns: &[&[Value]], rows: usize, env: &mut Env, out: &mut Vec<Value>) -> Result<()> {
        out.reserve(rows);
        if op::batch(self, columns, rows, out) {
            return Ok(());
        }
        let mut args = Vec::with_capacity(columns.len());
        for i in 0..rows {
            args.clear();
            args.extend(columns.iter().map(|c| if c.len() == 1 { c[0].clone() } else { c[i].clone() }));
            out.push(self.eval(&args, env)?);
        }
        Ok(())
    }

    /// What a function that takes this one's result knows of it. `value` is the result, where the
    /// arguments are constants and the engine has computed it.
    pub fn as_arg(&self, value: Option<Value>) -> Arg {
        Arg { ty: self.ty.clone(), coercibility: self.coercibility, nullable: self.nullable, value, column: false }
    }

    pub(crate) fn arg(&self, i: usize) -> &Type {
        &self.args[i].ty
    }

    /// The collation all string arguments of `which` agree on; the result has it too.
    pub(crate) fn mix_args(&mut self, which: &[usize], env: &Env) -> Result<()> {
        let parts: Vec<(usize, (Collation, Coercibility))> = which.iter().filter_map(|&i| Some((i, self.args.get(i)?.collation(env)))).collect();
        let name = self.def.name;
        let clash = || compare::illegal_mix(&parts.iter().map(|p| p.1).collect::<Vec<_>>(), name);
        let mut m: Option<(Collation, Coercibility)> = None;
        for &(_, c) in &parts {
            m = Some(match m {
                None => c,
                // Numbers and dates follow the strings.
                Some(have) if c.1 >= Coercibility::Numeric && (have.1 < Coercibility::Numeric || c.1 >= have.1) => have,
                Some(have) if have.1 >= Coercibility::Numeric => c,
                Some(have) => mix(have, c, name).map_err(|_| clash())?,
            });
        }
        let Some((c, s)) = m else { return Ok(()) };
        // A constant whose characters the chosen set hasn't got doesn't mix.
        let to = c.charset();
        for &(i, (from, _)) in &parts {
            let text = from.charset() != to && from != Collation::BINARY && to != crate::charset::Charset::Binary;
            if let (true, Some(Value::Bytes(b))) = (text, &self.args[i].value)
                && from.charset().convert(b, to).1 {
                    return Err(clash());
                }
        }
        self.collation = c;
        self.coercibility = if s < Coercibility::Numeric || c == Collation::BINARY && s == Coercibility::Ignorable { s } else { Coercibility::Literal };
        Ok(())
    }

    /// The collation of argument `i` alone: LOCATE looks in its text's, whatever the needle's.
    pub(crate) fn take_collation(&mut self, i: usize, env: &Env) {
        (self.collation, self.coercibility) = self.args[i].collation(env);
        if self.coercibility == Coercibility::Numeric {
            self.coercibility = Coercibility::Literal;
        }
    }

    /// Argument `i` as messages about a wrong one show it: a constant in quotes.
    pub(crate) fn shown_arg(&self, i: usize, a: &[Value], env: &Env) -> String {
        let s = crate::cast::shown(&crate::cast::to_text(&a[i], self.arg(i), env), self.arg(i));
        if self.args[i].value.is_some() && self.arg(i).is_string() { format!("'{s}'") } else { s }
    }

    pub(crate) fn data<T: 'static>(&self) -> Option<&T> {
        self.data.as_ref().and_then(|d| d.downcast_ref())
    }

    /// 1690.
    pub(crate) fn out_of_range(&self, what: &str) -> Error {
        Error::new(1690, format!("{what} value is out of range in '{}'", self.text))
    }
}
