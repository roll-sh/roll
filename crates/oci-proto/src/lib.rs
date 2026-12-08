//! roll packages' wire format: the OCI Distribution Specification v1.1 and Docker's token
//! authentication, with no I/O (docs/packages/README.md). Everything a registry client sends is
//! parsed here, and this is the only parser: digests and the streaming hasher, names, tags and
//! references, media types, manifests and indexes (validated with bounds before anything is
//! believed), `Range`, token scopes, the `WWW-Authenticate` challenge, error bodies and `Link`
//! pagination.

pub mod auth;
pub mod digest;
pub mod error;
pub mod manifest;
pub mod media;
pub mod names;
pub mod range;

pub use digest::{Digest, Hasher};
pub use error::{Code, OciError};
pub use names::{Reference, Route};

/// The largest manifest roll reads (`413` past it).
pub const MAX_MANIFEST_BYTES: usize = 4 << 20;
/// The largest config blob read at push to learn the platform and labels.
pub const MAX_CONFIG_READ: u64 = 1 << 20;
/// Layers in one manifest, entries in one index.
pub const MAX_LAYERS: usize = 1000;
pub const MAX_INDEX_ENTRIES: usize = 1000;
/// Annotations in one manifest, keys and values together.
pub const MAX_ANNOTATION_BYTES: usize = 64 << 10;
/// One kept annotation's value.
pub const MAX_KEPT_VALUE: usize = 4 << 10;
/// A page of tags or referrers.
pub const MAX_PAGE: usize = 1000;
/// Nesting a manifest's JSON may have.
pub const MAX_JSON_DEPTH: usize = 32;

/// Every response's `Docker-Distribution-API-Version`.
pub const API_VERSION: &str = "registry/2.0";
