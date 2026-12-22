//! The modules Valkey loads itself, as `MODULE LIST` and `INFO modules` show them: the Lua
//! scripting engine, a built-in module since Valkey 9.

pub struct Module {
    pub name: &'static str,
    pub ver: i64,
    pub path: &'static str,
    pub usedby: &'static [&'static str],
    pub using: &'static [&'static str],
    pub options: &'static [&'static str],
}

pub static LIST: &[Module] = &[Module { name: "lua", ver: 1, path: "lua", usedby: &[], using: &[], options: &[] }];
