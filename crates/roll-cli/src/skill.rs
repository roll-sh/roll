//! `roll skill`: what an agent needs to know to use roll from a terminal (https://roll.sh/SKILL.md),
//! put where the agents on this computer look for skills, so each of their sessions knows roll is
//! there: what it runs, when to use a sandbox, and to delete it after.

use crate::access::Client;
use crate::mcp_install::{self, Here, Outcome};
use clap::Subcommand;
use std::path::{Path, PathBuf};

/// The dashboard serves the same file (a test keeps the two the same); the crate has its own copy
/// because it builds where apps/ isn't there.
const SKILL: &str = include_str!("skill.md");

#[derive(Subcommand)]
pub enum Skill {
    /// Put roll's skill where the agents installed here look for it (Claude Code, Codex, Cursor, VS
    /// Code), or bring it up to date. Run it again after updating roll.
    Install {
        /// Say what would change without changing it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Print it, for an agent that keeps its skills elsewhere.
    Show,
}

pub fn run(cmd: Skill) -> anyhow::Result<()> {
    let dry = match cmd {
        Skill::Show => {
            print!("{SKILL}");
            return Ok(());
        }
        Skill::Install { dry_run } => dry_run,
    };
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).ok_or_else(|| anyhow::anyhow!("no home directory (HOME)"))?;
    let files = places(&home, &mcp_install::found(&Here { home: home.clone(), on_path: &mcp_install::on_path, claude: &|_| false }));
    if files.is_empty() {
        println!("no agent found here (Claude Code, Codex, Cursor, VS Code): `roll skill show` prints it, to put where yours looks");
    }
    for file in files {
        println!("{}{}", if dry { "would be " } else { "" }, put(&file, dry)?);
    }
    Ok(())
}

/// The files the skill goes in for `clients`: Claude Code reads its own folder, the rest the one
/// agents share.
fn places(home: &Path, clients: &[Client]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if clients.contains(&Client::ClaudeCode) {
        out.push(home.join(".claude/skills/roll/SKILL.md"));
    }
    if clients.iter().any(|c| *c != Client::ClaudeCode) {
        out.push(home.join(".agents/skills/roll/SKILL.md"));
    }
    out
}

/// Writes it, unless it's there already, or what's there is a skill that isn't roll's.
fn put(file: &Path, dry: bool) -> anyhow::Result<Outcome> {
    let at = file.display();
    match std::fs::read_to_string(file) {
        Ok(t) if t == SKILL => return Ok(Outcome::Already(at.to_string())),
        Ok(t) if !t.lines().any(|l| l == "name: roll") => return Ok(Outcome::Skipped(format!("{at} is another skill"))),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => anyhow::bail!("{at}: {e}"),
        _ => {}
    }
    if !dry {
        mcp_install::write(file, SKILL)?;
    }
    Ok(Outcome::Added(at.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skill_is_the_dashboards() {
        let served = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../apps/dashboard/public/SKILL.md")).unwrap();
        assert!(served == SKILL, "copy apps/dashboard/public/SKILL.md to crates/roll-cli/src/skill.md");
    }

    /// Each agent's folder gets it once, an older one is brought up to date, and somebody's own
    /// skill of that name stays.
    #[test]
    fn it_goes_where_each_agent_looks_and_replaces_only_rolls() {
        let home = tempfile::tempdir().unwrap();
        let files = places(home.path(), &[Client::ClaudeCode, Client::Cursor, Client::Codex]);
        assert_eq!(files, [home.path().join(".claude/skills/roll/SKILL.md"), home.path().join(".agents/skills/roll/SKILL.md")]);
        assert!(matches!(put(&files[0], true).unwrap(), Outcome::Added(_)) && !files[0].exists());
        assert!(matches!(put(&files[0], false).unwrap(), Outcome::Added(_)));
        assert!(matches!(put(&files[0], false).unwrap(), Outcome::Already(_)));
        std::fs::write(&files[0], "---\nname: roll\n---\nolder").unwrap();
        assert!(matches!(put(&files[0], false).unwrap(), Outcome::Added(_)));
        assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), SKILL);
        std::fs::write(&files[0], "---\nname: dice\n---\nmine").unwrap();
        assert!(matches!(put(&files[0], false).unwrap(), Outcome::Skipped(_)));
        assert!(std::fs::read_to_string(&files[0]).unwrap().ends_with("mine"));
    }
}
