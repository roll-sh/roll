//! Other builders' config files, read at detection: Heroku's `Aptfile` (its apt buildpack),
//! Railway's `nixpacks.toml` (Nixpacks) and `railpack.json` (Railpack). A repo moving from either
//! has them already, so what they say is taken where roll has the same thing: system packages,
//! the install, build and start commands, and which provider builds the tree.
//!
//! What the service or `roll.toml` sets wins over them, and they win over what roll detects.
//! Every value taken is named in the plan's notes with its file, and so is everything that has no
//! equivalent here. A file that doesn't parse is a note too, never a failed build. Nothing from a
//! `variables` table becomes a value in the image: only its names are said.
//!
//! The keys are the ones their docs give (nixpacks.com/docs/configuration/file,
//! railpack.com/config/file). Railpack's `packages` are tool versions (`node = "22"`), not apt
//! packages: those are `buildAptPackages` and `deploy.aptPackages`.

use serde_json::Value;

use crate::{Overrides, Plan, Provider, Tree, packages, static_site};

/// The files read, in the order their commands and provider win: Railway's current builder
/// before its older one. Their packages are all installed.
pub(crate) const FILES: [&str; 3] = ["railpack.json", "nixpacks.toml", "Aptfile"];

/// The most one of them may weigh to be read; a real one is a few hundred bytes.
const MAX_BYTES: usize = 64 << 10;
/// The longest command taken (what the API takes for `build.install`, `build.build`, `build.start`).
const MAX_COMMAND: usize = 2000;
/// How many names a note lists before "and N more".
const SHOWN: usize = 8;
/// Why a file's command or provider isn't taken ([`crate::BuilderFiles::Note`]), and how to.
pub(crate) const NOT_TAKEN: &str = "not taken, as this service was made before roll read other builders' files (set build.read_builder_files to true to take them)";

/// A command's parts as a file wrote them: `None` is its `"..."`, standing for what roll detects.
type Parts = Vec<Option<String>>;

/// The commands a plan runs that these files can name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    Install,
    Build,
    Start,
}

impl Slot {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Slot::Install => "install",
            Slot::Build => "build",
            Slot::Start => "start",
        }
    }
}

/// What the tree's files say, before anything is decided.
#[derive(Default)]
pub(crate) struct Found {
    /// Each file's command for a slot, the winning file first.
    commands: Vec<(Slot, &'static str, Parts)>,
    /// Package names already checked, with their file.
    packages: Vec<(&'static str, String)>,
    /// The provider a file names, and the file.
    pub(crate) provider: Option<(&'static str, Provider)>,
    pub(crate) notes: Vec<String>,
}

/// What [`Found::fill`] took.
pub(crate) struct Taken {
    /// The overrides the plan is detected with.
    pub(crate) overrides: Overrides,
    /// The commands that came from a file.
    pub(crate) commands: Vec<(Slot, &'static str)>,
    /// The packages that came from a file, by file.
    pub(crate) packages: Vec<(&'static str, Vec<String>)>,
}

/// The files of [`FILES`] the tree has, read.
pub(crate) fn read(tree: &dyn Tree) -> Found {
    let mut found = Found::default();
    for file in FILES {
        let Some(bytes) = tree.read(file) else { continue };
        if bytes.len() > MAX_BYTES {
            found.notes.push(format!("{file} is larger than {} KiB: not read", MAX_BYTES >> 10));
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            found.notes.push(format!("{file} isn't UTF-8: not read"));
            continue;
        };
        match file {
            "Aptfile" => found.aptfile(&text),
            "nixpacks.toml" => match toml::from_str::<toml::Table>(&text).map_err(|e| e.message().to_string()).and_then(|t| serde_json::to_value(t).map_err(|e| e.to_string())) {
                Ok(v) => found.nixpacks(&v),
                Err(why) => found.notes.push(format!("nixpacks.toml doesn't parse, so nothing is taken from it: {}", clean(&why))),
            },
            _ => match serde_json::from_str::<Value>(&jsonc(&text)) {
                Ok(v) if v.is_object() => found.railpack(&v),
                Ok(_) => found.notes.push("railpack.json isn't a JSON object, so nothing is taken from it".into()),
                Err(why) => found.notes.push(format!("railpack.json doesn't parse, so nothing is taken from it: {}", clean(&why.to_string()))),
            },
        }
    }
    found
}

/// The files of [`FILES`] the tree has, not read: `why` says how it builds, which is said.
pub(crate) fn unread(tree: &dyn Tree, why: &str) -> Found {
    let there: Vec<&str> = FILES.into_iter().filter(|f| tree.read(f).is_some()).collect();
    let notes = if there.is_empty() { Vec::new() } else { vec![format!("{} {} read: {why} says how it builds", there.join(", "), if there.len() == 1 { "isn't" } else { "aren't" })] };
    Found { notes, ..Default::default() }
}

impl Found {
    /// Heroku's apt buildpack: a package a line, `#` comments, a `.deb` by URL, `:repo:` lines.
    fn aptfile(&mut self, text: &str) {
        let (mut urls, mut repos, mut bad) = (Vec::new(), Vec::new(), Vec::new());
        for (i, line) in text.lines().enumerate() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            if l.starts_with(":repo:") {
                repos.push(i + 1);
            } else if l.contains("://") {
                urls.push(i + 1);
            } else if packages::name_ok(l) {
                self.packages.push(("Aptfile", l.to_string()));
            } else {
                bad.push(i + 1);
            }
        }
        // By line, never by content: a URL can hold a login.
        for (lines, what) in [
            (urls, "a .deb by URL isn't installed (roll installs packages by name: a Dockerfile can fetch it)"),
            (repos, "an apt repository of its own (:repo:) isn't added (a Dockerfile can add it)"),
            (bad, "not a package name roll takes (lowercase letters, digits and + - . : = ~ _)"),
        ] {
            if !lines.is_empty() {
                let at: Vec<String> = lines.iter().take(SHOWN).map(usize::to_string).collect();
                let more = if lines.len() > SHOWN { format!(" and {} more", lines.len() - SHOWN) } else { String::new() };
                self.notes.push(format!("Aptfile line{} {}{more}: {what}", if lines.len() == 1 { "" } else { "s" }, at.join(", ")));
            }
        }
    }

    /// Nixpacks' file: `providers`, `[variables]`, `[phases.<name>]` (`aptPkgs`, `nixPkgs`,
    /// `cmds`) and `[start] cmd`.
    fn nixpacks(&mut self, v: &Value) {
        const FILE: &str = "nixpacks.toml";
        let (mut nix, mut rest, mut other_phases) = (Vec::new(), Vec::new(), Vec::new());
        for (key, value) in v.as_object().into_iter().flatten() {
            match key.as_str() {
                "providers" => match strings(value) {
                    // `"..."` adds to what's detected (Nixpacks builds with several providers).
                    Some(names) if names.iter().any(|n| n == "...") => {
                        let added: Vec<String> = names.into_iter().filter(|n| n != "...").collect();
                        if !added.is_empty() {
                            self.notes.push(format!("{FILE}'s providers add {} to what's detected: roll builds with one provider (a Dockerfile can have both)", shown(&added)));
                        }
                    }
                    Some(names) => {
                        if let Some(first) = names.first() {
                            self.provider(FILE, first);
                        }
                        if names.len() > 1 {
                            self.notes.push(format!("{FILE}'s providers name {}: roll builds with one provider, the first (a Dockerfile can have them all)", shown(&names)));
                        }
                    }
                    None => self.unreadable(FILE, "providers", "a list of names"),
                },
                "variables" => self.variables(FILE, "variables", value),
                "phases" => {
                    for (phase, table) in value.as_object().into_iter().flatten() {
                        for (k, val) in table.as_object().into_iter().flatten() {
                            let at = format!("phases.{phase}.{k}");
                            match (k.as_str(), strings(val)) {
                                ("aptPkgs", Some(names)) => self.packages(FILE, &at, names),
                                ("nixPkgs" | "nixLibs", Some(names)) => nix.extend(names.into_iter().filter(|n| n != "...")),
                                ("cmds", Some(cmds)) => {
                                    let parts: Parts = cmds.into_iter().map(|c| (c != "...").then_some(c)).collect();
                                    match phase.as_str() {
                                        "install" => self.commands.push((Slot::Install, FILE, parts)),
                                        "build" => self.commands.push((Slot::Build, FILE, parts)),
                                        _ if parts.iter().any(Option::is_some) => other_phases.push(phase.clone()),
                                        _ => {}
                                    }
                                }
                                ("aptPkgs" | "nixPkgs" | "nixLibs" | "cmds", None) => self.unreadable(FILE, &at, "a list of strings"),
                                // Only an order, and roll's is install, then build.
                                ("dependsOn", _) => {}
                                _ => rest.push(at),
                            }
                        }
                    }
                }
                "start" => {
                    for (k, val) in value.as_object().into_iter().flatten() {
                        match (k.as_str(), val.as_str()) {
                            ("cmd", Some(cmd)) => self.commands.push((Slot::Start, FILE, vec![Some(cmd.to_string())])),
                            ("cmd", None) => self.unreadable(FILE, "start.cmd", "a command"),
                            _ => rest.push(format!("start.{k}")),
                        }
                    }
                }
                _ => rest.push(key.clone()),
            }
        }
        if !nix.is_empty() {
            self.notes.push(format!("{FILE}'s Nix packages ({}) aren't installed: roll has no Nix. Name the apt packages that hold them in packages", shown(&nix)));
        }
        self.left(FILE, other_phases, rest);
    }

    /// Railpack's file: `provider`, `buildAptPackages`, `packages`, `steps` and `deploy`.
    fn railpack(&mut self, v: &Value) {
        const FILE: &str = "railpack.json";
        let (mut rest, mut other_steps) = (Vec::new(), Vec::new());
        for (key, value) in v.as_object().into_iter().flatten() {
            match key.as_str() {
                "$schema" => {}
                "provider" => match value.as_str() {
                    Some(name) => self.provider(FILE, name),
                    None => self.unreadable(FILE, "provider", "a name"),
                },
                "buildAptPackages" => match strings(value) {
                    Some(names) => self.packages(FILE, key, names),
                    None => self.unreadable(FILE, key, "a list of strings"),
                },
                // Tool versions (mise's), not apt packages.
                "packages" => {
                    let tools: Vec<String> = value.as_object().into_iter().flatten().map(|(tool, version)| format!("{tool} {}", version.as_str().unwrap_or("?"))).collect();
                    if !tools.is_empty() {
                        self.notes.push(format!("{FILE}'s packages ({}) aren't read: roll takes a runtime's version from the repo's own files (.nvmrc, engines, .python-version, go.mod…)", shown(&tools)));
                    }
                }
                "steps" => {
                    for (step, table) in value.as_object().into_iter().flatten() {
                        for (k, val) in table.as_object().into_iter().flatten() {
                            match k.as_str() {
                                "commands" => {
                                    let Some(list) = val.as_array() else {
                                        self.unreadable(FILE, &format!("steps.{step}.commands"), "a list of commands");
                                        continue;
                                    };
                                    let (parts, skipped) = railpack_commands(list);
                                    if skipped > 0 {
                                        self.notes.push(format!("{FILE}'s {step} step has {skipped} command(s) that copy a file, write one or add to PATH: not run by roll (its Dockerfile copies the source and sets PATH itself)"));
                                    }
                                    match step.as_str() {
                                        "install" => self.commands.push((Slot::Install, FILE, parts)),
                                        "build" => self.commands.push((Slot::Build, FILE, parts)),
                                        _ if parts.iter().any(Option::is_some) => other_steps.push(step.clone()),
                                        _ => {}
                                    }
                                }
                                "variables" => self.variables(FILE, &format!("steps.{step}.variables"), val),
                                _ => rest.push(format!("steps.{step}.{k}")),
                            }
                        }
                    }
                }
                "deploy" => {
                    for (k, val) in value.as_object().into_iter().flatten() {
                        match k.as_str() {
                            "startCommand" => match val.as_str() {
                                Some(cmd) => self.commands.push((Slot::Start, FILE, vec![Some(cmd.to_string())])),
                                None => self.unreadable(FILE, "deploy.startCommand", "a command"),
                            },
                            "aptPackages" => match strings(val) {
                                Some(names) => self.packages(FILE, "deploy.aptPackages", names),
                                None => self.unreadable(FILE, "deploy.aptPackages", "a list of strings"),
                            },
                            "variables" => self.variables(FILE, "deploy.variables", val),
                            _ => rest.push(format!("deploy.{k}")),
                        }
                    }
                }
                _ => rest.push(key.clone()),
            }
        }
        self.left(FILE, other_steps, rest);
    }

    /// A provider's name as Nixpacks or Railpack spells it.
    fn provider(&mut self, file: &'static str, name: &str) {
        let provider = match name.to_ascii_lowercase().as_str() {
            "node" => Provider::Node,
            "deno" => Provider::Deno,
            "python" => Provider::Python,
            "go" | "golang" => Provider::Go,
            "rust" => Provider::Rust,
            "ruby" => Provider::Ruby,
            "php" => Provider::Php,
            "java" => Provider::Java,
            "dotnet" | "csharp" | "fsharp" => Provider::Dotnet,
            "elixir" => Provider::Elixir,
            "scala" => Provider::Scala,
            "clojure" => Provider::Clojure,
            "gleam" => Provider::Gleam,
            "swift" => Provider::Swift,
            "dart" => Provider::Dart,
            "staticfile" => Provider::Static,
            "shell" => Provider::Shell,
            _ => {
                self.notes.push(format!("{file} names the provider {}, which roll doesn't have: its own detection decides", shown(&[name.to_string()])));
                return;
            }
        };
        // The first file to name one wins ([`FILES`]' order).
        if self.provider.is_none() {
            self.provider = Some((file, provider));
        }
    }

    /// Apt packages a file names: the ones whose names roll takes.
    fn packages(&mut self, file: &'static str, key: &str, names: Vec<String>) {
        let (ok, bad): (Vec<String>, Vec<String>) = names.into_iter().filter(|n| n != "...").partition(|n| packages::name_ok(n));
        self.packages.extend(ok.into_iter().map(|n| (file, n)));
        if !bad.is_empty() {
            self.notes.push(format!("{file}'s {key}: {} skipped, not a package name roll takes (lowercase letters, digits and + - . : = ~ _)", shown(&bad)));
        }
    }

    /// A table of variables: its names said, its values never read into the plan.
    fn variables(&mut self, file: &str, key: &str, value: &Value) {
        let names: Vec<String> = value.as_object().into_iter().flatten().map(|(k, _)| k.clone()).filter(|k| k.len() <= 128 && k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).collect();
        if !names.is_empty() {
            self.notes.push(format!("{file}'s {key} ({}) aren't set in the image or on the service: add the ones the app needs to the service's variables", shown(&names)));
        }
    }

    fn unreadable(&mut self, file: &str, key: &str, want: &str) {
        self.notes.push(format!("{file}'s {} isn't {want}: not read", clean(key)));
    }

    /// The phases or steps whose commands roll doesn't run, and the keys with no equivalent.
    fn left(&mut self, file: &str, phases: Vec<String>, keys: Vec<String>) {
        if !phases.is_empty() {
            self.notes.push(format!("{file}'s {} commands aren't run (roll runs install, then build): put them in its build", shown(&phases)));
        }
        if !keys.is_empty() {
            self.notes.push(format!("{file}'s {} {} no equivalent in roll: not carried over", shown(&keys), if keys.len() == 1 { "has" } else { "have" }));
        }
    }

    /// `set` (the service's settings and `roll.toml`'s, trimmed) with what the files say where it
    /// says nothing. `detected` is the plan without them: their `"..."` stands for its commands,
    /// and a static site keeps serving its files. `procfile` is the process whose Procfile line
    /// names this service's start.
    ///
    /// Not `apply`ing them ([`crate::BuilderFiles::Note`]), a command that would change the
    /// plan's is said instead of taken.
    pub(crate) fn fill(&mut self, set: &Overrides, detected: Option<&Plan>, procfile: Option<&str>, apply: bool) -> Taken {
        let mut o = set.clone();
        let mut commands = Vec::new();
        let site = detected.is_some_and(|p| p.start.as_deref() == Some(static_site::START));
        for slot in [Slot::Install, Slot::Build, Slot::Start] {
            let (into, found) = match slot {
                Slot::Install => (&mut o.install, detected.and_then(|p| p.install.as_deref())),
                Slot::Build => (&mut o.build, detected.and_then(|p| p.build.as_deref())),
                Slot::Start => (&mut o.start, detected.and_then(|p| p.start.as_deref())),
            };
            let mut from: Option<&str> = None;
            for (_, file, parts) in self.commands.iter().filter(|(s, ..)| *s == slot) {
                let unused = if into.is_some() && from.is_none() {
                    Some("the service or roll.toml sets one".to_string())
                } else if let Some(winner) = from {
                    Some(format!("{winner} names one"))
                } else if slot == Slot::Start && procfile.is_some() {
                    procfile.map(|p| format!("the Procfile's {p} names this service's command"))
                } else if site && slot == Slot::Start {
                    Some("a static site's files are served and nothing runs (set start to run it)".to_string())
                } else if site && found.is_none() {
                    Some("this static site has no step of its own to run it in".to_string())
                } else {
                    let cmd = parts.iter().filter_map(|p| p.as_deref().or(found)).map(str::trim).filter(|c| !c.is_empty()).collect::<Vec<_>>().join(" && ");
                    if cmd.is_empty() {
                        continue;
                    }
                    if cmd.len() > MAX_COMMAND || cmd.contains('\0') {
                        Some(format!("a command is at most {MAX_COMMAND} characters"))
                    } else if !apply {
                        if found != Some(cmd.as_str()) {
                            self.notes.push(format!("{file}'s {} would be {}: {NOT_TAKEN}", slot.name(), clean(&cmd)));
                        }
                        continue;
                    } else {
                        *into = Some(cmd);
                        from = Some(file);
                        commands.push((slot, *file));
                        continue;
                    }
                };
                if let Some(why) = unused {
                    self.notes.push(format!("{file}'s {} isn't used: {why}", slot.name()));
                }
            }
        }
        // The service's and roll.toml's first, and theirs wins where both pin a package.
        let name = |p: &str| p.split('=').next().unwrap_or(p).to_string();
        let mut by_file: Vec<(&'static str, Vec<String>)> = Vec::new();
        let mut over = 0;
        for (file, package) in &self.packages {
            if o.packages.iter().any(|p| name(p) == name(package)) {
                continue;
            }
            if o.packages.len() >= packages::MAX {
                over += 1;
                continue;
            }
            o.packages.push(package.clone());
            match by_file.iter_mut().find(|(f, _)| f == file) {
                Some((_, list)) => list.push(package.clone()),
                None => by_file.push((file, vec![package.clone()])),
            }
        }
        if over > 0 {
            self.notes.push(format!("{over} more package(s) from the tree's files aren't installed: packages are at most {}", packages::MAX));
        }
        Taken { overrides: o, commands, packages: by_file }
    }
}

/// A Railpack step's commands: the ones that run something (a string, or `{ "cmd": … }`), and
/// how many do something else (`{ "path": … }`, a copy, a file).
fn railpack_commands(list: &[Value]) -> (Parts, usize) {
    let (mut parts, mut skipped) = (Parts::new(), 0);
    for c in list {
        match c {
            Value::String(s) if s == "..." => parts.push(None),
            // Its shorthand: `RUN:` is a command, `PATH:` and `COPY:` aren't.
            Value::String(s) if s.starts_with("PATH:") || s.starts_with("COPY:") => skipped += 1,
            Value::String(s) => parts.push(Some(s.strip_prefix("RUN:").unwrap_or(s).to_string())),
            Value::Object(o) => match o.get("cmd").and_then(Value::as_str) {
                Some(cmd) => parts.push(Some(cmd.to_string())),
                None => skipped += 1,
            },
            _ => skipped += 1,
        }
    }
    (parts, skipped)
}

/// A list of strings, or `None` for anything else.
fn strings(v: &Value) -> Option<Vec<String>> {
    v.as_array()?.iter().map(|s| s.as_str().map(String::from)).collect()
}

/// Text from a file, fit for a note: one line, bounded.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(120).collect()
}

/// Names from a file, fit for a note: the first few, each bounded.
fn shown(names: &[String]) -> String {
    let mut out = names.iter().take(SHOWN).map(|n| n.chars().filter(|c| !c.is_control()).take(60).collect::<String>()).collect::<Vec<_>>().join(", ");
    if names.len() > SHOWN {
        out.push_str(&format!(" and {} more", names.len() - SHOWN));
    }
    out
}

/// A provider as the plan names it (`node`, `python`).
pub(crate) fn provider_name(p: Provider) -> String {
    serde_json::to_value(p).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

/// JSON without its comments (`//`, `/* */`) and trailing commas: railpack.json may have both.
fn jsonc(text: &str) -> String {
    let b = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        match b[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                out.extend_from_slice(&b[start..i]);
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(b.len());
            }
            c => {
                if matches!(c, b'}' | b']')
                    && let Some(last) = out.iter().rposition(|c: &u8| !c.is_ascii_whitespace())
                    && out[last] == b','
                {
                    out.remove(last);
                }
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use crate::tests::tree;
    use crate::{Error, Overrides, Plan, Provider, plan};

    const NODE: (&str, &str) = ("package.json", r#"{"scripts":{"build":"tsc","start":"node index.js"}}"#);

    fn web(files: &[(&str, &str)], o: Overrides) -> Plan {
        plan(&tree(files), &Overrides { process: Some("web".into()), ..o }).unwrap()
    }

    #[track_caller]
    fn says(p: &Plan, note: &str) {
        assert!(p.notes.iter().any(|n| n.contains(note)), "no note with {note:?} in {:#?}", p.notes);
    }

    #[test]
    fn an_aptfiles_packages_are_installed() {
        let aptfile = "# what the app needs\nffmpeg\n\nlibvips42=8.14.1-3\nhttps://user:pw@example.com/tool.deb\n:repo:deb https://example.com/apt stable main\nNot A Package\n";
        let p = web(&[NODE, ("Aptfile", aptfile)], Overrides::default());
        assert!(p.dockerfile.contains("apt-get install -y --no-install-recommends ffmpeg libvips42=8.14.1-3 &&"), "{}", p.dockerfile);
        says(&p, "packages from Aptfile: ffmpeg, libvips42=8.14.1-3");
        says(&p, "Aptfile line 5: a .deb by URL isn't installed");
        says(&p, "Aptfile line 6: an apt repository of its own");
        says(&p, "Aptfile line 7: not a package name");
        assert!(!p.notes.iter().any(|n| n.contains("user:pw")) && !p.dockerfile.contains("example.com"), "a line roll doesn't take is never echoed");
        // Where nothing can install them, the build goes on and says so (set in the service, it's an error).
        let site = web(&[("index.html", "<h1>hi</h1>"), ("Aptfile", "ffmpeg\n")], Overrides::default());
        says(&site, "packages from Aptfile aren't installed: a static site");
        assert!(matches!(plan(&tree(&[("index.html", ""), ("Aptfile", "ffmpeg\n")]), &Overrides { packages: vec!["curl".into()], ..Overrides::default() }), Err(Error::Packages(_))));
        let own = web(&[("Dockerfile", "FROM alpine\n"), ("Aptfile", "ffmpeg\n")], Overrides::default());
        says(&own, "Aptfile isn't read: the tree's own Dockerfile says how it builds");
        assert!(!own.dockerfile.contains("ffmpeg"));
    }

    #[test]
    fn nixpacks_toml_names_the_provider_the_packages_and_the_commands() {
        let nixpacks = r#"
providers = ["python"]

[variables]
DJANGO_SECRET = "not-for-the-image"
NODE_ENV = "production"

[phases.setup]
nixPkgs = ["...", "cowsay"]
aptPkgs = ["...", "wget"]
cacheDirectories = [".cache"]

[phases.install]
cmds = ["pip install -r requirements.txt --no-deps"]

[phases.build]
cmds = ["python manage.py collectstatic --noinput", "python manage.py compress"]

[phases.lint]
cmds = ["ruff check"]

[start]
cmd = "gunicorn app.wsgi"
runImage = "debian:bookworm-slim"
"#;
        let files = [NODE, ("requirements.txt", "django\ngunicorn\n"), ("manage.py", ""), ("nixpacks.toml", nixpacks)];
        let p = web(&files, Overrides::default());
        assert_eq!(p.provider, Provider::Python);
        assert!(!p.notes.iter().any(|n| n.starts_with("provider from")), "roll's own detection says Python too, so the file decided nothing: {:#?}", p.notes);
        assert_eq!((p.install.as_deref(), p.build.as_deref(), p.start.as_deref()), (Some("pip install -r requirements.txt --no-deps"), Some("python manage.py collectstatic --noinput && python manage.py compress"), Some("gunicorn app.wsgi")));
        for note in ["install from nixpacks.toml: pip install", "build from nixpacks.toml: python manage.py collectstatic", "start from nixpacks.toml: gunicorn app.wsgi", "packages from nixpacks.toml: wget"] {
            says(&p, note);
        }
        assert!(!p.notes.iter().any(|n| n.contains("is set in the service")), "{:#?}", p.notes);
        assert!(p.dockerfile.contains("--no-install-recommends wget &&") && p.dockerfile.contains("gunicorn app.wsgi"), "{}", p.dockerfile);
        says(&p, "nixpacks.toml's Nix packages (cowsay) aren't installed: roll has no Nix");
        says(&p, "nixpacks.toml's variables (DJANGO_SECRET, NODE_ENV) aren't set in the image");
        assert!(!p.dockerfile.contains("not-for-the-image") && !p.dockerfile.contains("NODE_ENV") && !p.notes.iter().any(|n| n.contains("not-for-the-image")), "a variable's value goes nowhere");
        says(&p, "nixpacks.toml's lint commands aren't run");
        says(&p, "nixpacks.toml's phases.setup.cacheDirectories, start.runImage have no equivalent in roll");
        // A service made before roll read these files: what they'd change is said, not taken, and
        // its packages (which only add) still are.
        let note = Overrides { builder_files: crate::BuilderFiles::Note, ..Overrides::default() };
        let old = web(&files, note.clone());
        assert!(old.start.as_deref() != Some("gunicorn app.wsgi") && old.install.as_deref() != p.install.as_deref(), "{old:#?}");
        says(&old, "nixpacks.toml's start would be gunicorn app.wsgi: not taken, as this service was made before roll read other builders' files (set build.read_builder_files to true");
        says(&old, "nixpacks.toml's install would be pip install");
        assert!(old.dockerfile.contains("--no-install-recommends wget &&") && !old.notes.iter().any(|n| n.contains("from nixpacks.toml: gunicorn")), "{:#?}", old.notes);
        let node = web(&[NODE, ("nixpacks.toml", "providers = [\"python\"]")], note);
        assert_eq!(node.provider, Provider::Node);
        says(&node, "nixpacks.toml would build it as python, not node: not taken");
        // One that doesn't parse is said, and the build is roll's own.
        let broken = web(&[NODE, ("nixpacks.toml", "[phases.build\ncmds = 1")], Overrides::default());
        says(&broken, "nixpacks.toml doesn't parse, so nothing is taken from it");
        assert_eq!((broken.provider, broken.start.as_deref()), (Provider::Node, Some("node index.js")));
    }

    #[test]
    fn railpack_json_names_the_provider_the_packages_and_the_commands() {
        let railpack = r#"{
  "$schema": "https://schema.railpack.com",
  // Comments and trailing commas are its own.
  "provider": "node",
  "buildAptPackages": ["git"],
  "packages": { "node": "22" },
  "caches": { "npm": { "directory": "/root/.npm" } },
  "steps": {
    "install": { "commands": ["npm ci --ignore-scripts"] },
    "build": {
      "inputs": [{ "step": "install" }],
      "variables": { "API_URL": "https://example.com" },
      /* its own, then two more */
      "commands": ["...", { "cmd": "./after-build.sh", "customName": "after" }, { "path": "node_modules/.bin" }, "RUN:./last.sh"],
    },
    "migrate": { "commands": ["npx prisma generate"] }
  },
  "deploy": {
    "startCommand": "node dist/index.js",
    "aptPackages": ["ffmpeg"],
    "variables": { "LANG": "en_US.UTF-8" },
    "paths": ["/app/bin"],
  },
}"#;
        // Two providers could build this tree, and roll's order says Deno: the file says which.
        let files = [NODE, ("deno.json", "{}"), ("main.ts", ""), ("railpack.json", railpack)];
        assert_eq!(web(&files[..3], Overrides::default()).provider, Provider::Deno);
        let p = web(&files, Overrides::default());
        assert_eq!(p.provider, Provider::Node);
        says(&p, "provider from railpack.json: node (roll's own detection says deno)");
        assert_eq!((p.install.as_deref(), p.build.as_deref(), p.start.as_deref()), (Some("npm ci --ignore-scripts"), Some("npm run build && ./after-build.sh && ./last.sh"), Some("node dist/index.js")));
        for note in ["install from railpack.json: npm ci", "build from railpack.json: npm run build && ./after-build.sh", "start from railpack.json: node dist/index.js", "packages from railpack.json: git, ffmpeg"] {
            says(&p, note);
        }
        assert!(p.dockerfile.contains("--no-install-recommends git ffmpeg &&"), "{}", p.dockerfile);
        says(&p, "railpack.json's packages (node 22) aren't read");
        says(&p, "railpack.json's build step has 1 command(s) that copy a file, write one or add to PATH");
        says(&p, "railpack.json's steps.build.variables (API_URL) aren't set");
        says(&p, "railpack.json's deploy.variables (LANG) aren't set");
        says(&p, "railpack.json's migrate commands aren't run");
        says(&p, "railpack.json's caches, deploy.paths, steps.build.inputs have no equivalent in roll");
        assert!(!p.dockerfile.contains("example.com") && !p.dockerfile.contains("en_US"), "a variable's value goes nowhere");
        let broken = web(&[NODE, ("railpack.json", "{ \"deploy\": ")], Overrides::default());
        says(&broken, "railpack.json doesn't parse, so nothing is taken from it");
        assert_eq!(broken.start.as_deref(), Some("node index.js"));
    }

    #[test]
    fn the_service_wins_over_the_files_and_the_files_over_detection() {
        let nixpacks = ("nixpacks.toml", "[phases.setup]\naptPkgs = ['ffmpeg', 'libvips42', 'wget']\n[phases.build]\ncmds = ['make assets']\n[start]\ncmd = 'node nixpacks.js'\n");
        let railpack = ("railpack.json", r#"{"deploy": {"startCommand": "node railpack.js"}}"#);
        // What roll.toml (or the service) sets wins: its start, its pin of a package.
        let set = Overrides { start: Some("node set.js".into()), packages: vec!["libvips42=8.14.1-3".into()], ..Overrides::default() };
        let p = web(&[NODE, nixpacks, ("Aptfile", "curl\nffmpeg\n")], set);
        assert_eq!((p.build.as_deref(), p.start.as_deref()), (Some("make assets"), Some("node set.js")), "the file's build over the detected one");
        says(&p, "start is set in the service: node set.js");
        says(&p, "nixpacks.toml's start isn't used: the service or roll.toml sets one");
        says(&p, "build from nixpacks.toml: make assets");
        assert!(p.dockerfile.contains("--no-install-recommends libvips42=8.14.1-3 ffmpeg wget curl &&"), "the set ones first, each once: {}", p.dockerfile);
        says(&p, "packages from nixpacks.toml: ffmpeg, wget");
        says(&p, "packages from Aptfile: curl");
        // Railway's current builder's file over its older one's.
        let both = web(&[NODE, nixpacks, railpack], Overrides::default());
        assert_eq!(both.start.as_deref(), Some("node railpack.js"));
        says(&both, "nixpacks.toml's start isn't used: railpack.json names one");
        // A Procfile's line for this service's process is its command, as before these were read.
        let procfile = web(&[NODE, nixpacks, ("Procfile", "web: node procfile.js\n")], Overrides::default());
        assert_eq!((procfile.build.as_deref(), procfile.start.as_deref()), (Some("make assets"), Some("node procfile.js")));
        says(&procfile, "nixpacks.toml's start isn't used: the Procfile's web names this service's command");
        // A static site stays one: nothing runs, so nothing of a file's is started.
        let site = web(&[("index.html", "<h1>hi</h1>"), ("nixpacks.toml", "[phases.build]\ncmds = ['make']\n[start]\ncmd = 'npx serve'\n")], Overrides::default());
        assert_eq!((site.provider, site.build.as_deref(), site.start.as_deref()), (Provider::Static, None, Some(crate::STATIC_START)));
        says(&site, "nixpacks.toml's start isn't used: a static site's files are served");
        // A build the file names is one roll couldn't choose itself.
        let cargo = [("Cargo.toml", "[package]\nname = \"x\"\nversion = \"0.1.0\"\n"), ("src/bin/api.rs", ""), ("src/bin/worker.rs", "")];
        assert!(matches!(plan(&tree(&cargo), &Overrides::default()), Err(Error::Ambiguous(_))));
        let chosen = web(&[cargo[0], cargo[1], cargo[2], ("nixpacks.toml", "[phases.build]\ncmds = ['cargo build --release --bin api']\n")], Overrides::default());
        assert_eq!(chosen.build.as_deref(), Some("cargo build --release --bin api"));
    }
}
