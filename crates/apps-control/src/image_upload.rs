//! An image built elsewhere (`roll apps deploy --image-file`, Fly's `--local-only`, Heroku's
//! `container:push`): `docker save`'s archive, gzipped or not. Loading an archive applies the
//! names inside it on the host, so one could retag a base image or another service's image
//! there. Before it's loaded its names are taken out: `manifest.json`'s `RepoTags` and
//! `repositories` (the legacy names) left out, and the OCI index's name annotations removed.
//! The image is then tagged `roll-apps-<service>:<deployment>`, as a build's is. Its platform is
//! read from the config blob the manifest names, so one built for another processor (an Apple
//! Silicon Mac's arm64) is refused before it's started rather than failing with "exec format
//! error".

use std::io::{Read, Write};
use std::path::Path;
use tar::EntryType;

/// The names an OCI index may carry for an image.
const NAME_ANNOTATIONS: [&str; 2] = ["io.containerd.image.name", "org.opencontainers.image.ref.name"];

/// The most bytes of the archive's own JSON, and of a file looked at as an image config (they're a few KiB; layers aren't read).
const CONFIG_MAX: u64 = 1 << 20;

/// The most that comes before an entry to say more of it (GNU's long names, PAX), in bytes, and of a name.
const SAID_MAX: u64 = 64 << 10;
const NAME_MAX: usize = 4 << 10;
/// Files and directories in an archive (one of a hundred layers has a few hundred).
const ENTRIES_MAX: usize = 10_000;

/// An image's config, as far as it's looked at.
#[derive(serde::Deserialize)]
struct Config {
    os: String,
    architecture: String,
    #[serde(rename = "rootfs")]
    _rootfs: serde::de::IgnoredAny,
}

/// `input` (a `docker save` archive) written to `out` without any name in it; the image's
/// platform (`linux/arm64`) when its config says.
pub fn untagged(input: impl Read, out: &Path) -> anyhow::Result<Option<String>> {
    let mut input = std::io::BufReader::with_capacity(256 << 10, input);
    let mut start = Vec::new();
    (&mut input).take(2).read_to_end(&mut start)?;
    let zipped = start == [0x1f, 0x8b];
    let input = std::io::Cursor::new(start).chain(input);
    let reader: Box<dyn Read + '_> = if zipped { Box::new(flate2::read::GzDecoder::new(input)) } else { Box::new(input) };
    let mut archive = tar::Archive::new(reader);
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(out)?;
    let mut builder = tar::Builder::new(std::io::BufWriter::new(file));
    let mut manifest = false;
    // The manifest names its config; `docker save` writes the blobs first.
    let mut config: Option<String> = None;
    let mut platforms: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    // (Raw: the archive's reader takes what says a name whole, however long it is.)
    let (mut long, mut pax, mut entries) = (None, None, 0);
    for entry in archive.entries()?.raw(true) {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if matches!(kind, EntryType::GNULongName | EntryType::GNULongLink | EntryType::XHeader) {
            anyhow::ensure!(entry.header().entry_size()? <= SAID_MAX, "a name in the archive takes more than {} KiB", SAID_MAX >> 10);
            let mut said = Vec::new();
            entry.read_to_end(&mut said)?;
            match kind {
                EntryType::GNULongName => {
                    said.truncate(said.iter().position(|b| *b == 0).unwrap_or(said.len()));
                    long = Some(said);
                }
                EntryType::XHeader => {
                    for x in tar::PaxExtensions::new(&said) {
                        // (A value of several lines reads as broken ones, as an extended attribute's may be.)
                        let Ok(x) = x else { continue };
                        anyhow::ensure!(x.key_bytes() != b"size", "the archive has a file over 8 GiB");
                        if x.key_bytes() == b"path" {
                            pax = Some(x.value_bytes().to_vec());
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        entries += 1;
        anyhow::ensure!(entries <= ENTRIES_MAX, "the archive has more than {ENTRIES_MAX} files");
        let path = (long.take(), pax.take());
        let path = path.0.or(path.1).unwrap_or_else(|| entry.path_bytes().into_owned());
        anyhow::ensure!(path.len() <= NAME_MAX, "a name in the archive is longer than {} KiB", NAME_MAX >> 10);
        let path = Path::new(std::str::from_utf8(&path).map_err(|_| anyhow::anyhow!("a name in the archive isn't UTF-8"))?);
        let name = path.to_string_lossy().trim_start_matches("./").to_string();
        anyhow::ensure!(!path.is_absolute() && !path.components().any(|c| matches!(c, std::path::Component::ParentDir)), "the archive names {name:?}");
        anyhow::ensure!(kind.is_file() || kind.is_dir(), "{name} isn't a file or a directory");
        match name.as_str() {
            "repositories" => continue,
            "manifest.json" | "index.json" => {
                anyhow::ensure!(entry.header().entry_size()? <= CONFIG_MAX, "{name} is over {} MiB", CONFIG_MAX >> 20);
                let mut text = Vec::new();
                entry.read_to_end(&mut text)?;
                let mut v: serde_json::Value = serde_json::from_slice(&text).map_err(|e| anyhow::anyhow!("{name} isn't JSON: {e}"))?;
                if name == "manifest.json" {
                    manifest = true;
                    config = v[0]["Config"].as_str().map(|c| c.trim_start_matches("./").to_string());
                    for m in v.as_array_mut().into_iter().flatten().filter_map(|m| m.as_object_mut()) {
                        // (Docker reads `repotags` as `RepoTags`: what isn't known here goes.)
                        m.retain(|k, _| matches!(k.as_str(), "Config" | "Layers" | "Parent" | "LayerSources"));
                    }
                } else {
                    strip_names(&mut v);
                }
                let body = serde_json::to_vec(&v)?;
                let mut h = tar::Header::new_gnu();
                h.set_size(body.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                builder.append_data(&mut h, &name, body.as_slice())?;
            }
            _ if kind.is_file() && entry.header().size()? <= CONFIG_MAX => {
                let mut h = entry.header().clone();
                let mut body = Vec::new();
                (&mut entry).take(CONFIG_MAX).read_to_end(&mut body)?;
                if let Ok(c) = serde_json::from_slice::<Config>(&body)
                    && c.os.len().max(c.architecture.len()) <= 64
                {
                    platforms.insert(name.clone(), format!("{}/{}", c.os, c.architecture));
                }
                builder.append_data(&mut h, &name, body.as_slice())?;
            }
            _ => {
                let mut h = entry.header().clone();
                builder.append_data(&mut h, &name, &mut entry)?;
            }
        }
    }
    anyhow::ensure!(manifest, "that isn't an image archive (`docker save`'s, with a manifest.json)");
    builder.into_inner()?.flush()?;
    Ok(config.and_then(|c| platforms.remove(&c)))
}

/// An OCI index without the annotations that name its images, at any depth.
fn strip_names(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(o) => {
            if let Some(serde_json::Value::Object(a)) = o.get_mut("annotations") {
                for k in NAME_ANNOTATIONS {
                    a.remove(k);
                }
            }
            for x in o.values_mut() {
                strip_names(x);
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(strip_names),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    fn archive(files: &[(&str, &str)]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, body) in files {
            // The name written as it is (a hostile one too: `..`).
            let mut h = tar::Header::new_old();
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_cksum();
            b.append(&h, body.as_bytes()).unwrap();
        }
        b.into_inner().unwrap()
    }

    #[test]
    fn an_archives_names_are_taken_out() {
        let input = archive(&[
            ("blobs/sha256/c", r#"{"architecture":"arm64","os":"linux","rootfs":{"type":"layers","diff_ids":[]}}"#),
            ("manifest.json", r#"[{"Config":"blobs/sha256/c","RepoTags":["nginx:latest","roll-apps-other:x"],"Layers":["blobs/sha256/l"]}]"#),
            ("repositories", r#"{"nginx":{"latest":"c"}}"#),
            ("index.json", r#"{"manifests":[{"digest":"sha256:m","annotations":{"io.containerd.image.name":"docker.io/library/nginx:latest","org.opencontainers.image.ref.name":"latest","keep":"x"}}]}"#),
            ("blobs/sha256/l", "layer"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("a.tar");
        // Its platform, from the config the manifest names.
        assert_eq!(super::untagged(input.as_slice(), &out).unwrap().as_deref(), Some("linux/arm64"));
        let mut seen = std::collections::BTreeMap::new();
        for e in tar::Archive::new(std::fs::File::open(&out).unwrap()).entries().unwrap() {
            let mut e = e.unwrap();
            let mut s = String::new();
            let name = e.path().unwrap().to_string_lossy().to_string();
            e.read_to_string(&mut s).unwrap();
            seen.insert(name, s);
        }
        assert!(!seen.contains_key("repositories") && seen["blobs/sha256/l"] == "layer" && seen["blobs/sha256/c"].contains("arm64"), "{seen:?}");
        assert!(!seen["manifest.json"].contains("nginx") && seen["manifest.json"].contains("blobs/sha256/l"), "{}", seen["manifest.json"]);
        assert!(!seen["index.json"].contains("nginx") && !seen["index.json"].contains("ref.name") && seen["index.json"].contains("keep"), "{}", seen["index.json"]);
        // Names longer than a header holds, said before their entries in either way.
        let (gnu, pax) = (format!("layers/{}", "g".repeat(200)), format!("layers/{}", "p".repeat(200)));
        let mut b = tar::Builder::new(Vec::new());
        let header = || {
            let mut h = tar::Header::new_gnu();
            h.set_size(5);
            h.set_mode(0o644);
            h.set_cksum();
            h
        };
        b.append_data(&mut header(), &gnu, &b"first"[..]).unwrap();
        b.append_pax_extensions([("SCHILY.xattr.user.note", b"two\nlines".as_slice()), ("path", pax.as_bytes())]).unwrap();
        b.append_data(&mut header(), "short", &b"other"[..]).unwrap();
        b.append_data(&mut { let mut h = header(); h.set_size(2); h }, "manifest.json", &b"[]"[..]).unwrap();
        let out = dir.path().join("d.tar");
        super::untagged(b.into_inner().unwrap().as_slice(), &out).unwrap();
        let named: Vec<String> = tar::Archive::new(std::fs::File::open(&out).unwrap()).entries().unwrap().map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(named, [gnu.as_str(), pax.as_str(), "manifest.json"]);
        // Not an image archive at all.
        assert!(super::untagged(&*archive(&[("hello.txt", "hi")]), &dir.path().join("b.tar")).is_err());
        assert!(super::untagged(&*archive(&[("../x", "hi"), ("manifest.json", "[]")]), &dir.path().join("c.tar")).is_err());
    }
}
