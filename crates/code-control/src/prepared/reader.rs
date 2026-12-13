use super::{Entry, Root, Signed, Space, branch, map::Data};
use crate::{Code, clone_packs::git};
use anyhow::{Context, Result, ensure};
use code_store::{ChangesetId, Mode, Oid};
use std::path::Path;
use tokio::fs;

/// One authenticated, exact-head read session. A path is always resolved
/// from the signed root, never from a caller-supplied digest.
pub struct Reader<'a> {
    code: &'a Code,
    token: Option<&'a str>,
    space: Space,
    root: Root,
}

impl Code {
    /// Phase one only prepares the repository owner's own domain. No
    /// cross-owner grants or ambient public access to the owner's cache.
    pub async fn prepared_checkout<'a>(&'a self, token: Option<&'a str>, repo: &str) -> Result<Option<Reader<'a>>> {
        if self.config.checkout_roots.is_none() {
            return Ok(None);
        }
        let r = self.repo_by_id(repo)?;
        let caller = self.caller(token)?;
        ensure!(
            self.owns_repo(repo) && Code::manages(&caller, &r.owner_id) && Code::can_read(&caller, &r),
            "checkout access denied"
        );
        let Some(value) = self.store.checkout_root(repo)? else {
            return Ok(None);
        };
        let Some((space, root)) = Signed::open(self, &r, &value).await? else {
            return Ok(None);
        };
        let Some(head) = self.store.checkout_head(repo, &branch(&r)?)? else {
            return Ok(None);
        };
        if !root.current(&head) {
            return Ok(None);
        }
        Ok(Some(Reader {
            code: self,
            token,
            space,
            root,
        }))
    }
}

impl Reader<'_> {
    fn check(&self) -> Result<()> {
        let domain = &self.root.domain;
        let r = self.code.repo_by_id(&domain.repo)?;
        let caller = self.code.caller(self.token)?;
        ensure!(
            self.code.owns_repo(&r.id)
                && domain.matches(&r)
                && Code::manages(&caller, &r.owner_id)
                && Code::can_read(&caller, &r)
                && self
                    .code
                    .store
                    .checkout_head(&r.id, &self.root.head)?
                    .is_some_and(|h| self.root.current(&h)),
            "stale checkout or access denied"
        );
        Ok(())
    }

    pub fn head(&self) -> (ChangesetId, Oid, Oid) {
        (self.root.changeset, self.root.commit, self.root.tree)
    }

    pub async fn resolve(&self, path: &str) -> Result<Option<Entry>> {
        self.check()?;
        self.space.lookup(&self.root.index_seed, path).await
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        self.check()?;
        if path.is_empty() {
            return self.space.list(&self.root.index_seed).await;
        }
        let entry = self.space.lookup(&self.root.index_seed, path).await?.context("missing directory")?;
        match entry.data {
            Data::Directory(id) => self.space.list(&id).await,
            _ => anyhow::bail!("not a directory"),
        }
    }

    pub async fn read(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let entry = self.resolve(path).await?.context("missing file")?;
        let data = self.space.range(&entry, offset, len).await?;
        self.check()?;
        Ok(data)
    }

    fn git_files(&self) -> impl Iterator<Item = (String, &super::packs::FileMap)> {
        self.root
            .packs
            .iter()
            .flat_map(|p| [(format!("pack-{}.pack", p.hash), &p.pack), (format!("pack-{}.idx", p.hash), &p.idx)])
    }

    /// The complete, closed set of Git files in this root.
    pub fn packs(&self) -> Result<Vec<(String, u64)>> {
        self.check()?;
        Ok(self.git_files().map(|(name, file)| (name, file.size)).collect())
    }

    pub async fn read_git(&self, name: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.check()?;
        ensure!(len <= 8 << 20, "Git range exceeds 8 MiB");
        let (_, file) = self.git_files().find(|(n, _)| n == name).context("unknown Git file")?;
        let data = self.space.blocks(&file.extents, file.size, offset, len).await?;
        self.check()?;
        Ok(data)
    }

    /// The caller owns a private parent. Always create a new destination.
    pub async fn materialize(&self, dest: &Path) -> Result<()> {
        self.check()?;
        self.space.materialize(&self.root, dest).await?;
        self.check()
    }

    /// Reconstruct standard Git files for offline verification.
    pub async fn git_dir(&self, dest: &Path) -> Result<()> {
        self.check()?;
        self.space.git_dir(&self.root, dest).await?;
        self.check()
    }
}

impl Space {
    async fn materialize(&self, root: &Root, dest: &Path) -> Result<()> {
        fs::create_dir(dest).await?;
        let mut stack = vec![(root.index_seed.clone(), dest.to_path_buf())];
        while let Some((id, dir)) = stack.pop() {
            ensure!(fs::symlink_metadata(&dir).await?.is_dir(), "unsafe checkout directory");
            for entry in self.list(&id).await? {
                let path = dir.join(&entry.name);
                match &entry.data {
                    Data::Directory(next) => {
                        fs::create_dir(&path).await?;
                        stack.push((next.clone(), path));
                    }
                    Data::Gitlink => fs::create_dir(&path).await?,
                    _ => {
                        let data = self.range(&entry, 0, entry.size as usize).await?;
                        ensure!(Oid::hash_object("blob", &data) == entry.oid, "bad checkout file");
                        let mode = entry.mode.context("missing mode")?;
                        #[cfg(unix)]
                        if mode == Mode::Symlink {
                            fs::symlink(std::str::from_utf8(&data)?, &path).await?;
                            continue;
                        }
                        use tokio::io::AsyncWriteExt;
                        let mut file = fs::File::create_new(&path).await?;
                        file.write_all(&data).await?;
                        file.flush().await?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            file.set_permissions(std::fs::Permissions::from_mode(if mode == Mode::Executable {
                                0o755
                            } else {
                                0o644
                            }))
                            .await?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn git_dir(&self, root: &Root, dest: &Path) -> Result<()> {
        fs::create_dir(dest).await?;
        ensure!(
            git(dest)
                .args(["init", "--bare", "--template=", "--object-format=sha1"])
                .status()
                .await?
                .success(),
            "git init"
        );
        let dir = dest.join("objects/pack");
        for generation in &root.packs {
            let path = dir.join(format!("pack-{}", generation.hash));
            generation
                .pack
                .write(self, fs::File::create_new(path.with_extension("pack")).await?)
                .await?;
            generation
                .idx
                .write(self, fs::File::create_new(path.with_extension("idx")).await?)
                .await?;
        }
        ensure!(
            git(dest).args(["check-ref-format", &root.head]).status().await?.success(),
            "invalid checkout branch"
        );
        ensure!(
            git(dest)
                .args(["update-ref", &root.head, &root.commit.hex()])
                .status()
                .await?
                .success(),
            "git update-ref"
        );
        ensure!(
            git(dest).args(["symbolic-ref", "HEAD", &root.head]).status().await?.success(),
            "git HEAD"
        );
        // Seed only paths, modes and ids. Stock Git writes its own index and
        // does not inherit trusted stat information from another filesystem.
        let mut stack = vec![(root.index_seed.clone(), String::new())];
        let mut child = git(dest)
            .args(["update-index", "--add", "-z", "--index-info"])
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        let mut stdin = tokio::io::BufWriter::new(child.stdin.take().context("missing git input")?);
        use tokio::io::AsyncWriteExt;
        while let Some((id, dir)) = stack.pop() {
            for e in self.list(&id).await? {
                let path = format!("{dir}{}", e.name);
                if let Data::Directory(next) = e.data {
                    stack.push((next, format!("{path}/")));
                } else {
                    stdin
                        .write_all(
                            format!(
                                "{} {}\t{path}\0",
                                std::str::from_utf8(e.mode.context("missing mode")?.git())?,
                                e.oid
                            )
                            .as_bytes(),
                        )
                        .await?;
                }
            }
        }
        stdin.flush().await?;
        drop(stdin);
        ensure!(child.wait().await?.success(), "git index seed");
        let tree = git(dest).arg("write-tree").stdout(std::process::Stdio::piped()).output().await?;
        ensure!(
            tree.status.success() && std::str::from_utf8(&tree.stdout)?.trim() == root.tree.hex(),
            "index differs from Git tree"
        );
        Ok(())
    }

    pub(super) async fn shadow(&self, root: &Root, store: &code_store::Store) -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let actual = tmp.path().join("actual");
        let expected = tmp.path().join("expected");
        self.materialize(root, &actual).await?;
        store.materialize(&root.domain.repo, &root.changeset, &expected).await?;
        compare(&actual, &expected)?;
        let dir = tmp.path().join("git");
        self.git_dir(root, &dir).await?;
        ensure!(
            git(&dir)
                .args(["fsck", "--connectivity-only", "--no-reflogs"])
                .status()
                .await?
                .success(),
            "incomplete checkout history"
        );
        Ok(())
    }
}

fn compare(actual: &Path, expected: &Path) -> Result<()> {
    use std::fs;
    let mut stack = vec![(actual.to_owned(), expected.to_owned())];
    while let Some((a, b)) = stack.pop() {
        let (x, y) = (fs::symlink_metadata(&a)?, fs::symlink_metadata(&b)?);
        ensure!(x.file_type() == y.file_type(), "checkout type mismatch");
        if x.is_dir() {
            ensure!(
                fs::read_dir(&a)?.count() == fs::read_dir(&b)?.count(),
                "checkout directory mismatch"
            );
            for e in fs::read_dir(&a)? {
                let name = e?.file_name();
                stack.push((a.join(&name), b.join(name)));
            }
        } else if x.is_symlink() {
            ensure!(fs::read_link(a)? == fs::read_link(b)?, "checkout link mismatch");
        } else {
            ensure!(
                x.is_file() && x.permissions() == y.permissions() && fs::read(a)? == fs::read(b)?,
                "checkout file mismatch"
            );
        }
    }
    Ok(())
}
