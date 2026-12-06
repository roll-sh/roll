//! Services made from a template (docs/apps/README.md, "MySQL" and "MongoDB"; Railway's database templates,
//! Render's private services): a database roll has no product for, run as an image service of
//! the project. roll.toml's `[apps.<name>] template`, `roll apps create --template` and the
//! dashboard name one; roll apps fills in the rest when it makes the service
//! (`apps_control::template`). Text only.

/// MySQL 8.4 (its LTS line), the official image pinned by its index's digest (amd64 and arm64).
pub const MYSQL_IMAGE: &str = "mysql:8.4@sha256:dda33f32f0a2dce4cdbf3ffc3ea4db2a99d8f3fa4f22ad41986995f5b9fa46e5";

/// MongoDB 8, the official image pinned by its index's digest (amd64 and arm64).
pub const MONGODB_IMAGE: &str = "mongo:8@sha256:a387ca714af4a646dc05ae2006998315875726f93be45fe83be5f7076b636afa";

/// The templates there are, by name.
pub const TEMPLATES: [&str; 2] = ["mysql", "mongodb"];

/// A template's image, pinned.
pub fn image(template: &str) -> Option<&'static str> {
    match template {
        "mysql" => Some(MYSQL_IMAGE),
        "mongodb" => Some(MONGODB_IMAGE),
        _ => None,
    }
}
