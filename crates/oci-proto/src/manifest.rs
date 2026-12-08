//! Reading a pushed manifest or index: capped, depth-limited, every count bounded, every digest
//! parsed, every size in range, media types allow-listed, Docker schema 1 refused. The bytes are
//! kept verbatim by the caller; this only says what they are.

use crate::digest::Digest;
use crate::error::{Code, OciError};
use crate::media::{self, Kind};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
pub struct Platform {
    pub os: String,
    pub architecture: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub variant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub os_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub media_type: String,
    pub digest: Digest,
    pub size: u64,
    pub artifact_type: Option<String>,
    pub platform: Option<Platform>,
    pub annotations: BTreeMap<String, String>,
    /// A non-distributable layer's: the publisher's, never fetched by roll.
    pub urls: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    /// An image manifest (or an artifact's).
    Image { config: Box<Descriptor>, layers: Vec<Descriptor> },
    Index { manifests: Vec<Descriptor> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// The effective media type: the body's `mediaType`, else `Content-Type`.
    pub media_type: String,
    pub artifact_type: Option<String>,
    pub body: Body,
    pub subject: Option<Descriptor>,
    pub annotations: BTreeMap<String, String>,
}

/// The annotations roll keeps on a version.
pub const KEPT: [&str; 9] = [
    "org.opencontainers.image.title",
    "org.opencontainers.image.description",
    "org.opencontainers.image.source",
    "org.opencontainers.image.revision",
    "org.opencontainers.image.version",
    "org.opencontainers.image.created",
    "org.opencontainers.image.licenses",
    "org.opencontainers.image.url",
    "org.opencontainers.image.documentation",
];

fn invalid(why: impl Into<String>) -> OciError {
    OciError::msg(Code::ManifestInvalid, why)
}

/// Whether `bytes` nests JSON deeper than `max` (strings skipped).
pub fn too_deep(bytes: &[u8], max: usize) -> bool {
    let (mut depth, mut in_str, mut esc) = (0usize, false, false);
    for &b in bytes {
        if in_str {
            match (esc, b) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > max {
                    return true;
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// Parse and check a pushed manifest. `content_type` is the request's; `max_blob` bounds every
/// descriptor's size.
pub fn parse(bytes: &[u8], content_type: Option<&str>, max_blob: u64) -> Result<Manifest, OciError> {
    if bytes.len() > crate::MAX_MANIFEST_BYTES {
        return Err(OciError::msg(Code::SizeInvalid, "a manifest is at most 4 MiB").with_status(413));
    }
    if too_deep(bytes, crate::MAX_JSON_DEPTH) {
        return Err(invalid("the manifest nests too deep"));
    }
    let v: Value = serde_json::from_slice(bytes).map_err(|e| invalid(format!("the manifest isn't JSON: {e}")))?;
    let o = v.as_object().ok_or_else(|| invalid("the manifest isn't a JSON object"))?;
    let ct = content_type.map(media::base).filter(|t| !t.is_empty());
    let body_type = match o.get("mediaType") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(media::base(s)),
        Some(_) => return Err(invalid("mediaType must be a string")),
    };
    for t in [&ct, &body_type].into_iter().flatten() {
        if media::DOCKER_SCHEMA1.contains(&t.as_str()) {
            return Err(invalid("Docker schema 1 manifests aren't taken: push with a current client"));
        }
    }
    let media_type = match (&body_type, &ct) {
        (Some(b), Some(c)) if media::is_manifest(c) && b != c => return Err(invalid(format!("mediaType {b} isn't the Content-Type {c}"))),
        (Some(b), _) => b.clone(),
        (None, Some(c)) if media::is_manifest(c) => c.clone(),
        // Neither says: the shape does (OCI allows a manifest without mediaType).
        (None, _) if o.contains_key("manifests") => media::OCI_INDEX.to_string(),
        (None, _) if o.contains_key("config") => media::OCI_MANIFEST.to_string(),
        (None, _) => return Err(invalid("the manifest has no media type")),
    };
    if !media::is_manifest(&media_type) {
        return Err(invalid(format!("{media_type} isn't a manifest type roll takes")));
    }
    if o.get("schemaVersion").and_then(Value::as_i64) != Some(2) {
        return Err(invalid("schemaVersion must be 2"));
    }
    let annotations = annotations(o.get("annotations"), "annotations")?;
    let mut annotation_bytes = size_of(&annotations);
    let artifact_type = opt_str(o, "artifactType")?;
    let subject = match o.get("subject") {
        None | Some(Value::Null) => None,
        Some(d) => Some(descriptor(d, "subject", max_blob, &mut annotation_bytes)?),
    };
    let body = if media::is_index(&media_type) {
        let list = o.get("manifests").and_then(Value::as_array).ok_or_else(|| invalid("an index needs manifests"))?;
        if list.len() > crate::MAX_INDEX_ENTRIES {
            return Err(invalid(format!("an index lists at most {} manifests", crate::MAX_INDEX_ENTRIES)));
        }
        let manifests = list.iter().enumerate().map(|(i, d)| descriptor(d, &format!("manifests[{i}]"), max_blob, &mut annotation_bytes)).collect::<Result<Vec<_>, _>>()?;
        Body::Index { manifests }
    } else {
        let config = descriptor(o.get("config").ok_or_else(|| invalid("a manifest needs a config"))?, "config", max_blob, &mut annotation_bytes)?;
        let layers = match o.get("layers") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(l)) => {
                if l.len() > crate::MAX_LAYERS {
                    return Err(invalid(format!("a manifest has at most {} layers", crate::MAX_LAYERS)));
                }
                l.iter().enumerate().map(|(i, d)| descriptor(d, &format!("layers[{i}]"), max_blob, &mut annotation_bytes)).collect::<Result<Vec<_>, _>>()?
            }
            Some(_) => return Err(invalid("layers must be a list")),
        };
        Body::Image { config: Box::new(config), layers }
    };
    if annotation_bytes > crate::MAX_ANNOTATION_BYTES {
        return Err(invalid("annotations are at most 64 KiB in all"));
    }
    Ok(Manifest { media_type, artifact_type, body, subject, annotations })
}

fn size_of(a: &BTreeMap<String, String>) -> usize {
    a.iter().map(|(k, v)| k.len() + v.len()).sum()
}

fn opt_str(o: &Map<String, Value>, k: &str) -> Result<Option<String>, OciError> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= 255 => Ok(Some(s.clone())),
        Some(_) => Err(invalid(format!("{k} must be a media type"))),
    }
}

fn annotations(v: Option<&Value>, at: &str) -> Result<BTreeMap<String, String>, OciError> {
    match v {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(m)) => m.iter().map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())).ok_or_else(|| invalid(format!("{at}.{k} must be a string")))).collect(),
        Some(_) => Err(invalid(format!("{at} must be an object"))),
    }
}

fn descriptor(v: &Value, at: &str, max_blob: u64, annotation_bytes: &mut usize) -> Result<Descriptor, OciError> {
    let o = v.as_object().ok_or_else(|| invalid(format!("{at} must be a descriptor")))?;
    let media_type = o.get("mediaType").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 255).ok_or_else(|| invalid(format!("{at} needs a mediaType")))?.to_string();
    let digest = o.get("digest").and_then(Value::as_str).ok_or_else(|| invalid(format!("{at} needs a digest")))?;
    let digest = Digest::parse(digest).map_err(|_| invalid(format!("{at}'s digest isn't a sha256 digest")))?;
    let size = o.get("size").and_then(Value::as_u64).ok_or_else(|| invalid(format!("{at} needs a size of 0 or more")))?;
    if size > max_blob {
        return Err(invalid(format!("{at} is bigger than roll's blob limit")));
    }
    let artifact_type = opt_str(o, "artifactType")?;
    let platform = match o.get("platform") {
        None | Some(Value::Null) => None,
        Some(p) => Some(platform(p).ok_or_else(|| invalid(format!("{at}.platform needs os and architecture")))?),
    };
    let annotations = annotations(o.get("annotations"), &format!("{at}.annotations"))?;
    *annotation_bytes += size_of(&annotations);
    let urls = match o.get("urls") {
        Some(Value::Array(u)) if u.len() <= 16 => u.iter().filter_map(Value::as_str).filter(|s| s.len() <= 2048).map(str::to_string).collect(),
        Some(Value::Array(_)) => return Err(invalid(format!("{at} lists too many urls"))),
        _ => Vec::new(),
    };
    Ok(Descriptor { media_type, digest, size, artifact_type, platform, annotations, urls })
}

fn platform(v: &Value) -> Option<Platform> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| s.len() <= 64).map(str::to_string);
    Some(Platform { os: s("os")?, architecture: s("architecture")?, variant: s("variant"), os_version: s("os.version") })
}

impl Manifest {
    /// The blobs it needs linked to the package: its config and distributable layers.
    pub fn blobs(&self) -> Vec<&Descriptor> {
        match &self.body {
            Body::Image { config, layers } => std::iter::once(&**config).chain(layers.iter().filter(|l| !media::non_distributable(&l.media_type))).collect(),
            Body::Index { .. } => Vec::new(),
        }
    }

    pub fn config(&self) -> Option<&Descriptor> {
        match &self.body {
            Body::Image { config, .. } => Some(&**config),
            Body::Index { .. } => None,
        }
    }

    pub fn layers(&self) -> &[Descriptor] {
        match &self.body {
            Body::Image { layers, .. } => layers,
            Body::Index { .. } => &[],
        }
    }

    pub fn children(&self) -> &[Descriptor] {
        match &self.body {
            Body::Index { manifests } => manifests,
            Body::Image { .. } => &[],
        }
    }

    /// `artifactType`, else the config's media type when it isn't an image's (an artifact's).
    pub fn effective_artifact_type(&self) -> Option<String> {
        self.artifact_type.clone().or_else(|| self.config().map(|c| c.media_type.clone()).filter(|t| !media::is_image_config(t) && t != media::OCI_EMPTY))
    }

    /// What it is. `tag`: the tag it's pushed by (cosign's `.sig` tags are signatures).
    pub fn kind(&self, tag: Option<&str>) -> Kind {
        if media::is_index(&self.media_type) {
            return Kind::Index;
        }
        if tag.is_some_and(|t| t.ends_with(".sig")) {
            return Kind::Signature;
        }
        let config = self.config().map(|c| c.media_type.as_str()).unwrap_or("");
        if config == media::HELM_CONFIG {
            return Kind::Helm;
        }
        if media::WASM_CONFIGS.contains(&config) {
            return Kind::Wasm;
        }
        let typed = self.artifact_type.iter().map(String::as_str).chain(std::iter::once(config)).chain(self.layers().iter().map(|l| l.media_type.as_str()));
        for t in typed {
            if let Some(k) = media::kind_of_artifact(t) {
                return k;
            }
        }
        if media::is_image_config(config) {
            return Kind::Image;
        }
        Kind::Artifact
    }
}

/// What roll reads from an image's config blob (at most [`crate::MAX_CONFIG_READ`] bytes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigInfo {
    pub platform: Option<Platform>,
    pub labels: BTreeMap<String, String>,
}

pub fn image_config(bytes: &[u8]) -> ConfigInfo {
    if bytes.len() as u64 > crate::MAX_CONFIG_READ || too_deep(bytes, crate::MAX_JSON_DEPTH) {
        return ConfigInfo::default();
    }
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else { return ConfigInfo::default() };
    let labels = v.pointer("/config/Labels").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
    ConfigInfo { platform: platform(&v), labels }
}

/// The kept `org.opencontainers.image.*` keys from these maps, the first that has each winning,
/// each value cut to 4 KiB.
pub fn kept(maps: &[&BTreeMap<String, String>]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for k in KEPT {
        if let Some(v) = maps.iter().find_map(|m| m.get(k)) {
            let mut v = v.clone();
            if v.len() > crate::MAX_KEPT_VALUE {
                let mut end = crate::MAX_KEPT_VALUE;
                while !v.is_char_boundary(end) {
                    end -= 1;
                }
                v.truncate(end);
            }
            out.insert(k.to_string(), v);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MAX: u64 = 10 << 30;

    fn d(n: u8) -> String {
        format!("sha256:{}", hex::encode([n; 32]))
    }

    fn image() -> Value {
        json!({
            "schemaVersion": 2,
            "mediaType": media::OCI_MANIFEST,
            "config": { "mediaType": media::OCI_CONFIG, "digest": d(1), "size": 10 },
            "layers": [{ "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": d(2), "size": 20 }],
            "annotations": { "org.opencontainers.image.source": "https://roll.sh/acme/api" }
        })
    }

    fn parse_json(v: &Value, ct: Option<&str>) -> Result<Manifest, OciError> {
        parse(&serde_json::to_vec(v).unwrap(), ct, MAX)
    }

    #[test]
    fn an_image_and_an_index_parse() {
        let m = parse_json(&image(), Some(media::OCI_MANIFEST)).unwrap();
        assert_eq!(m.blobs().len(), 2);
        assert_eq!(m.kind(None), Kind::Image);
        let idx = json!({ "schemaVersion": 2, "mediaType": media::OCI_INDEX, "manifests": [{ "mediaType": media::OCI_MANIFEST, "digest": d(3), "size": 5, "platform": { "os": "linux", "architecture": "arm64", "variant": "v8" } }] });
        let m = parse_json(&idx, None).unwrap();
        assert_eq!(m.kind(None), Kind::Index);
        assert_eq!(m.children()[0].platform.as_ref().unwrap().variant.as_deref(), Some("v8"));
        // No mediaType anywhere: the shape decides.
        let mut bare = image();
        bare.as_object_mut().unwrap().remove("mediaType");
        assert_eq!(parse_json(&bare, Some("application/json")).unwrap().media_type, media::OCI_MANIFEST);
    }

    #[test]
    fn every_refusal() {
        let code = |r: Result<Manifest, OciError>| r.unwrap_err().code;
        assert_eq!(code(parse(b"not json", None, MAX)), Code::ManifestInvalid);
        assert_eq!(code(parse(b"[1]", None, MAX)), Code::ManifestInvalid);
        let deep = format!("{}{}", "[".repeat(40), "]".repeat(40));
        assert_eq!(code(parse(deep.as_bytes(), None, MAX)), Code::ManifestInvalid);
        let big = vec![b' '; crate::MAX_MANIFEST_BYTES + 1];
        let e = parse(&big, None, MAX).unwrap_err();
        assert_eq!((e.code, e.status), (Code::SizeInvalid, 413));
        // Schema 1, by either type.
        let mut s1 = image();
        s1["mediaType"] = json!(media::DOCKER_SCHEMA1[1]);
        assert_eq!(code(parse_json(&s1, None)), Code::ManifestInvalid);
        assert_eq!(code(parse_json(&image(), Some(media::DOCKER_SCHEMA1[0]))), Code::ManifestInvalid);
        // mediaType and Content-Type disagree.
        assert_eq!(code(parse_json(&image(), Some(media::DOCKER_MANIFEST))), Code::ManifestInvalid);
        // An unknown type.
        let mut other = image();
        other["mediaType"] = json!("application/x-thing");
        assert_eq!(code(parse_json(&other, None)), Code::ManifestInvalid);
        let mut v1 = image();
        v1["schemaVersion"] = json!(1);
        assert_eq!(code(parse_json(&v1, None)), Code::ManifestInvalid);
        let mut no_config = image();
        no_config.as_object_mut().unwrap().remove("config");
        assert_eq!(code(parse_json(&no_config, None)), Code::ManifestInvalid);
        let mut bad_digest = image();
        bad_digest["layers"][0]["digest"] = json!("sha512:abc");
        assert_eq!(code(parse_json(&bad_digest, None)), Code::ManifestInvalid);
        let mut neg = image();
        neg["layers"][0]["size"] = json!(-1);
        assert_eq!(code(parse_json(&neg, None)), Code::ManifestInvalid);
        let mut huge = image();
        huge["layers"][0]["size"] = json!(MAX + 1);
        assert_eq!(code(parse_json(&huge, None)), Code::ManifestInvalid);
        let mut many = image();
        many["layers"] = Value::Array(vec![image()["layers"][0].clone(); crate::MAX_LAYERS + 1]);
        assert_eq!(code(parse_json(&many, None)), Code::ManifestInvalid);
        let mut entries = json!({ "schemaVersion": 2, "mediaType": media::OCI_INDEX, "manifests": [] });
        entries["manifests"] = Value::Array(vec![json!({ "mediaType": media::OCI_MANIFEST, "digest": d(3), "size": 5 }); crate::MAX_INDEX_ENTRIES + 1]);
        assert_eq!(code(parse_json(&entries, None)), Code::ManifestInvalid);
        let mut notes = image();
        notes["annotations"] = json!({ "k": "v".repeat(crate::MAX_ANNOTATION_BYTES) });
        assert_eq!(code(parse_json(&notes, None)), Code::ManifestInvalid);
        let mut not_str = image();
        not_str["annotations"] = json!({ "k": 1 });
        assert_eq!(code(parse_json(&not_str, None)), Code::ManifestInvalid);
        let idx_no_list = json!({ "schemaVersion": 2, "mediaType": media::OCI_INDEX });
        assert_eq!(code(parse_json(&idx_no_list, None)), Code::ManifestInvalid);
    }

    #[test]
    fn kinds_and_foreign_layers() {
        let mut helm = image();
        helm["config"]["mediaType"] = json!(media::HELM_CONFIG);
        assert_eq!(parse_json(&helm, None).unwrap().kind(None), Kind::Helm);
        let mut sbom = image();
        sbom["artifactType"] = json!("application/spdx+json");
        sbom["config"]["mediaType"] = json!(media::OCI_EMPTY);
        let m = parse_json(&sbom, None).unwrap();
        assert_eq!((m.kind(None), m.effective_artifact_type().as_deref()), (Kind::Sbom, Some("application/spdx+json")));
        assert_eq!(parse_json(&image(), None).unwrap().kind(Some("sha256-abc.sig")), Kind::Signature);
        let mut foreign = image();
        foreign["layers"][0]["mediaType"] = json!("application/vnd.docker.image.rootfs.foreign.diff.tar.gzip");
        assert_eq!(parse_json(&foreign, None).unwrap().blobs().len(), 1);
    }

    #[test]
    fn config_and_annotations() {
        let cfg = json!({ "os": "linux", "architecture": "amd64", "config": { "Labels": { "org.opencontainers.image.description": "an API" } } });
        let c = image_config(&serde_json::to_vec(&cfg).unwrap());
        assert_eq!(c.platform.unwrap().architecture, "amd64");
        let m = parse_json(&image(), None).unwrap();
        let k = kept(&[&m.annotations, &c.labels]);
        assert_eq!(k.len(), 2);
        let long = BTreeMap::from([("org.opencontainers.image.title".to_string(), "é".repeat(4000))]);
        assert!(kept(&[&long])["org.opencontainers.image.title"].len() <= crate::MAX_KEPT_VALUE);
    }
}
