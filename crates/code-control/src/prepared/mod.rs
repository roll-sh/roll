//! Internal shadow checkouts. The only reader entry point opens the current
//! signed head for the repository owner. No endpoint takes an object key.
mod map;
mod packs;
mod reader;
mod worker;

pub use map::Entry;
pub use reader::Reader;
pub use worker::Metrics;
pub(crate) use worker::{Jobs, start};

use crate::{
    Code,
    model::{RepoRow, Visibility},
};
use anyhow::{Context, Result, ensure};
use code_store::{ChangesetId, Oid, prepared::Head};
use roll_crypto::{
    hmac::{Hmac, Mac},
    sha2::{Digest, Sha256},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::HashSet;

const BLOCK: usize = 1 << 20;
const FORMAT: u32 = 1;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Domain {
    sandbox_owner: String,
    repo_owner: String,
    repo: String,
    epoch: String,
    format: u32,
    visibility: Visibility,
    branch: String,
}

impl Domain {
    fn new(r: &RepoRow) -> Self {
        Self {
            sandbox_owner: r.owner_id.clone(),
            repo_owner: r.owner_id.clone(),
            repo: r.id.clone(),
            epoch: crate::new_id("access"),
            format: FORMAT,
            visibility: r.visibility,
            branch: r.default_branch.clone(),
        }
    }

    fn matches(&self, r: &RepoRow) -> bool {
        self.sandbox_owner == r.owner_id
            && self.repo_owner == r.owner_id
            && self.repo == r.id
            && self.format == FORMAT
            && self.visibility == r.visibility
            && self.branch == r.default_branch
    }

    fn key(&self, id: &str) -> String {
        format!(
            "code/{}/checkout/{}/{}/{}/v{}/{}",
            self.repo, self.sandbox_owner, self.repo_owner, self.epoch, self.format, id
        )
    }
}

#[derive(Serialize, Deserialize)]
struct Root {
    domain: Domain,
    changeset: ChangesetId,
    commit: Oid,
    tree: Oid,
    version: i64,
    updated: i64,
    // This format has one visible ref, HEAD's symbolic target. The map
    // doubles as a paged index seed (path, mode and blob id, no stat data).
    head: String,
    index_seed: String,
    packs: Vec<packs::Pack>,
}

impl Root {
    fn current(&self, head: &Head) -> bool {
        self.version == head.version && self.changeset == head.id && self.updated == head.updated
    }
}

#[derive(Serialize, Deserialize)]
struct Signed {
    domain: Domain,
    digest: String,
    tag: String,
}

impl Signed {
    fn mac(&self, secret: &str) -> Result<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC key");
        mac.update(b"roll-code-checkout-v1\0");
        mac.update(&serde_json::to_vec(&(&self.domain, &self.digest))?);
        Ok(mac)
    }

    fn sign(code: &Code, domain: Domain, digest: String) -> Result<String> {
        let mut signed = Self {
            domain,
            digest,
            tag: String::new(),
        };
        signed.tag = hex::encode(
            signed
                .mac(code.config.review.secret_key.as_ref().context("missing signing key")?.current())?
                .finalize()
                .into_bytes(),
        );
        Ok(serde_json::to_string(&signed)?)
    }

    async fn open(code: &Code, r: &RepoRow, value: &str) -> Result<Option<(Space, Root)>> {
        let signed: Self = serde_json::from_str(value)?;
        if !signed.domain.matches(r) {
            return Ok(None);
        }
        let keys = code.config.review.secret_key.as_ref().context("missing signing key")?;
        let tag = hex::decode(&signed.tag)?;
        ensure!(
            [Some(keys.current()), keys.previous(), keys.next()]
                .into_iter()
                .flatten()
                .any(|k| signed.mac(k).is_ok_and(|m| m.verify_slice(&tag).is_ok())),
            "invalid checkout signature"
        );
        let space = Space {
            objects: code.objects.clone(),
            domain: signed.domain,
        };
        let root: Root = space.page(&signed.digest).await?;
        ensure!(root.domain == space.domain && root.head == branch(r)?, "checkout domain mismatch");
        Ok(Some((space, root)))
    }
}

fn branch(r: &RepoRow) -> Result<String> {
    let name = code_store::full_ref(&r.default_branch);
    ensure!(name.starts_with("refs/heads/"), "invalid default ref");
    Ok(name)
}

struct Space {
    objects: pg_storage::Objects,
    domain: Domain,
}

impl Space {
    async fn load(&self, id: &str) -> Result<Vec<u8>> {
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid checkout digest"
        );
        let (bytes, size) = self
            .objects
            .get_range_sized(&self.domain.key(id), 0..(2 * BLOCK) as u64)
            .await?
            .context("missing checkout block")?;
        ensure!(
            size == bytes.len() as u64 && hex::encode(Sha256::digest(&bytes)) == id,
            "bad checkout block"
        );
        Ok(zstd::bulk::decompress(&bytes, BLOCK)?)
    }

    async fn get(&self, id: &str) -> Result<Vec<u8>> {
        match self.load(id).await {
            Ok(b) => Ok(b),
            Err(_) => self.load(id).await,
        }
    }

    async fn page<T: DeserializeOwned>(&self, id: &str) -> Result<T> {
        Ok(serde_json::from_slice(&self.get(id).await?)?)
    }
}

struct Writer {
    space: Space,
    known: HashSet<String>,
    bytes: u64,
    entries: usize,
}

impl Writer {
    async fn put(&mut self, raw: &[u8]) -> Result<String> {
        ensure!(raw.len() <= BLOCK, "checkout block too large");
        let bytes = zstd::bulk::compress(raw, 1)?;
        let digest = hex::encode(Sha256::digest(&bytes));
        if self.known.insert(digest.clone()) {
            self.bytes += bytes.len() as u64;
            self.space
                .objects
                .put_new(&self.space.domain.key(&digest), bytes.into())
                .await?
                .context("checkout digest collision")?;
        }
        Ok(digest)
    }

    async fn page(&mut self, data: &impl Serialize) -> Result<String> {
        self.put(&serde_json::to_vec(data)?).await
    }
}
