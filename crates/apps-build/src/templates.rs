//! Services made from a template (docs/apps/README.md, "MySQL", "MongoDB" and "RabbitMQ"; Railway's
//! database templates, Render's private services): a database or broker roll has no product for, run as an image service of
//! the project. roll.toml's `[apps.<name>] template`, `roll apps create --template` and the
//! dashboard name one; roll apps fills in the rest when it makes the service
//! (`apps_control::template`). Text only.

/// MySQL 8.4 (its LTS line), the official image pinned by its index's digest (amd64 and arm64).
pub const MYSQL_IMAGE: &str = "mysql:8.4@sha256:dda33f32f0a2dce4cdbf3ffc3ea4db2a99d8f3fa4f22ad41986995f5b9fa46e5";

/// MongoDB 8, the official image pinned by its index's digest (amd64 and arm64).
pub const MONGODB_IMAGE: &str = "mongo:8@sha256:a387ca714af4a646dc05ae2006998315875726f93be45fe83be5f7076b636afa";

/// RabbitMQ 4 with its management plugin (the UI and HTTP API on 15672, private), the official
/// image pinned by its index's digest (amd64 and arm64).
pub const RABBITMQ_IMAGE: &str = "rabbitmq:4-management@sha256:d74949457982b2e9d353f8c983f6b490b3b19b83c75209761c338df4c886fc52";

/// The templates there are, by name.
pub const TEMPLATES: [&str; 3] = ["mysql", "mongodb", "rabbitmq"];

/// A template's image, pinned.
pub fn image(template: &str) -> Option<&'static str> {
    match template {
        "mysql" => Some(MYSQL_IMAGE),
        "mongodb" => Some(MONGODB_IMAGE),
        "rabbitmq" => Some(RABBITMQ_IMAGE),
        _ => None,
    }
}
