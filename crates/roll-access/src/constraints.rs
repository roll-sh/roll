//! Argument constraints on an upstream's pinned tool (docs/mcp.md, "Argument constraints"): named
//! sets the operator curates beside the pin, each a constraint on some of the tool's top-level
//! arguments. A call meets a set when every constraint in it holds. What a call met is handed to
//! the one evaluator as [`roll_auth::scope::Args::Checked`], where a rule `within` a set reaches
//! only calls that meet it and a guardrail `outside` a set refuses the calls that don't.
//!
//! Not an expression language: a constraint is `one_of`, `min`, `max`, `glob` or `absent` on one
//! argument, a set holds when all of its constraints do, and there are no nested paths. An
//! argument a constraint names that's missing, or isn't the type the constraint reads, fails it
//! (unless it must be `absent`), so what isn't understood never counts as within.

use roll_auth::scope::{Met, Unmet};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// At most this many sets on one tool, arguments in one set, and values in a `one_of`.
pub const SETS_MAX: usize = 8;
pub const ARGS_MAX: usize = 16;
pub const ONE_OF_MAX: usize = 64;
/// The longest string in a `one_of`, and the longest `glob`.
pub const TEXT_MAX: usize = 1024;
pub const GLOB_MAX: usize = 200;
/// The longest string a `glob` is matched against: a longer one isn't within it. The table is
/// linear in the pattern times the string, so the string is bounded too.
pub const GLOB_VALUE_MAX: usize = 4096;

/// One argument's constraint: every field given must hold. `absent` stands alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Constraint {
    /// One of these values, exactly: all strings or all numbers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_of: Option<Vec<Value>>,
    /// A number at least this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Number>,
    /// A number at most this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Number>,
    /// A string matched with roll code's glob table (`code_review::glob::whole`): `*` within a
    /// `/`-separated part, `**` any number of parts, `?` one character, never matched recursively.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glob: Option<String>,
    /// The argument must not be given at all (a `null` is given).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub absent: bool,
}

/// A set: argument name → its constraint.
pub type Set = BTreeMap<String, Constraint>;
/// A tool's sets, by name ([`roll_auth::scope::constraint_set_name`]).
pub type Constraints = BTreeMap<String, Set>;

/// What a constraint reads its argument as.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Number,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Text => "a string",
            Kind::Number => "a number",
        }
    }
}

impl Constraint {
    /// The type it reads, or what's wrong with it.
    fn kind(&self) -> Result<Option<Kind>, String> {
        let any_other = self.one_of.is_some() || self.min.is_some() || self.max.is_some() || self.glob.is_some();
        if self.absent {
            return if any_other { Err("absent stands alone: an argument that must not be given has no value to constrain".into()) } else { Ok(None) };
        }
        if !any_other {
            return Err("a constraint is one_of, min, max, glob or absent: true".into());
        }
        let mut kinds = Vec::new();
        if let Some(list) = &self.one_of {
            if list.is_empty() || list.len() > ONE_OF_MAX {
                return Err(format!("one_of lists 1-{ONE_OF_MAX} values"));
            }
            if list.iter().all(Value::is_number) {
                kinds.push(Kind::Number);
            } else if list.iter().all(|v| v.as_str().is_some_and(|s| s.len() <= TEXT_MAX && !s.chars().any(char::is_control))) {
                kinds.push(Kind::Text);
            } else {
                return Err(format!("one_of lists strings (each one line of at most {TEXT_MAX} bytes) or numbers, not both"));
            }
        }
        if self.min.is_some() || self.max.is_some() {
            kinds.push(Kind::Number);
        }
        if let (Some(min), Some(max)) = (&self.min, &self.max)
            && compare(min, max) == Some(Ordering::Greater)
        {
            return Err("min is more than max: nothing would be within it".into());
        }
        if let Some(g) = &self.glob {
            if g.trim().is_empty() || g.len() > GLOB_MAX || g.chars().any(char::is_control) {
                return Err(format!("glob is one line of 1-{GLOB_MAX} bytes"));
            }
            kinds.push(Kind::Text);
        }
        if kinds.windows(2).any(|w| w[0] != w[1]) {
            return Err("one argument's constraint reads it as a string (glob, one_of strings) or as a number (min, max, one_of numbers), not both".into());
        }
        Ok(kinds.first().copied())
    }

    /// Whether `value` (the argument as the call gives it, `None` when it isn't given) meets it,
    /// and how it failed when it doesn't.
    fn check(&self, value: Option<&Value>) -> Result<(), &'static str> {
        if self.absent {
            return if value.is_some() { Err("given") } else { Ok(()) };
        }
        let Some(value) = value else { return Err("missing") };
        // A constraint that doesn't read (a row written by hand) is met by nothing.
        match self.kind() {
            Ok(Some(Kind::Number)) => {
                let Some(n) = value.as_number() else { return Err("wrong_type") };
                let at_least = self.min.as_ref().is_none_or(|m| matches!(compare(n, m), Some(Ordering::Greater | Ordering::Equal)));
                let at_most = self.max.as_ref().is_none_or(|m| matches!(compare(n, m), Some(Ordering::Less | Ordering::Equal)));
                let listed = self.one_of.as_ref().is_none_or(|l| l.iter().filter_map(Value::as_number).any(|m| compare(n, m) == Some(Ordering::Equal)));
                if at_least && at_most && listed { Ok(()) } else { Err("outside") }
            }
            Ok(Some(Kind::Text)) => {
                let Some(s) = value.as_str() else { return Err("wrong_type") };
                let listed = self.one_of.as_ref().is_none_or(|l| l.iter().any(|m| m.as_str() == Some(s)));
                let globbed = self.glob.as_ref().is_none_or(|g| s.len() <= GLOB_VALUE_MAX && code_review::glob::whole(g, s));
                if listed && globbed { Ok(()) } else { Err("outside") }
            }
            _ => Err("outside"),
        }
    }
}

/// Two JSON numbers in order: exactly when both are integers (ids past 2^53 included), else as
/// floats.
fn compare(a: &Number, b: &Number) -> Option<Ordering> {
    let int = |n: &Number| n.as_i64().map(i128::from).or_else(|| n.as_u64().map(i128::from));
    match (int(a), int(b)) {
        (Some(x), Some(y)) => Some(x.cmp(&y)),
        _ => a.as_f64()?.partial_cmp(&b.as_f64()?),
    }
}

/// Whether `name` may be an argument a constraint names: an identifier, as a resource argument is.
fn argument_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// What's wrong with `constraints` on a tool pinned as `definition`, if anything. Each argument a
/// constraint reads is a top-level property of its pinned input schema, and when the schema
/// gives it a type, one the constraint can read; an argument that must be `absent` may be any
/// identifier (the point is that it isn't sent).
pub fn problem(definition: &Value, constraints: &Constraints) -> Option<String> {
    if constraints.len() > SETS_MAX {
        return Some(format!("a tool has at most {SETS_MAX} constraint sets"));
    }
    for (set, args) in constraints {
        if !roll_auth::scope::constraint_set_name(set) {
            return Some(format!("{set:?} isn't a constraint set's name: 1-32 of a-z, 0-9, _ and -"));
        }
        if args.is_empty() || args.len() > ARGS_MAX {
            return Some(format!("constraint set {set} constrains 1-{ARGS_MAX} arguments"));
        }
        for (arg, c) in args {
            if !argument_name(arg) {
                return Some(format!("constraint set {set}: {arg:?} isn't an argument's name (letters, digits, _ - ., up to 64): only top-level arguments are constrained"));
            }
            let kind = match c.kind() {
                Ok(k) => k,
                Err(why) => return Some(format!("constraint set {set}, {arg}: {why}")),
            };
            let Some(kind) = kind else { continue };
            let Some(property) = definition["inputSchema"]["properties"].get(arg) else {
                return Some(format!("constraint set {set}: {arg} isn't a top-level argument of the tool as it's pinned"));
            };
            let types: Vec<&str> = match &property["type"] {
                Value::String(t) => vec![t.as_str()],
                Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            let reads = |t: &&str| match kind {
                Kind::Text => *t == "string",
                Kind::Number => matches!(*t, "number" | "integer"),
            };
            if !types.is_empty() && !types.iter().any(reads) {
                return Some(format!("constraint set {set}: {arg} is {} in the tool's schema, and this constraint reads {}", types.join(" or "), kind.word()));
            }
        }
    }
    None
}

/// Which of `tool`'s sets the call's `arguments` meet (its top level, as the gate parsed it; not
/// an object, nothing is given). A set holds when every constraint in it does; one that doesn't
/// names its first failed constraint, never the value.
pub fn check(tool: &str, constraints: &Constraints, arguments: &Value) -> Met {
    let mut met = Met::default();
    for (set, args) in constraints {
        let failed = args.iter().find_map(|(arg, c)| c.check(arguments.get(arg)).err().map(|how| (arg, c, how)));
        match failed {
            None => met.held.push(set.clone()),
            Some((arg, c, how)) => met.unmet.push(Unmet { tool: tool.to_string(), set: set.clone(), argument: Some(arg.clone()), constraint: serde_json::to_value(c).ok(), failed: how.to_string() }),
        }
    }
    met
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sets(v: Value) -> Constraints {
        serde_json::from_value(v).unwrap()
    }

    /// Each kind holds or fails as it says, a missing or mistyped argument fails (but `absent`),
    /// and a failure names the argument and the constraint, never the value.
    #[test]
    fn a_call_meets_a_set_when_every_constraint_holds() {
        let c = sets(json!({
            "small": { "amount": { "max": 500 }, "currency": { "one_of": ["usd", "eur"] } },
            "repo": { "repo": { "glob": "acme/*" }, "force": { "absent": true } },
            "ids": { "id": { "one_of": [9007199254740993u64], "min": 1 } },
        }));
        let met = check("t", &c, &json!({ "amount": 500, "currency": "usd", "repo": "acme/site", "id": 9007199254740993u64 }));
        assert_eq!(met.held, vec!["ids", "repo", "small"]);
        let met = check("t", &c, &json!({ "amount": 500.5, "currency": "usd", "repo": "acme/site/x", "force": false, "id": 9007199254740992u64 }));
        assert!(met.held.is_empty());
        let why = |set: &str| met.why("t", set);
        assert_eq!((why("small").argument.as_deref(), why("small").failed.as_str()), (Some("amount"), "outside"));
        assert_eq!(why("small").constraint, Some(json!({ "max": 500 })));
        assert_eq!(why("repo").failed, "outside", "`*` stays within one part");
        assert_eq!(why("ids").failed, "outside", "integers compare exactly past 2^53");
        let met = check("t", &c, &json!({ "amount": "500", "repo": "acme/site", "force": null }));
        assert_eq!(met.why("t", "small").failed, "wrong_type");
        assert_eq!(met.why("t", "repo").failed, "given", "a null is given");
        assert_eq!(met.why("t", "ids").failed, "missing");
        assert_eq!(check("t", &c, &Value::Null).held, Vec::<String>::new());
        assert_eq!(met.why("t", "nope").failed, "no_such_set");
        assert!(!serde_json::to_string(&met.unmet).unwrap().contains("500\""), "never the value");
    }

    /// Constraints read top-level arguments of the pinned schema, of a type they can read.
    #[test]
    fn constraints_fit_the_pinned_schema() {
        let d = json!({ "inputSchema": { "properties": { "amount": { "type": "integer" }, "note": { "type": ["string", "null"] }, "any": {} } } });
        assert_eq!(problem(&d, &sets(json!({ "small": { "amount": { "min": 0, "max": 5 }, "note": { "glob": "x*" }, "any": { "one_of": [1] }, "hidden": { "absent": true } } }))), None);
        for bad in [
            json!({ "small": { "amount": { "glob": "1*" } } }),
            json!({ "small": { "missing": { "max": 1 } } }),
            json!({ "small": { "amount": { "min": 5, "max": 1 } } }),
            json!({ "small": { "amount": { "max": 1, "absent": true } } }),
            json!({ "small": { "amount": {} } }),
            json!({ "small": { "note": { "one_of": ["a", 1] } } }),
            json!({ "small": { "a.b[0]": { "absent": true }, "amount": { "max": 1 } } }),
            json!({ "Small": { "amount": { "max": 1 } } }),
            json!({ "small": {} }),
        ] {
            assert!(problem(&d, &sets(bad.clone())).is_some(), "{bad}");
        }
    }
}
