//! Functions and operators: found by name, bound to their arguments' types once, then called for
//! each row.
//!
//! The binder asks [`resolve`] with a name (`"concat"`, or an operator: `"+"`, `"like"`) and what it
//! knows of the arguments. What it gets says the result's type and evaluates it.

mod date;
mod json;
mod math;
mod misc;
mod op;
mod regexp;
mod string;

pub use date::Unit;
pub use json::json_value;
pub use string::mix_all;

use crate::collation::Collation;
use crate::compare::{Coercibility, mix};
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
}

impl Arg {
    /// A column or a computed value.
    pub fn of(ty: Type) -> Arg {
        let coercibility = if ty.kind == Kind::Null {
            Coercibility::Ignorable
        } else if ty.is_numeric() || ty.is_temporal() {
            Coercibility::Numeric
        } else {
            Coercibility::Implicit
        };
        Arg { ty, coercibility, nullable: true, value: None }
    }

    /// A literal.
    pub fn constant(value: Value, ty: Type) -> Arg {
        let coercibility = if ty.is_string() { Coercibility::Literal } else { Arg::of(ty.clone()).coercibility };
        Arg { nullable: value.is_null(), ty, coercibility, value: Some(value) }
    }

    /// The collation it has as a string.
    fn collation(&self, env: &Env) -> (Collation, Coercibility) {
        (crate::cast::text_collation(&self.ty, env), self.coercibility)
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
    [op::DEFS, string::DEFS, math::DEFS, date::DEFS, json::DEFS, misc::DEFS, regexp::DEFS].into_iter().flatten().map(|d| (d.name, d)).collect()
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
}

impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{:?} -> {:?}", self.def.name, self.args, self.ty)
    }
}

/// Whether a name is a function (or operator) of the server's.
pub fn exists(name: &str) -> bool {
    REGISTRY.contains_key(name.to_ascii_lowercase().as_str())
}

/// Finds a function and binds it. 1305 when there is none, 1582 for a wrong number of arguments.
pub fn resolve(name: &str, args: Vec<Arg>, env: &Env) -> Result<Call> {
    let Some(&def) = REGISTRY.get(name.to_ascii_lowercase().as_str()) else {
        let db = env.info.database.as_deref().map(|d| format!("{d}.")).unwrap_or_default();
        return Err(Error::new(1305, format!("FUNCTION {db}{name} does not exist")));
    };
    if !(def.min..=def.max).contains(&args.len()) {
        return Err(Error::new(1582, format!("Incorrect parameter count in the call to native function '{name}'")));
    }
    let nullable = args.iter().any(|a| a.nullable) || def.null_in;
    let mut call = Call {
        def, args, ty: Type::new(Kind::Null), coercibility: Coercibility::Numeric, nullable,
        collation: env.collation, text: name.to_string(), data: None,
    };
    (def.bind)(&mut call, env)?;
    Ok(call)
}

/// `CAST(x AS ty)`.
pub fn cast_to(arg: Arg, ty: Type, env: &Env) -> Result<Call> {
    let nullable = arg.nullable || ty.is_temporal() || ty.kind == Kind::Json;
    let mut call = resolve("cast", vec![arg], env)?;
    call.coercibility = if ty.is_string() { Coercibility::Implicit } else { Coercibility::Numeric };
    call.ty = ty;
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
        if self.def.null_in && args.iter().any(Value::is_null) {
            return Ok(Value::Null);
        }
        (self.def.eval)(self, args, env)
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

    pub(crate) fn arg(&self, i: usize) -> &Type {
        &self.args[i].ty
    }

    /// The collation all string arguments of `which` agree on; the result has it too.
    pub(crate) fn mix_args(&mut self, which: &[usize], env: &Env) -> Result<()> {
        let mut m: Option<(Collation, Coercibility)> = None;
        for &i in which {
            let Some(a) = self.args.get(i) else { continue };
            let c = a.collation(env);
            m = Some(match m {
                None => c,
                Some(have) if a.coercibility >= Coercibility::Numeric && a.ty.kind != Kind::Bit => have,
                Some(have) if have.1 >= Coercibility::Numeric => c,
                Some(have) => mix(have, c, self.def.name).map_err(|e| if which.len() > 2 { several(self, env) } else { e })?,
            });
        }
        if let Some((c, s)) = m {
            self.collation = c;
            self.coercibility = s.min(Coercibility::Literal);
        }
        Ok(())
    }

    pub(crate) fn data<T: 'static>(&self) -> Option<&T> {
        self.data.as_ref().and_then(|d| d.downcast_ref())
    }

    /// 1690.
    pub(crate) fn out_of_range(&self, what: &str) -> Error {
        Error::new(1690, format!("{what} value is out of range in '{}'", self.text))
    }
}

fn several(call: &Call, env: &Env) -> Error {
    let _ = env;
    Error::new(1271, format!("Illegal mix of collations for operation '{}'", call.def.name))
}
