//! The variables a repo says it needs (Railway's suggested variables from `.env.example`,
//! Heroku's `app.json` and Render's `sync: false` asking before the first deploy): the names in
//! the root's `.env.example` (or `.env.sample`, `.env.template`, `.env.dist`, `example.env`), so
//! New service asks for them before the build rather than explaining the crash after. Names
//! only: what an example file holds beside them is never read into the plan. The lines are read
//! as every `.env` is (`roll_secrets_ref::dotenv_names`), so a quoted value's inner lines aren't
//! names.

use crate::Tree;

/// The files read, the first one there.
pub const FILES: [&str; 5] = [".env.example", ".env.sample", ".env.template", ".env.dist", "example.env"];
/// The most names kept.
const MAX: usize = 100;

/// The names the repo's example file declares, in its order, and which file it was.
pub fn expected(tree: &dyn Tree) -> Option<(&'static str, Vec<String>)> {
    let (file, text) = FILES.iter().find_map(|f| tree.read(f).and_then(|b| String::from_utf8(b).ok()).map(|t| (*f, t)))?;
    let mut names: Vec<String> = Vec::new();
    for name in roll_secrets_ref::dotenv_names(&text, false) {
        if name.len() <= 128 && !names.contains(&name) {
            names.push(name);
            if names.len() == MAX {
                break;
            }
        }
    }
    (!names.is_empty()).then_some((file, names))
}
