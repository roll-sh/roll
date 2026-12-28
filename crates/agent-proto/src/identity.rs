//! What makes projects and machines recognisable at a glance (docs/code/agents.md, "Identity";
//! docs/code/agents-design.md, "Identity"): a colour each, a project's logo or monogram, a
//! machine's kind.
//!
//! Ported from T3 Code: `ProjectIconColor`, the project icon overrides and `ProjectFaviconPath`
//! in `packages/contracts/src/project.ts`. roll's palette is its own: T3's has orange, amber and
//! yellow, which roll never uses, and blue, which on roll means busy.

use serde::{Deserialize, Serialize};

/// A categorical colour for a project or a machine. Each is a token pair (dark, light) in the
/// dashboard (`--id-<name>`). None of them is blue (the accent: busy, active), orange, amber or
/// yellow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityColor {
    Slate,
    Violet,
    Purple,
    Pink,
    Rose,
    Teal,
    Cyan,
    Green,
}

impl IdentityColor {
    pub const ALL: [IdentityColor; 8] = [
        IdentityColor::Slate,
        IdentityColor::Violet,
        IdentityColor::Purple,
        IdentityColor::Pink,
        IdentityColor::Rose,
        IdentityColor::Teal,
        IdentityColor::Cyan,
        IdentityColor::Green,
    ];
}

/// How a project shows itself. `project.update` sets it with the rest of its settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectIcon {
    /// The logo found in the project (`Project.logo`), else the monogram on its colour.
    #[default]
    Auto,
    /// The monogram on its colour even when the project has a logo; `text` replaces the letters
    /// made from the name (T3's monogram override).
    Monogram {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// An emoji on the project's colour.
    Emoji { emoji: String },
    /// A picture in the project, relative to it (T3's `faviconPath`). The daemon reads it into
    /// `Project.logo`; one it can't read shows the monogram.
    File { path: String },
}

impl ProjectIcon {
    /// Letters a monogram may have.
    pub const MAX_MONOGRAM: usize = 3;
    /// Bytes an emoji may have (a family or a flag with modifiers is a dozen code points).
    pub const MAX_EMOJI: usize = 32;
    /// Bytes a logo's path may have.
    pub const MAX_PATH: usize = 1024;
    /// What a logo may be, by extension (T3's list, less `.icns`, which browsers can't show).
    pub const EXTENSIONS: [&'static str; 8] = ["svg", "png", "ico", "gif", "webp", "jpg", "jpeg", "avif"];

    pub fn is_auto(&self) -> bool {
        self == &ProjectIcon::Auto
    }

    /// Trimmed, or why not (mirrored in `apps/dashboard/src/lib/agents-identity.ts`).
    pub fn check(self) -> Result<ProjectIcon, String> {
        let plain = |s: &str| !s.chars().any(|c| c.is_whitespace() || c.is_control());
        Ok(match self {
            ProjectIcon::Auto => ProjectIcon::Auto,
            ProjectIcon::Monogram { text } => {
                let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
                if let Some(t) = &text
                    && (t.chars().count() > Self::MAX_MONOGRAM || !plain(t) || !t.chars().next().is_some_and(char::is_alphanumeric))
                {
                    return Err(format!("a monogram is 1 to {} letters or digits", Self::MAX_MONOGRAM));
                }
                ProjectIcon::Monogram { text }
            }
            ProjectIcon::Emoji { emoji } => {
                let emoji = emoji.trim().to_string();
                if emoji.is_empty() || emoji.len() > Self::MAX_EMOJI || !plain(&emoji) || emoji.chars().any(|c| c.is_ascii()) {
                    return Err("an emoji is one emoji".into());
                }
                ProjectIcon::Emoji { emoji }
            }
            ProjectIcon::File { path } => {
                let path = path.trim().trim_start_matches("./").to_string();
                let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
                let inside = !path.starts_with('/') && !path.contains('\\') && path.split('/').all(|p| !p.is_empty() && p != "..");
                if path.is_empty() || path.len() > Self::MAX_PATH || !inside {
                    return Err("a logo's path is a file inside the project, like public/logo.svg".into());
                }
                if !ext.is_some_and(|e| Self::EXTENSIONS.contains(&e.as_str())) {
                    return Err(format!("a logo is a picture: {}", Self::EXTENSIONS.join(", ")));
                }
                ProjectIcon::File { path }
            }
        })
    }
}

/// A project's own logo, found by its daemon (T3's `ProjectFaviconResolver`): the picture a
/// `File` icon names, else the first of the well-known favicon and logo paths, else the icon an
/// `index.html` or root route links to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectLogo {
    /// Where it is, relative to the project.
    pub path: String,
    /// The picture as a `data:` URL: an SVG as found, anything else as a PNG at most
    /// [`ProjectLogo::MAX_PX`] square. At most [`ProjectLogo::MAX_URL`] bytes. Clients show it
    /// only as an image (`<img>`), never inline, so an SVG's scripts never run.
    pub url: String,
}

impl ProjectLogo {
    pub const MAX_URL: usize = 48 << 10;
    pub const MAX_PX: u32 = 64;
}

/// What a machine is, for its icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineKind {
    Laptop,
    Desktop,
    Server,
    /// A cloud machine (roll's sandboxes are).
    Cloud,
    Container,
}

/// A machine's colour: one of the ten colours a bot's face may have (the dashboard's `--bot-<name>`
/// tokens, one lightness, no orange). It's a faint tint behind the machine's card header, its row
/// and its dot in pickers, never text, a button or a state. Machines coloured before this palette
/// read as the nearest of it (`purple`, `rose`, `cyan`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineColor {
    Blue,
    #[serde(alias = "cyan")]
    Sky,
    Teal,
    Green,
    Lime,
    Yellow,
    #[serde(alias = "rose")]
    Red,
    Pink,
    #[serde(alias = "purple")]
    Violet,
    Slate,
}

impl MachineColor {
    pub const ALL: [MachineColor; 10] = [
        MachineColor::Blue,
        MachineColor::Sky,
        MachineColor::Teal,
        MachineColor::Green,
        MachineColor::Lime,
        MachineColor::Yellow,
        MachineColor::Red,
        MachineColor::Pink,
        MachineColor::Violet,
        MachineColor::Slate,
    ];
}

/// What a machine is for (docs/code/agents.md, "Roles"). One machine has one role; several may
/// share one. Three drive defaults, read fresh where they're used, and an explicit choice always
/// wins over them: `management` (bots' and leads' turns run there), `development` (new threads,
/// automations' "any connected machine") and `gateway` (the model gateway's host: it follows the
/// gateway when it moves). With several machines in a role, the default is the least busy awake one.
/// Anything else is a label the owner typed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum MachineRole {
    Management,
    Gateway,
    Development,
    Checks,
    Temporary,
    Custom(String),
}

impl MachineRole {
    /// Characters a custom role may have.
    pub const MAX_CUSTOM: usize = 32;
    pub const PRESETS: [MachineRole; 5] = [MachineRole::Management, MachineRole::Gateway, MachineRole::Development, MachineRole::Checks, MachineRole::Temporary];

    pub fn as_str(&self) -> &str {
        match self {
            MachineRole::Management => "management",
            MachineRole::Gateway => "gateway",
            MachineRole::Development => "development",
            MachineRole::Checks => "checks",
            MachineRole::Temporary => "temporary",
            MachineRole::Custom(s) => s,
        }
    }

    /// How people read it ("Checks & previews"; a custom role as typed), as the dashboard's `roleLabel`.
    pub fn label(&self) -> &str {
        match self {
            MachineRole::Management => "Management",
            MachineRole::Gateway => "Gateway",
            MachineRole::Development => "Development",
            MachineRole::Checks => "Checks & previews",
            MachineRole::Temporary => "Temporary",
            MachineRole::Custom(s) => s,
        }
    }

    /// A role as typed: a preset by its name (any case; "Checks & previews" too), else a custom
    /// one, trimmed, one line, 1 to [`MachineRole::MAX_CUSTOM`] characters (mirrored in
    /// `apps/dashboard/src/lib/machine-roles.ts`).
    pub fn parse(s: &str) -> Result<MachineRole, String> {
        let t = s.trim();
        let preset = match t.to_lowercase().as_str() {
            "management" => Some(MachineRole::Management),
            "gateway" => Some(MachineRole::Gateway),
            "development" => Some(MachineRole::Development),
            "checks" | "checks & previews" | "checks and previews" | "previews" => Some(MachineRole::Checks),
            "temporary" => Some(MachineRole::Temporary),
            _ => None,
        };
        if let Some(p) = preset {
            return Ok(p);
        }
        if t.is_empty() || t.chars().count() > Self::MAX_CUSTOM || t.chars().any(char::is_control) {
            return Err(format!("a role is 1 to {} characters on one line", Self::MAX_CUSTOM));
        }
        Ok(MachineRole::Custom(t.to_string()))
    }
}

impl From<String> for MachineRole {
    fn from(s: String) -> MachineRole {
        MachineRole::parse(&s).unwrap_or(MachineRole::Custom(s))
    }
}

impl From<MachineRole> for String {
    fn from(r: MachineRole) -> String {
        r.as_str().to_string()
    }
}

/// How long a temporary machine lives: `{"idle_minutes": N}` (a sandbox only: deleted instead of
/// put to sleep, once nothing went on there for N minutes), `{"idle_hours": N}` (deleted N hours
/// after it was last used) or `{"at": <ms>}` (deleted then).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineLifetime {
    IdleMinutes(u32),
    IdleHours(u32),
    At(crate::Millis),
}

impl MachineLifetime {
    /// Hours an idle lifetime may be: a year.
    pub const MAX_IDLE_HOURS: u32 = 24 * 366;
    /// Minutes one may be: a day.
    pub const MAX_IDLE_MINUTES: u32 = 24 * 60;

    pub fn check(self) -> Result<MachineLifetime, String> {
        match self {
            MachineLifetime::IdleMinutes(m) if m == 0 || m > Self::MAX_IDLE_MINUTES => Err(format!("idle_minutes is 1 to {}", Self::MAX_IDLE_MINUTES)),
            MachineLifetime::IdleHours(h) if h == 0 || h > Self::MAX_IDLE_HOURS => Err(format!("an idle lifetime is 1 to {} hours", Self::MAX_IDLE_HOURS)),
            l => Ok(l),
        }
    }

    /// When it ends, for a machine last used at `used_at`.
    pub fn ends(self, used_at: crate::Millis) -> crate::Millis {
        match self {
            MachineLifetime::IdleMinutes(m) => used_at.saturating_add(u64::from(m) * 60_000),
            MachineLifetime::IdleHours(h) => used_at.saturating_add(u64::from(h) * 3_600_000),
            MachineLifetime::At(at) => at,
        }
    }
}

/// A temporary machine as the relay sees it (`Machine.temporary`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Temporary {
    pub lifetime: MachineLifetime,
    /// When it goes, as things stand (an idle lifetime moves with each use; one in minutes only
    /// ends once the sandbox is idle, whatever this says while it works).
    pub expires_at: crate::Millis,
    /// Past its time and not deleted, and why: it hosts the gateway, or threads are running on
    /// it. It waits, and its owner was asked. Unset otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
}

/// How a machine shows itself and what it's for, set by its owner on the relay with its name
/// (`PATCH …/machines/{machine}`), so an offline machine or a sleeping sandbox has it too.
/// Unset: a colour from the machine's id, a kind from its OS (a sandbox is `cloud`), no role.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineAppearance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<MachineColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MachineKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<MachineRole>,
    /// Free words to filter by, each 1 to [`MachineAppearance::MAX_TAG`] characters, at most
    /// [`MachineAppearance::MAX_TAGS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl MachineAppearance {
    pub const MAX_TAGS: usize = 16;
    pub const MAX_TAG: usize = 32;

    pub fn is_empty(&self) -> bool {
        self == &MachineAppearance::default()
    }

    /// Tags as kept: trimmed, one line, each once (any case), in the order given.
    pub fn check_tags(tags: Vec<String>) -> Result<Vec<String>, String> {
        let mut out: Vec<String> = Vec::new();
        for t in tags {
            let t = t.trim().to_string();
            if t.is_empty() {
                continue;
            }
            if t.chars().count() > Self::MAX_TAG || t.chars().any(char::is_control) {
                return Err(format!("a tag is 1 to {} characters on one line", Self::MAX_TAG));
            }
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&t)) {
                out.push(t);
            }
        }
        if out.len() > Self::MAX_TAGS {
            return Err(format!("at most {} tags", Self::MAX_TAGS));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_checked() {
        let mono = |t: &str| ProjectIcon::Monogram { text: Some(t.into()) }.check();
        assert_eq!(mono(" rl ").unwrap(), ProjectIcon::Monogram { text: Some("rl".into()) });
        assert_eq!(mono("  ").unwrap(), ProjectIcon::Monogram { text: None });
        assert!(mono("ROLL").is_err());
        assert!(mono("a b").is_err());
        assert!(mono("-x").is_err());
        let emoji = |e: &str| ProjectIcon::Emoji { emoji: e.into() }.check();
        assert!(emoji("🦀").is_ok());
        assert!(emoji("👨‍👩‍👧").is_ok());
        assert!(emoji("x").is_err());
        assert!(emoji("").is_err());
        let file = |p: &str| ProjectIcon::File { path: p.into() }.check();
        assert_eq!(file("./public/logo.svg").unwrap(), ProjectIcon::File { path: "public/logo.svg".into() });
        assert!(file("../x.png").is_err());
        assert!(file("/etc/x.png").is_err());
        assert!(file("a//b.png").is_err());
        assert!(file("logo.txt").is_err());
        assert!(file("AppIcon.icns").is_err());

        // Unset identity fields stay off the wire.
        assert_eq!(serde_json::to_string(&MachineAppearance::default()).unwrap(), "{}");
        // Colours from before the bots' palette read as the nearest of it.
        let old: MachineAppearance = serde_json::from_str(r#"{"color":"purple","role":"Checks & previews","tags":["gpu"]}"#).unwrap();
        assert_eq!((old.color, old.role.clone()), (Some(MachineColor::Violet), Some(MachineRole::Checks)));
        assert_eq!(serde_json::to_value(&old).unwrap(), serde_json::json!({ "color": "violet", "role": "checks", "tags": ["gpu"] }));
        assert_eq!(MachineRole::parse(" eval box ").unwrap(), MachineRole::Custom("eval box".into()));
        assert!(MachineRole::parse("").is_err());
        assert_eq!(MachineAppearance::check_tags(vec![" gpu ".into(), "GPU".into(), "".into(), "eu".into()]).unwrap(), vec!["gpu", "eu"]);
        assert_eq!(serde_json::to_string(&MachineLifetime::IdleHours(24)).unwrap(), r#"{"idle_hours":24}"#);
        assert!(MachineLifetime::IdleHours(0).check().is_err());
        assert_eq!(serde_json::to_string(&ProjectIcon::Auto).unwrap(), r#"{"kind":"auto"}"#);
        let m: ProjectIcon = serde_json::from_str(r#"{"kind":"monogram"}"#).unwrap();
        assert_eq!(m, ProjectIcon::Monogram { text: None });
    }
}
