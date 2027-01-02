//! An image built elsewhere (`roll apps deploy --image-file`, Fly's `--local-only`, Heroku's
//! `container:push`): `docker save`'s archive, gzipped or not. Loading an archive applies the
//! names inside it on the host, so one could retag a base image or another service's image
//! there. Before it's loaded its names are taken out: `manifest.json`'s `RepoTags` and
//! `repositories` (the legacy names) left out, and the OCI index's name annotations removed.
//! The image is then tagged `roll-apps-<service>:<deployment>`, as a build's is. Its platform is
//! read from the config blob the manifest names, so one built for another processor (an Apple
//! Silicon Mac's arm64) is refused before it's started rather than failing with "exec format
//! error".
//!
//! It's unpacked to the node's disk, one at a time and [`UNPACKED_MAX`] at most, and all that are there at once take
//! half of what the disk would have free without them ([`Room`]).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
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

/// An archive unpacked, with all that it says of its files.
pub const UNPACKED_MAX: u64 = 10 << 30;
/// How much of one is written before the disk is looked at again.
const LOOKS_AGAIN: u64 = 16 << 20;
/// How long one waits for another to be unpacked.
const WAITS: Duration = Duration::from_secs(300);

/// What a node unpacks of uploaded images: one at a time, and the bytes of all that are still on its disk.
pub struct Room {
    one: Arc<tokio::sync::Semaphore>,
    held: Arc<AtomicU64>,
}

impl Default for Room {
    fn default() -> Self {
        Room { one: Arc::new(tokio::sync::Semaphore::new(1)), held: Arc::default() }
    }
}

/// An archive without names on this node's disk. It goes from there with this.
pub struct Archive {
    path: tempfile::TempPath,
    _held: Held,
}

impl Archive {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Bytes on the disk, counted until it's let go. (All of them take half of what's free: the fleet's builder makes a file nearly as
/// large of each. And what counts as free leaves some of the disk, `roll_uploads::disk_room`.)
struct Held {
    all: Arc<AtomicU64>,
    mine: u64,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.all.fetch_sub(self.mine, Ordering::SeqCst);
    }
}

impl Held {
    /// `n` more, where `free` is what the disk has now. What's held is on it already, so it would have both without them.
    fn more(&mut self, n: u64, free: u64) -> bool {
        let fits = |held: u64| held.checked_add(n).filter(|h| *h <= free.saturating_add(held) / 2);
        let ok = self.all.try_update(Ordering::SeqCst, Ordering::SeqCst, fits).is_ok();
        if ok {
            self.mine += n;
        }
        ok
    }
}

/// The unpacked archive as it's written: room for it is taken before.
struct Written {
    file: std::fs::File,
    held: Held,
    /// Taken and not written yet.
    left: u64,
    dir: PathBuf,
}

impl Write for Written {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        while self.left < b.len() as u64 {
            let free = roll_uploads::disk_room(&self.dir).unwrap_or(u64::MAX);
            if !self.held.more(LOOKS_AGAIN, free) {
                let (mine, all) = (self.held.mine, self.held.all.load(Ordering::SeqCst));
                tracing::warn!(free_mib = free >> 20, held_mib = all >> 20, "apps: no room on this node's disk for an uploaded image");
                return Err(std::io::Error::other(format!("this server's disk is too full for the image, of which {} MiB are unpacked: deploy it again later, or a smaller one", mine >> 20)));
            }
            self.left += LOOKS_AGAIN;
        }
        let n = self.file.write(b)?;
        self.left -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// What's read of an archive, up to a limit.
struct UpTo<R> {
    from: R,
    left: u64,
}

impl<R: Read> Read for UpTo<R> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = self.from.read(b)?;
        self.left = self.left.checked_sub(n as u64).ok_or_else(|| std::io::Error::other(format!("the image is over {} GiB unpacked", UNPACKED_MAX >> 30)))?;
        Ok(n)
    }
}

impl Room {
    /// What `input` fetches, unpacked to the new file `out` without its names, and the image's platform. (Fetched in its turn: it
    /// lies on the disk too.)
    pub(crate) async fn unpack<R: Read + Send + 'static>(&self, input: impl Future<Output = anyhow::Result<R>>, out: PathBuf) -> anyhow::Result<(Archive, Option<String>)> {
        let one = tokio::time::timeout(WAITS, self.one.clone().acquire_owned()).await.map_err(|_| anyhow::anyhow!("this server is unpacking other images: deploy it again in a moment"))??;
        let input = input.await?;
        let held = Held { all: self.held.clone(), mine: 0 };
        // (It goes on if nobody waits for it any more, and all of it is let go when it ends.)
        tokio::task::spawn_blocking(move || {
            let _one = one;
            let dir = out.parent().unwrap_or(Path::new("/")).to_path_buf();
            std::fs::create_dir_all(&dir)?;
            let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&out)?;
            let path = tempfile::TempPath::try_from_path(&out)?;
            let mut out = Written { file, held, left: 0, dir };
            let platform = untagged(input, &mut out)?;
            Ok((Archive { path, _held: out.held }, platform))
        })
        .await?
    }
}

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
fn untagged(input: impl Read, out: impl Write) -> anyhow::Result<Option<String>> {
    let mut input = std::io::BufReader::with_capacity(256 << 10, input);
    let mut start = Vec::new();
    (&mut input).take(2).read_to_end(&mut start)?;
    let zipped = start == [0x1f, 0x8b];
    let input = std::io::Cursor::new(start).chain(input);
    let reader: Box<dyn Read + '_> = if zipped { Box::new(flate2::read::GzDecoder::new(input)) } else { Box::new(input) };
    let mut archive = tar::Archive::new(UpTo { from: reader, left: UNPACKED_MAX });
    let mut builder = tar::Builder::new(std::io::BufWriter::with_capacity(256 << 10, out));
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
        let path = std::str::from_utf8(&path).map_err(|_| anyhow::anyhow!("a name in the archive isn't UTF-8"))?;
        // Only in its plain form (`./a` is `a`, a directory may end in `/`): whoever loads the archive may read another as
        // one that's looked at here.
        let mut name = path.trim_start_matches("./").to_string();
        if kind.is_dir() {
            name.truncate(name.trim_end_matches('/').len());
            if matches!(name.as_str(), "" | ".") && !path.starts_with('/') {
                continue;
            }
        }
        anyhow::ensure!(!name.split('/').any(|p| matches!(p, "" | "." | "..")) && !name.chars().any(char::is_control), "the archive names {path:?}");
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
            // (Wherever they are: Docker reads `Annotations` as `annotations`.)
            for k in NAME_ANNOTATIONS {
                o.remove(k);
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

    fn untagged(input: &[u8], out: &std::path::Path) -> anyhow::Result<Option<String>> {
        super::untagged(input, std::fs::File::create(out)?)
    }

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
        assert_eq!(untagged(&input, &out).unwrap().as_deref(), Some("linux/arm64"));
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
        // (`tar c .` begins with `./` itself.)
        let mut h = tar::Header::new_gnu();
        h.as_old_mut().name[..2].copy_from_slice(b"./");
        h.set_size(0);
        h.set_entry_type(tar::EntryType::Directory);
        h.set_cksum();
        b.append(&h, &b""[..]).unwrap();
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
        untagged(&b.into_inner().unwrap(), &out).unwrap();
        let named: Vec<String> = tar::Archive::new(std::fs::File::open(&out).unwrap()).entries().unwrap().map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(named, [gnu.as_str(), pax.as_str(), "manifest.json"]);
        // Not an image archive at all.
        assert!(untagged(&archive(&[("hello.txt", "hi")]), &dir.path().join("b.tar")).is_err());
        assert!(untagged(&archive(&[("../x", "hi"), ("manifest.json", "[]")]), &dir.path().join("c.tar")).is_err());
    }

    /// What an archive says of its files is read up to a limit, in whichever way it says it: one that goes past it is refused.
    #[test]
    fn what_an_archive_says_of_its_files_is_limited() {
        use tar::EntryType::{GNULongLink, GNULongName, XHeader};
        let dir = tempfile::tempdir().unwrap();
        let with = |kind: Option<tar::EntryType>, said: &[u8], files: usize, manifest: &str| {
            let mut b = tar::Builder::new(Vec::new());
            let header = |kind, size: usize| {
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(kind);
                h.set_size(size as u64);
                h.set_mode(0o644);
                h
            };
            if let Some(kind) = kind {
                b.append_data(&mut header(kind, said.len()), "said", said).unwrap();
            }
            for i in 0..files {
                b.append_data(&mut header(tar::EntryType::Regular, 0), format!("f{i}"), &b""[..]).unwrap();
            }
            b.append_data(&mut header(tar::EntryType::Regular, manifest.len()), "manifest.json", manifest.as_bytes()).unwrap();
            untagged(&b.into_inner().unwrap(), &dir.path().join("out.tar"))
        };
        let refused = |r: anyhow::Result<Option<String>>, why: &str| {
            let e = r.expect_err(why).to_string();
            assert!(e.contains(why), "{e}");
        };
        let said = |len: usize| format!("{len} note={}\n", "n".repeat(len - 7 - len.to_string().len())).into_bytes();
        let most = super::SAID_MAX as usize;
        for kind in [GNULongLink, XHeader] {
            assert!(with(Some(kind), &said(most), 1, "[]").is_ok(), "{kind:?}");
            refused(with(Some(kind), &said(most + 1), 1, "[]"), "takes more than 64 KiB");
        }
        refused(with(Some(GNULongName), &said(most + 1), 1, "[]"), "takes more than 64 KiB");
        assert!(with(Some(GNULongName), &[b'n'; super::NAME_MAX], 1, "[]").is_ok());
        refused(with(Some(GNULongName), &[b'n'; super::NAME_MAX + 1], 1, "[]"), "longer than 4 KiB");
        assert!(with(None, b"", super::ENTRIES_MAX - 1, "[]").is_ok());
        refused(with(None, b"", super::ENTRIES_MAX, "[]"), "more than 10000 files");
        let list = |len: usize| format!("[{}]", " ".repeat(len - 2));
        assert!(with(None, b"", 1, &list(super::CONFIG_MAX as usize)).is_ok());
        refused(with(None, b"", 1, &list(super::CONFIG_MAX as usize + 1)), "manifest.json is over 1 MiB");
    }

    #[tokio::test]
    async fn an_archive_is_on_the_disk_while_somebody_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let room = std::sync::Arc::new(super::Room::default());
        let held = || room.held.load(std::sync::atomic::Ordering::SeqCst);
        let (a, b) = (dir.path().join("files/a"), dir.path().join("files/b"));
        let image = async || Ok(std::io::Cursor::new(archive(&[("manifest.json", "[]")])));
        let ((one, _), (two, _)) = tokio::try_join!(room.unpack(image(), a.clone()), room.unpack(image(), b.clone())).unwrap();
        assert!(one.path() == a && a.exists() && b.exists() && held() > 0);
        let both = held();
        drop(one);
        assert!(!a.exists() && held() == both / 2);
        drop(two);
        // One that isn't an image leaves nothing either.
        assert!(room.unpack(async { Ok(std::io::Cursor::new(archive(&[("hello.txt", "hi")]))) }, a.clone()).await.is_err());
        assert!(!a.exists() && !b.exists() && held() == 0);
    }

    /// Storage that stops in the middle of one image doesn't keep the turn from the next.
    #[tokio::test(start_paused = true)]
    async fn an_image_that_stops_coming_gives_its_turn_back() {
        use futures::StreamExt;
        let dir = tempfile::tempdir().unwrap();
        let room = super::Room::default();
        let whole = archive(&[("manifest.json", "[]")]);
        let image = async |stops: bool| {
            let half = futures::stream::iter([Ok(bytes::Bytes::from(whole[..512].to_vec()))]);
            let rest = futures::stream::iter((!stops).then(|| Ok(bytes::Bytes::from(whole[512..].to_vec()))));
            let end = futures::stream::poll_fn(move |_| if stops { std::task::Poll::Pending } else { std::task::Poll::Ready(None) });
            let mut file = Vec::new();
            crate::uploads::arrives(half.chain(rest).chain(end), &mut file).await?;
            Ok(std::io::Cursor::new(file))
        };
        let (stuck, next) = tokio::join!(room.unpack(image(true), dir.path().join("a")), room.unpack(image(false), dir.path().join("b")));
        assert!(stuck.err().unwrap().to_string().contains("for 60 s"));
        assert!(next.unwrap().0.path().exists());
    }
}
