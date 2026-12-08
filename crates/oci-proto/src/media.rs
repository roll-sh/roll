//! Media types roll takes as manifests, and what a version is from its types.

pub const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
pub const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
pub const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
/// Refused: Docker schema 1 (signed and unsigned).
pub const DOCKER_SCHEMA1: [&str; 2] = ["application/vnd.docker.distribution.manifest.v1+json", "application/vnd.docker.distribution.manifest.v1+prettyjws"];

pub const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
pub const DOCKER_CONFIG: &str = "application/vnd.docker.container.image.v1+json";
pub const OCI_EMPTY: &str = "application/vnd.oci.empty.v1+json";
pub const HELM_CONFIG: &str = "application/vnd.cncf.helm.config.v1+json";
pub const WASM_CONFIGS: [&str; 2] = ["application/vnd.wasm.config.v0+json", "application/vnd.module.wasm.config.v1+json"];
pub const COSIGN_SIMPLE_SIGNING: &str = "application/vnd.dev.cosign.simplesigning.v1+json";
pub const COSIGN_SIG_ARTIFACT: &str = "application/vnd.dev.cosign.artifact.sig.v1+json";

/// The type without parameters, lowercased (`application/json; charset=utf-8` → `application/json`).
pub fn base(t: &str) -> String {
    t.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

pub fn is_index(t: &str) -> bool {
    t == OCI_INDEX || t == DOCKER_LIST
}

pub fn is_manifest(t: &str) -> bool {
    t == OCI_MANIFEST || t == DOCKER_MANIFEST || is_index(t)
}

/// A layer whose bytes the publisher serves elsewhere (`urls`): roll stores and fetches nothing.
pub fn non_distributable(t: &str) -> bool {
    t.contains(".foreign.") || t.contains("nondistributable")
}

pub fn is_image_config(t: &str) -> bool {
    t == OCI_CONFIG || t == DOCKER_CONFIG
}

/// What a manifest is, for a version's `kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Index,
    Helm,
    Wasm,
    Signature,
    Sbom,
    Attestation,
    Artifact,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Index => "index",
            Kind::Helm => "helm",
            Kind::Wasm => "wasm",
            Kind::Signature => "signature",
            Kind::Sbom => "sbom",
            Kind::Attestation => "attestation",
            Kind::Artifact => "artifact",
        }
    }

    /// A package's kind from its newest tagged version's: `container`, `helm`, `wasm`, `artifact`.
    pub fn package_kind(self) -> &'static str {
        match self {
            Kind::Image | Kind::Index => "container",
            Kind::Helm => "helm",
            Kind::Wasm => "wasm",
            _ => "artifact",
        }
    }
}

/// An artifact type (or a layer's media type) that says signature, SBOM or attestation.
pub fn kind_of_artifact(t: &str) -> Option<Kind> {
    let t = t.to_ascii_lowercase();
    if t == COSIGN_SIG_ARTIFACT || t == COSIGN_SIMPLE_SIGNING || t.contains("notary") && t.contains("signature") || t.starts_with("application/vnd.cncf.notary") {
        return Some(Kind::Signature);
    }
    if t.contains("spdx") || t.contains("cyclonedx") || t.contains("syft") {
        return Some(Kind::Sbom);
    }
    if t.contains("in-toto") || t.contains("dsse") || t.contains("sigstore.bundle") || t.contains("attestation") {
        return Some(Kind::Attestation);
    }
    None
}
