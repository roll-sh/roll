//! Gitea, Forgejo and Codeberg: one REST API (`/api/v1`).
//!
//! To come: `Client` (a [`crate::Forge`]), and `verify` / `parse` for its webhooks, which
//! authenticate with `X-Gitea-Signature` / `X-Forgejo-Signature` (HMAC-SHA256 of the body, hex).
