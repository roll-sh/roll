//! Fake products for the reconciler's tests.
#![allow(dead_code)]

use async_trait::async_trait;
use parking_lot::Mutex;
use roll_previews::engine::Config;
use roll_previews::ports::{Apps, Branched, Brancher, ChangeInfo, PutBack, ServiceSpec, Source, Target, Usage};
use roll_previews::{Engine, Kind, Mode, Preview, ServiceState, Settings, Store};
use roll_workspace::Workspace;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A work item the fake made: (change, title, body, labels, outside).
pub type MadeWork = (String, String, String, Vec<String>, bool);

#[derive(Default)]
pub struct FakeCode {
    pub changes: Mutex<HashMap<String, ChangeInfo>>,
    pub heads: Mutex<HashMap<String, String>>,
    /// The paths a head changes, by head (unlisted: not known).
    pub paths: Mutex<HashMap<String, Vec<String>>>,
    /// Each head's git commit (unlisted: none).
    pub git: Mutex<HashMap<String, String>>,
    /// The paths between two heads, by `"<from>..<to>"` (unlisted: not known).
    pub between: Mutex<HashMap<String, Vec<String>>>,
    /// The files between two heads and whether each changed in place, by `"<from>..<to>"`
    /// (unlisted: not known).
    pub files: Mutex<HashMap<String, Vec<(String, bool)>>>,
    /// Where a head left main, by head (unlisted: where the fake's main is).
    pub merge_bases: Mutex<HashMap<String, String>>,
    /// Files' contents, by `"<revision>:<path>"` (unlisted: not known).
    pub texts: Mutex<HashMap<String, String>>,
    /// What every repo's service watches (`roll.toml` `watch`).
    pub watch: Mutex<Vec<String>>,
    /// The feedback left on changes' preview pages, by change.
    pub feedback: Mutex<HashMap<String, Vec<roll_previews::notes::Note>>>,
    /// Reviews roll code asks of people at changes' heads: (change, the reviewer's owner).
    pub asked: Mutex<HashSet<(String, String)>>,
    /// Comments made on changes: (change, body, by, outside).
    pub comments: Mutex<Vec<(String, String, String, bool)>>,
    /// Work items made on changes' repos.
    pub works: Mutex<Vec<MadeWork>>,
    /// Work items closed by the team, by number: what closed.
    pub closed: Mutex<HashMap<u64, String>>,
    /// The work items roll code's events named since the engine last asked.
    pub changed: Mutex<roll_previews::ports::WorkChanged>,
    /// The repos roll code's events named since the engine last asked.
    pub repos_changed: Mutex<roll_previews::ports::ReposChanged>,
    /// `acme/web` also runs a worker, `jobs` (`roll.toml` `worker = true`).
    pub worker: Mutex<bool>,
    /// Notes whose tracker issue the tracker said is done, until the engine tells it back.
    pub tracked: Mutex<Vec<roll_previews::ports::TrackedClosed>>,
    /// Comments roll itself said on changes: (change, body).
    pub said: Mutex<Vec<(String, String)>>,
    /// Every repo's `roll.toml` has no `[preview]`: no services, and this suggested instead.
    pub no_preview: Mutex<Option<roll_previews::suggest::RepoSuggestion>>,
    /// The `health` path every service says it has.
    pub health: Mutex<Option<String>>,
    /// The `build` every service says it has.
    pub build: Mutex<Option<String>>,
    /// Whether the repo says its build stays in its tree (`build_keeps = "tree"`).
    pub build_in_tree: Mutex<bool>,
    /// Whether the repo says its build reads only the project's variables (`build_env = "project"`).
    pub build_for_project: Mutex<bool>,
    /// The `dockerfile` every service says it has (in place of an image and commands).
    pub dockerfile: Mutex<Option<String>>,
    /// The page states every service's `roll.toml` names (`[[preview.states]]`).
    pub repo_states: Mutex<Vec<roll_previews::settings::StateRule>>,
    /// What every roll apps service's `[app.previews.screenshots]` says, and the roots it was read at.
    pub app_screenshots: Mutex<Option<code_preview::config::Screenshots>>,
    pub app_roots: Mutex<Vec<String>>,
    /// Changes roll code doesn't call low risk.
    pub risky: Mutex<HashSet<String>>,
    pub reports: Mutex<Vec<Preview>>,
    pub forgotten: Mutex<Vec<String>>,
    /// Previews that went with their teardown failing: (preview, what it said).
    pub teardowns: Mutex<Vec<(String, String)>>,
    /// Budget alerts sent: (the repos told, the alert).
    pub budgets: Mutex<Vec<(Vec<String>, roll_previews::ports::BudgetAlert)>>,
    pub maskings: Mutex<Vec<(Vec<String>, roll_previews::ports::MaskingNotice)>>,
}

impl FakeCode {
    pub fn open(&self, c: ChangeInfo) {
        self.changes.lock().insert(c.id.clone(), c);
    }

    pub fn edit(&self, id: &str, f: impl FnOnce(&mut ChangeInfo)) {
        f(self.changes.lock().get_mut(id).unwrap());
    }

    pub fn last_report(&self, change: &str) -> Preview {
        self.reports.lock().iter().rev().find(|p| p.change.as_deref() == Some(change)).cloned().expect("a report")
    }
}

#[async_trait]
impl Source for FakeCode {
    async fn open_changes(&self, repo: &str) -> anyhow::Result<Vec<ChangeInfo>> {
        Ok(self.changes.lock().values().filter(|c| c.repo == repo && c.open).cloned().collect())
    }
    async fn git_commit(&self, _repo: &str, revision: &str) -> anyhow::Result<Option<String>> {
        Ok(self.git.lock().get(revision).cloned())
    }
    async fn screenshots(&self, _repo: &str, _revision: &str, root: &str) -> anyhow::Result<Option<code_preview::config::Screenshots>> {
        self.app_roots.lock().push(root.to_string());
        Ok(self.app_screenshots.lock().clone())
    }
    async fn change(&self, id: &str) -> anyhow::Result<Option<ChangeInfo>> {
        Ok(self.changes.lock().get(id).cloned())
    }
    async fn risky(&self, id: &str) -> bool {
        self.risky.lock().contains(id)
    }
    async fn change_called(&self, repo: &str, number: i64) -> anyhow::Result<Option<ChangeInfo>> {
        let all = self.changes.lock();
        let of = |f: &dyn Fn(&ChangeInfo) -> bool| all.values().find(|c| c.repo == repo && f(c)).cloned();
        Ok(of(&|c| c.github_pr == Some(number)).or_else(|| of(&|c| c.github_pr.is_none() && c.number == number)))
    }
    async fn change_url(&self, id: &str) -> Option<String> {
        self.changes.lock().get(id).map(|c| format!("https://github.test/{}/pull/{}", c.repo, c.github_pr.unwrap_or(c.number)))
    }
    async fn head(&self, repo: &str, branch: Option<&str>) -> anyhow::Result<Option<String>> {
        Ok(self.heads.lock().get(&format!("{repo}@{}", branch.unwrap_or("main"))).cloned())
    }
    async fn merge_base(&self, _repo: &str, head: &str) -> anyhow::Result<Option<String>> {
        if let Some(at) = self.merge_bases.lock().get(head) {
            return Ok(Some(at.clone()));
        }
        // Every change leaves main where the fake's main is.
        Ok(self.heads.lock().get("acme/web@main").cloned())
    }
    async fn files_between(&self, _repo: &str, from: &str, to: &str) -> anyhow::Result<Option<Vec<(String, bool)>>> {
        Ok(self.files.lock().get(&format!("{from}..{to}")).cloned())
    }
    async fn file_at(&self, _repo: &str, revision: &str, path: &str, max: usize) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(self.texts.lock().get(&format!("{revision}:{path}")).filter(|t| t.len() <= max).map(|t| t.clone().into_bytes()))
    }
    async fn default_branch(&self, _repo: &str) -> anyhow::Result<Option<String>> {
        Ok(Some("main".into()))
    }
    async fn paths(&self, _repo: &str, head: &str) -> anyhow::Result<Option<Vec<String>>> {
        Ok(self.paths.lock().get(head).cloned())
    }
    async fn feedback(&self, change: &str) -> anyhow::Result<Vec<roll_previews::notes::Note>> {
        Ok(self.feedback.lock().get(change).cloned().unwrap_or_default())
    }
    async fn review_asked(&self, changes: &[String], owner: &str) -> anyhow::Result<HashSet<String>> {
        Ok(changes.iter().filter(|c| self.asked.lock().contains(&((*c).clone(), owner.to_string()))).cloned().collect())
    }
    async fn comment(&self, change: &str, body: &str, by: &str, outside: bool) -> anyhow::Result<Option<String>> {
        let mut all = self.comments.lock();
        all.push((change.into(), body.into(), by.into(), outside));
        Ok(Some(format!("rv_c{}", all.len())))
    }
    async fn work_item(&self, change: &str, title: &str, body: &str, labels: &[&str], outside: bool) -> anyhow::Result<Option<(u64, String)>> {
        let mut all = self.works.lock();
        all.push((change.into(), title.into(), body.into(), labels.iter().map(|l| l.to_string()).collect(), outside));
        Ok(Some((all.len() as u64, "https://roll.test/acme/web/work".into())))
    }
    async fn work_closed(&self, _change: &str, number: u64) -> anyhow::Result<Option<String>> {
        Ok(self.closed.lock().get(&number).cloned())
    }
    fn work_changed(&self) -> roll_previews::ports::WorkChanged {
        std::mem::take(&mut *self.changed.lock())
    }
    async fn tracked_closed(&self) -> anyhow::Result<Vec<roll_previews::ports::TrackedClosed>> {
        Ok(self.tracked.lock().clone())
    }
    async fn tracked_told(&self, id: &str) -> anyhow::Result<()> {
        self.tracked.lock().retain(|t| t.id != id);
        Ok(())
    }
    async fn say(&self, change: &str, body: &str) -> anyhow::Result<()> {
        self.said.lock().push((change.into(), body.into()));
        Ok(())
    }
    async fn paths_between(&self, _repo: &str, from: &str, to: &str) -> anyhow::Result<Option<Vec<String>>> {
        Ok(self.between.lock().get(&format!("{from}..{to}")).cloned())
    }
    async fn suggest(&self, _repo: &str) -> anyhow::Result<Option<roll_previews::suggest::RepoSuggestion>> {
        Ok(self.no_preview.lock().clone())
    }
    async fn services(&self, repo: &str, _revision: &str) -> anyhow::Result<Vec<ServiceSpec>> {
        if self.no_preview.lock().is_some() {
            return Ok(Vec::new());
        }
        let name = repo.rsplit('/').next().unwrap().to_string();
        let dockerfile = self.dockerfile.lock().clone();
        let (image, run) = if dockerfile.is_some() { (String::new(), String::new()) } else { ("node:22".to_string(), "node app.js".to_string()) };
        let web = ServiceSpec { name, dir: None, image, dockerfile, build: self.build.lock().clone(), build_in_tree: *self.build_in_tree.lock(), build_for_project: *self.build_for_project.lock(), run, port: 3000, worker: false, memory_mb: 512, cpus: 0.5, env: vec![], health: self.health.lock().clone(), skew_protection: false, states: self.repo_states.lock().clone(), pages: vec![], hide: vec![], watch: self.watch.lock().clone() };
        let jobs = ServiceSpec { name: "jobs".into(), run: "node jobs.js".into(), port: 0, worker: true, memory_mb: 256, health: None, ..web.clone() };
        Ok(std::iter::once(web).chain((repo == "acme/web" && *self.worker.lock()).then_some(jobs)).collect())
    }
    async fn report(&self, p: &Preview, _s: &Settings) {
        self.reports.lock().push(p.clone());
    }
    async fn forget(&self, p: &Preview, teardown: Option<&str>) {
        self.forgotten.lock().push(p.id.clone());
        if let Some(t) = teardown {
            self.teardowns.lock().push((p.id.clone(), t.to_string()));
        }
    }
    /// A plain body from the preview's state (roll code builds the real one from its summary).
    fn git_report_body(&self, p: &Preview, _s: &Settings, deleted: Option<Option<&str>>) -> Option<roll_previews::ports::GitReportBody> {
        let state = match (deleted, p.state) {
            (Some(_), _) => None,
            (None, roll_previews::State::Ready | roll_previews::State::Sleeping) => Some("success"),
            (None, roll_previews::State::Failed) => Some("failure"),
            (None, _) => Some("pending"),
        };
        Some(roll_previews::ports::GitReportBody {
            state: state.map(str::to_string),
            description: format!("{:?}", p.state),
            target_url: p.services.first().map(|s| s.url.clone()),
            comment: format!("{:?} at {}{}", p.state, p.head, if deleted.is_some() { ", deleted" } else { "" }),
        })
    }
    async fn budget(&self, repos: &[String], alert: &roll_previews::ports::BudgetAlert) -> anyhow::Result<()> {
        self.budgets.lock().push((repos.to_vec(), alert.clone()));
        Ok(())
    }
    async fn masking(&self, repos: &[String], notice: &roll_previews::ports::MaskingNotice) -> anyhow::Result<()> {
        self.maskings.lock().push((repos.to_vec(), notice.clone()));
        Ok(())
    }
    fn nudges(&self) -> Option<tokio::sync::broadcast::Receiver<()>> {
        None
    }
    fn repos_changed(&self) -> roll_previews::ports::ReposChanged {
        std::mem::take(&mut *self.repos_changed.lock())
    }
}

/// A product whose branches are `<parent>~<name>`, refusing to touch a parent. A copy of a
/// preview's branch ([`Brancher::snapshot`]) is named as the real products name theirs: Postgres's
/// is a branch of the project (`<parent>~<name>`), every other kind's a branch of the preview's
/// branch it was copied from (`<branch>~<name>`). A bucket with a copy can't be deleted (roll
/// storage refuses to delete a bucket with branches).
pub struct FakeData {
    pub kind: Kind,
    pub branches: Mutex<HashSet<String>>,
    pub parents: HashSet<String>,
    pub made: AtomicUsize,
    /// How many times a branch's usage was read.
    pub usage_reads: AtomicUsize,
    pub fail_next: AtomicUsize,
    /// How many earlier-push copies to fail next.
    pub fail_snapshots: AtomicUsize,
    /// How many deletes of an earlier push's copy to fail next.
    pub fail_snapshot_deletes: AtomicUsize,
    /// What `schema` answers: (the parent's lines, the branch's).
    pub schema: Mutex<Option<(Vec<String>, Vec<String>)>>,
    /// What reading a branch alone finds (unset: its parent's lines, as a branch is when it's made).
    pub branch_now: Mutex<Option<Vec<String>>>,
    /// Masks applied: (branch, columns).
    pub masks: Mutex<Vec<(String, std::collections::BTreeMap<String, String>)>>,
    /// The columns its parents hide themselves: column → mask, which always stays (`Err`: can't be read).
    pub own_masks: Mutex<Result<std::collections::BTreeMap<String, String>, String>>,
    /// Branched from history at (Postgres's fake keeps history; the others don't).
    pub at: Mutex<Vec<i64>>,
    /// What `columns` answers, by parent (`Err`: it sleeps).
    pub columns: Mutex<std::collections::HashMap<String, Result<Vec<roll_previews::mask::Column>, roll_previews::ports::Asleep>>>,
    /// Branches put back to a restore point: (the branch, the point's copy).
    pub restored: Mutex<Vec<(String, String)>>,
    /// A reset makes a new branch with a new id (Redis's), the nth `<parent>~<name>~r<n>`.
    pub renames_on_reset: AtomicUsize,
    /// Branches made from another of the parent's (a masked base): branch → the one it came from.
    pub from: Mutex<HashMap<String, String>>,
    /// How many masks to fail next.
    pub fail_masks: AtomicUsize,
    /// How many put-backs to a restore point to fail next.
    pub fail_restores: AtomicUsize,
    /// The locks other sessions hold on its branches' tables (as `pg_locks` would say).
    pub locks: Mutex<Vec<(String, String)>>,
    /// The rows each branch holds, written by a test (a copy starts with its branch's).
    pub rows: Mutex<HashMap<String, Vec<String>>>,
    /// SQL run on its branches: (branch, sql).
    pub queries: Mutex<Vec<(String, String)>>,
    /// The salt each mask was given, in order.
    pub salts: Mutex<Vec<roll_previews::mask::Salt>>,
    /// What was done to its branches, in order: `subset:`, `mask:`, `settle:` or `delete:` and
    /// the branch.
    pub steps: Mutex<Vec<String>>,
}

impl FakeData {
    pub fn new(kind: Kind, parents: &[&str]) -> Arc<FakeData> {
        Arc::new(FakeData {
            kind,
            branches: Mutex::new(HashSet::new()),
            parents: parents.iter().map(|s| s.to_string()).collect(),
            made: AtomicUsize::new(0),
            usage_reads: AtomicUsize::new(0),
            fail_next: AtomicUsize::new(0),
            fail_snapshots: AtomicUsize::new(0),
            fail_snapshot_deletes: AtomicUsize::new(0),
            schema: Mutex::new(None),
            masks: Mutex::new(Vec::new()),
            own_masks: Mutex::new(Ok(Default::default())),
            at: Mutex::new(Vec::new()),
            columns: Mutex::new(Default::default()),
            branch_now: Mutex::new(None),
            restored: Mutex::new(Vec::new()),
            renames_on_reset: AtomicUsize::new(0),
            from: Mutex::new(HashMap::new()),
            fail_masks: AtomicUsize::new(0),
            fail_restores: AtomicUsize::new(0),
            locks: Mutex::new(Vec::new()),
            rows: Mutex::new(HashMap::new()),
            queries: Mutex::new(Vec::new()),
            salts: Mutex::new(Vec::new()),
            steps: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl Brancher for FakeData {
    fn kind(&self) -> Kind {
        self.kind
    }
    async fn branch(&self, parent: &str, name: &str, _mode: Mode) -> anyhow::Result<Branched> {
        if self.fail_next.load(Ordering::SeqCst) > 0 {
            self.fail_next.fetch_sub(1, Ordering::SeqCst);
            anyhow::bail!("the product is busy");
        }
        anyhow::ensure!(self.parents.contains(parent), "no parent {parent}");
        let id = format!("{parent}~{name}");
        if self.branches.lock().insert(id.clone()) {
            self.made.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Branched::plain(id))
    }
    async fn subset(&self, parent: &str, name: &str, _rules: &roll_previews::settings::SubsetRule, _relations: &[roll_previews::settings::Relation]) -> anyhow::Result<Branched> {
        let made = self.branch(parent, name, Mode::Subset).await?;
        self.steps.lock().push(format!("subset:{}", made.r#ref));
        Ok(made)
    }
    async fn settle(&self, _parent: &str, branch: &str) -> anyhow::Result<()> {
        self.steps.lock().push(format!("settle:{branch}"));
        Ok(())
    }
    async fn branch_at(&self, parent: &str, name: &str, mode: Mode, at: i64) -> anyhow::Result<Option<Branched>> {
        if self.kind != Kind::Postgres {
            return Ok(None);
        }
        self.at.lock().push(at);
        self.branch(parent, name, mode).await.map(Some)
    }
    async fn snapshot(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<Option<Branched>> {
        if !matches!(self.kind, Kind::Postgres | Kind::Redis | Kind::Bucket) {
            return Ok(None);
        }
        anyhow::ensure!(self.branches.lock().contains(branch), "no branch {branch} to copy");
        if self.fail_snapshots.load(Ordering::SeqCst) > 0 {
            self.fail_snapshots.fetch_sub(1, Ordering::SeqCst);
            anyhow::bail!("the product is down");
        }
        let id = if self.kind == Kind::Postgres { format!("{parent}~{name}") } else { format!("{branch}~{name}") };
        // Copy-on-write: what the branch holds, as it is now (or the one already named so).
        if self.branches.lock().insert(id.clone()) {
            let rows = self.rows.lock().get(branch).cloned().unwrap_or_default();
            self.rows.lock().insert(id.clone(), rows);
        }
        Ok(Some(Branched::plain(id)))
    }
    fn restores(&self) -> bool {
        matches!(self.kind, Kind::Postgres | Kind::Redis)
    }
    fn points_need_their_branch(&self) -> bool {
        self.kind == Kind::Redis
    }
    fn branches_from_base(&self) -> bool {
        self.kind == Kind::Postgres
    }
    async fn locks(&self, _parent: &str, _branch: &str) -> anyhow::Result<Vec<(String, String)>> {
        Ok(self.locks.lock().clone())
    }
    async fn branch_from(&self, parent: &str, from: &str, name: &str, _mode: Mode) -> anyhow::Result<Option<Branched>> {
        anyhow::ensure!(self.branches.lock().contains(from), "no branch {from} to branch from");
        let id = format!("{parent}~{name}");
        // Copy-on-write: what the branch it came from holds.
        let new = self.branches.lock().insert(id.clone());
        let rows = self.rows.lock().get(from).cloned();
        if let (true, Some(rows)) = (new, rows) {
            self.rows.lock().insert(id.clone(), rows);
        }
        self.from.lock().insert(id.clone(), from.to_string());
        Ok(Some(Branched::plain(id)))
    }
    async fn children(&self, _parent: &str, branch: &str) -> anyhow::Result<usize> {
        let live = self.branches.lock().clone();
        Ok(self.from.lock().iter().filter(|(child, of)| *of == branch && live.contains(*child)).count())
    }
    async fn restore(&self, _parent: &str, branch: &str, _kept: Option<&str>, point: &str, _name: &str, _mode: Mode) -> anyhow::Result<Option<PutBack>> {
        if self.fail_restores.load(Ordering::SeqCst) > 0 {
            self.fail_restores.fetch_sub(1, Ordering::SeqCst);
            anyhow::bail!("the compute didn't start");
        }
        anyhow::ensure!(self.branches.lock().contains(point), "no restore point {point}");
        self.restored.lock().push((branch.to_string(), point.to_string()));
        Ok(Some(PutBack::Done(Branched::plain(branch.to_string()))))
    }
    async fn delete_snapshot(&self, parent: &str, from: &str, snapshot: &str, _kept: Option<&str>, name: &str) -> anyhow::Result<()> {
        if self.fail_snapshot_deletes.load(Ordering::SeqCst) > 0 {
            self.fail_snapshot_deletes.fetch_sub(1, Ordering::SeqCst);
            anyhow::bail!("the product is down");
        }
        self.delete(if self.kind == Kind::Postgres { parent } else { from }, snapshot, name).await
    }
    async fn hide_as_parent(&self, _parent: &str, columns: &mut std::collections::BTreeMap<String, String>) -> anyhow::Result<Vec<String>> {
        let own = self.own_masks.lock().clone().map_err(anyhow::Error::msg)?;
        columns.extend(own.clone());
        Ok(own.into_keys().collect())
    }
    async fn find_snapshot(&self, parent: &str, from: &str, name: &str) -> anyhow::Result<Option<String>> {
        self.find(if self.kind == Kind::Postgres { parent } else { from }, name).await
    }
    async fn mask(&self, _parent: &str, branch: &str, _kept: Option<&str>, columns: &std::collections::BTreeMap<String, String>, _relations: &[roll_previews::settings::Relation], salt: &roll_previews::mask::Salt) -> anyhow::Result<()> {
        if self.fail_masks.load(Ordering::SeqCst) > 0 {
            self.fail_masks.fetch_sub(1, Ordering::SeqCst);
            anyhow::bail!("the compute didn't start");
        }
        self.masks.lock().push((branch.to_string(), columns.clone()));
        self.salts.lock().push(salt.clone());
        self.steps.lock().push(format!("mask:{branch}"));
        Ok(())
    }
    async fn schema(&self, _parent: &str, _branch: &str) -> anyhow::Result<Option<(Vec<String>, Vec<String>)>> {
        Ok(self.schema.lock().clone())
    }
    async fn browse(&self, _parent: &str, branch: &str, table: Option<&str>) -> anyhow::Result<Option<roll_previews::Browse>> {
        if self.kind != Kind::Postgres {
            return Ok(None);
        }
        let tables = vec![roll_previews::BrowseTable { name: "public.users".into(), rows: 2 }];
        Ok(Some(match table {
            None => roll_previews::Browse::Tables { tables },
            Some(t) => roll_previews::Browse::Rows { table: t.into(), columns: vec!["email".into()], rows: vec![vec![Some(format!("user-1@{branch}.invalid"))]], more: false },
        }))
    }
    async fn query(&self, _parent: &str, branch: &str, sql: &str) -> anyhow::Result<Option<roll_previews::BranchQuery>> {
        if self.kind != Kind::Postgres {
            return Ok(None);
        }
        self.queries.lock().push((branch.to_string(), sql.to_string()));
        let rows = vec![vec![Some(branch.to_string())]];
        Ok(Some(roll_previews::BranchQuery { results: vec![roll_previews::QueryResult { columns: vec!["current_user".into()], rows, affected: 1 }], cut: false, took_ms: 1 }))
    }
    async fn branch_schema(&self, _parent: &str, _branch: &str) -> anyhow::Result<Option<Vec<String>>> {
        // As it's made, a branch is its parent.
        if let Some(now) = self.branch_now.lock().clone() {
            return Ok(Some(now));
        }
        Ok(self.schema.lock().clone().map(|(parent, _)| parent))
    }
    async fn columns(&self, parent: &str, max: usize) -> anyhow::Result<Vec<roll_previews::mask::Column>> {
        match self.columns.lock().get(parent) {
            Some(Err(_)) => Err(roll_previews::ports::Asleep.into()),
            Some(Ok(c)) => Ok(c.iter().take(max).cloned().collect()),
            None => Ok(Vec::new()),
        }
    }
    async fn reset(&self, parent: &str, branch: &str, _kept: Option<&str>, name: &str, mode: Mode) -> anyhow::Result<Branched> {
        self.delete(parent, branch, name).await?;
        if self.renames_on_reset.load(Ordering::SeqCst) > 0 {
            let id = format!("{parent}~{name}~r{}", self.renames_on_reset.fetch_add(1, Ordering::SeqCst));
            self.branches.lock().insert(id.clone());
            return Ok(Branched::plain(id));
        }
        self.branch(parent, name, mode).await
    }
    async fn delete(&self, parent: &str, branch: &str, name: &str) -> anyhow::Result<()> {
        let own = format!("{parent}~{name}");
        anyhow::ensure!(branch == own || branch.strip_prefix(&own).is_some_and(|r| r.starts_with("~r")), "refusing to delete {branch}: not {parent}'s branch {name}");
        if self.kind == Kind::Bucket && let Some(copy) = self.branches.lock().iter().find(|b| b.starts_with(&format!("{branch}~"))) {
            anyhow::bail!("bucket {branch} has branches ({copy}): delete them first");
        }
        self.branches.lock().remove(branch);
        self.rows.lock().remove(branch);
        self.steps.lock().push(format!("delete:{branch}"));
        Ok(())
    }
    async fn connect(&self, _parent: &str, branch: &str, _kept: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        let var = match self.kind {
            Kind::Postgres => "DATABASE_URL",
            Kind::Bucket => "S3_BUCKET",
            _ => "REDIS_URL",
        };
        Ok(vec![(var.into(), format!("fake://{branch}"))])
    }
    async fn find(&self, parent: &str, name: &str) -> anyhow::Result<Option<String>> {
        let id = format!("{parent}~{name}");
        Ok(self.branches.lock().contains(&id).then_some(id))
    }
    async fn usage(&self, _parent: &str, _branch: &str) -> anyhow::Result<Usage> {
        self.usage_reads.fetch_add(1, Ordering::SeqCst);
        Ok(Usage { bytes: 1 << 20, storage_usd_month: 0.001, active_usd_hour: 0.04, month_to_date_usd: 0.01 })
    }
}

/// A deploy's variables.
pub type Vars = Vec<(String, String)>;

/// What a seed or release job writes, given its DATABASE_URL ([`FakeApps::on_seed`]).
pub type OnSeed = Box<dyn Fn(&str) + Send + Sync>;

/// What a test's page does as a screenshot run takes it: (preview, service, the run's variables).
pub type OnShot = Box<dyn Fn(&str, &str, &Vars) + Send + Sync>;

/// A flows' run the fake was asked for: preview, service, engine, flows' names.
pub type FlowRunAsked = (String, String, Option<String>, Vec<String>);

#[derive(Default)]
pub struct FakeApps {
    /// Pages a screenshot run brings nothing back of (a page that broke without a word).
    pub drop_pages: Mutex<HashSet<String>>,
    pub deployed: Mutex<HashMap<(String, String), String>>,
    /// Every deploy a deploy hook asked for: (preview, service, its rebuild number).
    pub rebuilt: Mutex<Vec<(String, String, i64)>>,

    /// Every project's own preview domain, verified (roll apps' project preview domain).
    pub domain: Mutex<Option<(String, bool)>>,
    /// roll apps' catalog for the project (unset: none, so roll.toml's services), and the memory
    /// its preview environments run with.
    pub catalog: Mutex<Option<Vec<roll_previews::ports::CatalogService>>>,
    pub memory: Mutex<Option<u32>>,
    /// Services woken (warmed after a push, or asked to wake).
    pub woken: Mutex<Vec<(String, String)>>,
    /// Each service whose own data (roll apps' template previews) a whole reset emptied.
    pub data_reset: Mutex<Vec<(String, String)>>,
    /// The build each service runs now, by service: (git commit, its own URL).
    pub live: Mutex<HashMap<String, (String, String)>>,
    /// Each service's browser checks on its live deployment.
    pub browser: Mutex<HashMap<String, Vec<roll_previews::ports::BrowserCheckResult>>>,
    /// Builds started again on an earlier push's copy: (service, deployment, the variables).
    pub views: Mutex<Vec<(String, String, Vars)>>,
    /// roll apps' views here (`views`): each made (preview, service, name, its variables), those
    /// there now, and each deleted. One is starting when it's made and ready when asked again.
    pub has_views: std::sync::atomic::AtomicBool,
    pub views_made: Mutex<Vec<(String, String, String, Vars)>>,
    pub views_live: Mutex<HashMap<(String, String, String), Vars>>,
    pub views_deleted: Mutex<Vec<(String, String, String)>>,
    /// The link variables a ready view says it reaches none of (roll apps' `unreached`).
    pub views_unreached: Mutex<Vec<String>>,
    /// The service's holder predates views: a screenshot in one is refused (its hop's 404).
    pub view_holder_old: std::sync::atomic::AtomicBool,
    /// A deploy lands after every read of the active deployment (`dep_<reads>`), and the
    /// deployment each view there now is of: one asked again of another is a 409
    /// (`ViewTaken`), as is every view while `views_taken` is set.
    pub active_reads: std::sync::atomic::AtomicUsize,
    pub views_of: Mutex<HashMap<(String, String, String), String>>,
    pub views_taken: std::sync::atomic::AtomicBool,
    /// The webhook URLs each service was last deployed with: (path, token SHA-256).
    pub hooks: Mutex<HashMap<(String, String), Vars>>,
    /// The bypass secret's SHA-256 each service was last deployed with (roll apps' own copy).
    pub bypass: Mutex<HashMap<(String, String), Option<String>>>,
    /// Whether each service's `pv-` environment was last deployed as a fork's code (`untrusted`).
    pub untrusted: Mutex<HashMap<(String, String), bool>>,
    /// The `access` each service's `pv-` environment was last deployed with (roll apps' body).
    pub access: Mutex<HashMap<(String, String), Option<serde_json::Value>>>,
    /// Each preview's request log (newest first), and JSON answers by `<preview> <path>`.
    pub request_log: Mutex<HashMap<String, Vec<roll_previews::RequestLine>>>,
    pub json: Mutex<HashMap<String, String>>,
    /// What `fetch` answers for a service, URL and path (`<service> <url><path>`; unset: 200).
    pub fetched: Mutex<HashMap<String, u16>>,
    /// Whether services run on roll's runtime here (`can_swap`).
    pub runtime: std::sync::atomic::AtomicBool,
    /// The engine, for a fetch that starts a service as the runtime does (its `EnvSource`), and
    /// what each such start was given: (preview, service, revision, variables).
    pub env_source: Mutex<Option<std::sync::Weak<dyn roll_previews::ports::EnvSource>>>,
    pub started: Mutex<Vec<(String, String, String, Vars)>>,
    /// Writes sent to a service (`send`): (preview, service, method); what each answers by
    /// `<preview> <method> <path>` (unset: 200).
    pub sent: Mutex<Vec<(String, String, String)>>,
    pub sent_status: Mutex<HashMap<String, u16>>,
    /// A replay's sign-ins (`sign_in`): (preview, service, the body it sent). Each is answered
    /// with a session cookie of that preview's own, and `private` paths answer 401 to a request
    /// that doesn't carry it.
    pub sign_ins: Mutex<Vec<(String, String, String)>>,
    pub private: Mutex<Vec<String>>,
    /// What a service answers on its health path (unset: the backend can't tell).
    pub answers: Mutex<Option<(u16, String)>>,
    /// How many health checks find the service still starting (asked again later).
    pub starting: std::sync::atomic::AtomicUsize,
    /// The variables each service was last deployed with.
    pub vars: Mutex<HashMap<(String, String), Vars>>,
    pub removed: Mutex<Vec<(String, String)>>,
    /// What each service uses, by name (unset: not running).
    pub metrics: Mutex<HashMap<String, (f64, u64)>>,
    /// What roll apps billed each service's environment this month (None: roll runs it).
    pub spent: Mutex<Option<f64>>,
    /// Stories a change's run takes besides the Storybook's two (a run with changed paths).
    pub change_stories: Mutex<Vec<String>>,
    /// Stories only a change's Storybook has (one it added): a run without changed paths can't take them.
    pub new_stories: Mutex<Vec<String>>,
    /// Each run's `stories_first`: (preview, ids).
    pub stories_first: Mutex<Vec<(String, Vec<String>)>>,
    /// Each hold_down asked: (preview, service, down).
    pub held: Mutex<Vec<(String, String, bool)>>,
    /// Each service's errors, by name.
    /// Each service's error groups, by `preview/service` or by service for every preview.
    pub errors: Mutex<HashMap<String, Vec<roll_previews::ErrorGroup>>>,
    /// What every service's log holds.
    pub log: Mutex<Vec<String>>,
    /// What a followed log gives, each line with whether it came on stderr (unset: the backend
    /// can't follow, so the engine reads `log` again and again).
    pub followed: Mutex<Option<Vec<(bool, String)>>>,
    /// What it can keep of a project's rules (unset: everything, as Docker on one node).
    pub can: Mutex<Option<roll_previews::ports::Can>>,
    /// What it can keep can't be read (roll apps' catalog unreachable).
    pub can_fails: Mutex<bool>,
    /// What each seed or release job was run able to reach.
    pub seed_egress: Mutex<Vec<roll_previews::settings::EgressRule>>,
    /// What each service was deployed able to reach.
    pub egress: Mutex<HashMap<(String, String), roll_previews::settings::EgressRule>>,
    /// Seeds run (their DATABASE_URL), and the exit code the next ones give.
    pub seeds: Mutex<Vec<String>>,
    /// The last job's variables.
    pub last_job_env: Mutex<Vec<(String, String)>>,
    pub seed_exit: std::sync::atomic::AtomicI32,
    /// Every seed or release run: (its command, the revision), and how many services were
    /// deployed at that revision when it ran.
    pub runs: Mutex<Vec<(String, String, usize)>>,
    /// The next deploys that answer "still deploying", then the next that fail.
    pub still: AtomicUsize,
    pub fail_deploy: AtomicUsize,
    /// The next removals that fail.
    pub fail_remove: AtomicUsize,
    /// Runs inside a deploy (an API call landing while the reconciler works).
    pub on_deploy: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Runs inside each seed or release job, with its DATABASE_URL (what it writes there).
    pub on_seed: Mutex<Option<OnSeed>>,
    /// How long each seed or release job takes (ms).
    pub seed_ms: std::sync::atomic::AtomicU64,
    /// Which service each screenshot run was of.
    pub shot_services: Mutex<Vec<String>>,
    /// The same, with whose preview each was: (preview, service).
    pub shots_of: Mutex<Vec<(String, String)>>,
    /// The notes each screenshot was asked to crop (a `#missing` selector finds nothing).
    pub crops_asked: Mutex<Vec<String>>,
    /// What an agent's run (`…/try`) answers.
    pub tried: Mutex<Option<roll_previews::ports::Tried>>,
    /// The sign-in each agent's run was asked for.
    pub try_logins: Mutex<Vec<Option<roll_previews::ports::Login>>>,
    /// What the first page's run says its pages served.
    pub served: Mutex<Vec<(String, Vec<u8>)>>,
    /// Where each drain follower asked to start (`drain_from`'s `since`), and the end the test
    /// writes the followed container's lines into (`(stderr, "<stamp> <text>")`).
    pub drain_since: Mutex<Vec<String>>,
    pub drain_tx: Mutex<Option<tokio::sync::mpsc::Sender<(bool, String)>>>,
    /// A roll apps backend's own traces (its `pv-` environment's), and their spans; and whether each
    /// deploy asked for them (the project's `traces`).
    pub app_traces: Mutex<Vec<(roll_previews::engine::traces::TraceRow, Vec<roll_previews::engine::traces::Span>)>>,
    pub traces_asked: Mutex<HashMap<(String, String), bool>>,
    /// Tars written into services, by the directory they were written under.
    pub files: Mutex<HashMap<String, Vec<u8>>>,
    /// Services the runtime says run on this node, and those put to sleep.
    pub running: Mutex<std::collections::HashSet<(String, String)>>,
    /// The hosts each preview's egress proxy refused, as the engine's timer pass asks for them.
    pub refused: Mutex<HashMap<String, Vec<String>>>,
    pub slept: Mutex<Vec<(String, String)>>,
    /// The PNG every screenshot is (unset: the backend can't take one), and the previews taken.
    pub shot: Mutex<Option<Vec<u8>>>,
    /// What each screenshot run says it left out.
    pub skipped: Mutex<roll_previews::Skipped>,
    /// How long each screenshot run's containers ran.
    pub container_ms: Mutex<u64>,
    /// The sign-in each screenshot run was asked for (`checks.login`), by preview.
    pub logins: Mutex<Vec<(String, Option<roll_previews::ports::Login>)>>,
    /// What the screenshot's page logs as its first error.
    pub page_says: Mutex<Option<String>>,
    /// The API operations a screenshot reads when it's asked to (`checks.openapi`), by a
    /// revision the preview runs.
    pub api: Mutex<HashMap<String, Vec<String>>>,
    /// Each service's last deploy asked for the feedback button.
    pub feedback: Mutex<HashMap<(String, String), bool>>,
    pub shots: Mutex<Vec<String>>,
    /// The pages each screenshot run was asked for, in order, by preview.
    pub asked_pages: Mutex<Vec<(String, Vec<String>)>>,
    /// The page states each screenshot was asked to reach, by name.
    pub states: Mutex<Vec<String>>,
    /// The flows each screenshot run was asked to replay, by preview.
    pub flows: Mutex<Vec<(String, Vec<roll_previews::flows::FlowRun>)>>,
    /// Each flows' run: its preview, the service it ran as (`web@flows` on copies), its engine
    /// (`None`: Chromium) and its flows' names.
    pub flow_runs: Mutex<Vec<FlowRunAsked>>,
    /// The sign-in each flows' run was asked to take first: its preview, its service and the sign-in.
    pub flow_logins: Mutex<Vec<(String, String, Option<roll_previews::ports::Login>)>>,
    /// How many flows' runs have to be going at once before one goes on (0: none waits), and the
    /// most that ran side by side while it was set.
    pub flows_together: AtomicUsize,
    pub flows_now: AtomicUsize,
    pub flows_peak: AtomicUsize,
    /// The other browsers' run fails (no `browser:` pages come back).
    pub no_browsers: std::sync::atomic::AtomicBool,
    /// A page whose picture isn't `shot`'s, by its entry (`flow:checkout.1`).
    pub page_png: Mutex<HashMap<String, Vec<u8>>>,
    /// What a page's run says of it besides its picture, by its entry (a flow checkpoint whose
    /// replay failed: `step` and `step_at`).
    pub page_report: Mutex<HashMap<String, roll_previews::PageReport>>,
    /// What a preview's next flows' runs say of their pages, one map a run, before `page_report`
    /// (a first try that fails on timing, and a second that passes).
    pub flow_reports: Mutex<HashMap<String, std::collections::VecDeque<HashMap<String, roll_previews::PageReport>>>>,
    /// The files each flow's scripts name, by flow: what a run asked for its coverage says.
    pub coverage: Mutex<HashMap<String, Vec<String>>>,
    /// What a run asked to record hands back of each flow named here (its recording's JSON, and
    /// when its steps started), as `shot.js` does of a failed one.
    pub flow_recordings: Mutex<HashMap<String, (String, Vec<roll_previews::recording::StepAt>)>>,
    /// What each flow's scripts' maps say of their files' lines, by flow, then file.
    pub coverage_lines: Mutex<HashMap<String, std::collections::BTreeMap<String, String>>>,
    /// How many screenshot runs fail next (after saying what they were asked).
    pub fail_shots: AtomicUsize,
    /// How many flows' runs in another engine (`firefox`) fail next, by engine.
    pub fail_engine: Mutex<HashMap<String, usize>>,
    /// Runs as each screenshot run takes its pages, with the run's preview, service and (on roll's
    /// runtime) the variables it started with: where a test's page writes.
    pub on_shot: Mutex<Option<OnShot>>,
}

#[async_trait]
impl Apps for FakeApps {
    async fn deploy(&self, t: &Target) -> anyhow::Result<Option<String>> {
        if let Some(f) = self.on_deploy.lock().as_ref() {
            f();
        }
        // What the backend was sent, whatever it answers.
        self.vars.lock().insert((t.preview.clone(), t.service.clone()), t.vars.clone());
        self.hooks.lock().insert((t.preview.clone(), t.service.clone()), t.webhooks.clone());
        self.bypass.lock().insert((t.preview.clone(), t.service.clone()), t.bypass_sha256.clone());
        self.access.lock().insert((t.preview.clone(), t.service.clone()), t.apps_access());
        self.untrusted.lock().insert((t.preview.clone(), t.service.clone()), t.untrusted);
        if self.still.load(Ordering::SeqCst) > 0 {
            self.still.fetch_sub(1, Ordering::SeqCst);
            return Err(roll_previews::ports::StillDeploying("building".into()).into());
        }
        if self.fail_deploy.load(Ordering::SeqCst) > 0 {
            self.fail_deploy.fetch_sub(1, Ordering::SeqCst);
            anyhow::bail!("the build failed");
        }
        self.deployed.lock().insert((t.preview.clone(), t.service.clone()), t.revision.clone());
        if let Some(n) = t.rebuild {
            self.rebuilt.lock().push((t.preview.clone(), t.service.clone(), n));
        }
        self.vars.lock().insert((t.preview.clone(), t.service.clone()), t.vars.clone());
        self.feedback.lock().insert((t.preview.clone(), t.service.clone()), t.feedback);
        self.egress.lock().insert((t.preview.clone(), t.service.clone()), t.egress);
        self.traces_asked.lock().insert((t.preview.clone(), t.service.clone()), t.traces);
        Ok(None)
    }
    async fn catalog(&self, _project: &str) -> anyhow::Result<Option<Vec<roll_previews::ports::CatalogService>>> {
        Ok(self.catalog.lock().clone())
    }
    async fn preview_domain(&self, _project: &str) -> Option<(String, bool)> {
        self.domain.lock().clone()
    }
    async fn memory_mb(&self, _: &str, _: &str) -> Option<u32> {
        *self.memory.lock()
    }
    async fn can_swap(&self, _: &str, _: &str) -> anyhow::Result<bool> {
        Ok(self.runtime.load(Ordering::SeqCst))
    }
    async fn fetch(&self, preview: &str, service: &str, url: &str, _: Option<&str>, path: &str, _: bool, _: usize) -> anyhow::Result<Option<roll_previews::ports::Fetched>> {
        // A runtime service that isn't up starts first, with what the engine gives it.
        if self.runtime.load(Ordering::SeqCst) {
            let source = self.env_source.lock().as_ref().and_then(|w| w.upgrade());
            if let Some(source) = source {
                let (t, vars) = source.env(preview, service).await?;
                self.started.lock().push((preview.to_string(), service.to_string(), t.revision, vars));
            }
        }
        let status = self.fetched.lock().get(&format!("{service} {url}{path}")).copied().unwrap_or(200);
        if let Some(body) = self.json.lock().get(&format!("{preview} {path}")) {
            return Ok(Some(roll_previews::ports::Fetched { status, headers: vec![("content-type".into(), "application/json".into())], body: body.clone().into_bytes(), truncated: false }));
        }
        Ok(Some(roll_previews::ports::Fetched { status, headers: Vec::new(), body: Vec::new(), truncated: false }))
    }
    async fn sign_in(&self, preview: &str, service: &str, _: &str, _: &str, body: Vec<u8>) -> anyhow::Result<Option<roll_previews::ports::SignInAnswer>> {
        self.sign_ins.lock().push((preview.to_string(), service.to_string(), String::from_utf8_lossy(&body).into_owned()));
        // The session, a cookie it clears, and roll's own (never the app's to carry).
        let set_cookies = vec![format!("sid=session-of-{preview}; Path=/; HttpOnly"), "flash=; Max-Age=0".to_string(), "__roll_dpl=cs_1; Path=/".to_string()];
        Ok(Some(roll_previews::ports::SignInAnswer { status: 200, set_cookies, authorization: None, body: Vec::new() }))
    }
    async fn send(&self, preview: &str, service: &str, ask: roll_previews::ports::Ask<'_>) -> anyhow::Result<Option<roll_previews::ports::Fetched>> {
        let roll_previews::ports::Ask { method, path, session, .. } = ask;
        if !self.runtime.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let source = self.env_source.lock().as_ref().and_then(|w| w.upgrade());
        if let Some(source) = source {
            let (t, vars) = source.env(preview, service).await?;
            self.started.lock().push((preview.to_string(), service.to_string(), t.revision, vars));
        }
        self.sent.lock().push((preview.to_string(), service.to_string(), method.to_string()));
        // Signed out (or with another run's session) on a private path.
        let own = format!("sid=session-of-{preview}");
        if self.private.lock().iter().any(|p| p == path) && session.and_then(|s| s.cookie.as_deref()) != Some(own.as_str()) {
            return Ok(Some(roll_previews::ports::Fetched { status: 401, headers: Vec::new(), body: Vec::new(), truncated: false }));
        }
        let status = self.sent_status.lock().get(&format!("{preview} {method} {path}")).copied().unwrap_or(200);
        Ok(Some(roll_previews::ports::Fetched { status, headers: Vec::new(), body: Vec::new(), truncated: false }))
    }
    fn requests(&self, preview: &str) -> Vec<roll_previews::RequestLine> {
        self.request_log.lock().get(preview).cloned().unwrap_or_default()
    }
    async fn probe(&self, _: &str, _: &str, _path: &str) -> anyhow::Result<Option<(u16, String)>> {
        if self.starting.load(Ordering::SeqCst) > 0 {
            self.starting.fetch_sub(1, Ordering::SeqCst);
            return Err(roll_previews::ports::StillDeploying("starting".into()).into());
        }
        Ok(self.answers.lock().clone())
    }
    async fn wake(&self, preview: &str, service: &str) -> anyhow::Result<()> {
        self.woken.lock().push((preview.to_string(), service.to_string()));
        Ok(())
    }
    async fn sleep(&self, p: &str, s: &str) {
        self.slept.lock().push((p.to_string(), s.to_string()));
    }
    async fn reset_data(&self, p: &str, s: &str) -> anyhow::Result<Option<Vec<String>>> {
        self.data_reset.lock().push((p.to_string(), s.to_string()));
        Ok(Some(vec!["mysql".to_string()]))
    }
    async fn remove(&self, p: &str, s: &str) -> anyhow::Result<()> {
        if self.fail_remove.load(Ordering::SeqCst) > 0 {
            self.fail_remove.fetch_sub(1, Ordering::SeqCst);
            anyhow::bail!("the runtime is busy");
        }
        self.deployed.lock().remove(&(p.to_string(), s.to_string()));
        self.removed.lock().push((p.to_string(), s.to_string()));
        Ok(())
    }
    async fn metrics(&self, _: &str, service: &str) -> Option<(f64, u64)> {
        self.metrics.lock().get(service).copied()
    }
    async fn spent_usd(&self, _: &str, _: &str) -> Option<f64> {
        *self.spent.lock()
    }
    async fn hold_down(&self, p: &str, s: &str, down: bool) -> anyhow::Result<()> {
        self.held.lock().push((p.to_string(), s.to_string(), down));
        Ok(())
    }
    async fn browser_checks(&self, _: &str, service: &str) -> Option<Vec<roll_previews::ports::BrowserCheckResult>> {
        self.browser.lock().get(service).cloned()
    }
    async fn live_build(&self, _: &str, service: &str) -> Option<roll_previews::ports::LiveBuild> {
        self.live.lock().get(service).cloned().map(|(revision, url)| roll_previews::ports::LiveBuild { id: format!("dep_{revision}"), revision, url })
    }
    async fn view_build(&self, _: &str, service: &str, deployment: &str, plain: &[(String, String)], _: &[roll_previews::ports::BranchVars]) -> anyhow::Result<Option<String>> {
        self.views.lock().push((service.to_string(), deployment.to_string(), plain.to_vec()));
        Ok(Some(format!("https://view-{deployment}--pv-x.apps.test")))
    }
    async fn views(&self) -> bool {
        self.has_views.load(Ordering::SeqCst)
    }
    async fn active_deployment(&self, _: &str, _: &str) -> anyhow::Result<Option<String>> {
        Ok(Some(format!("dep_{}", self.active_reads.fetch_add(1, Ordering::SeqCst) + 1)))
    }
    async fn view(&self, preview: &str, service: &str, name: &str, deployment: &str, plain: &[(String, String)], _: &[roll_previews::ports::BranchVars]) -> anyhow::Result<Option<roll_previews::ports::ViewStatus>> {
        let key = (preview.to_string(), service.to_string(), name.to_string());
        let taken = self.views_taken.load(Ordering::SeqCst) || self.views_of.lock().get(&key).is_some_and(|d| d != deployment);
        if taken {
            return Err(roll_previews::ports::ViewTaken(name.to_string()).into());
        }
        self.views_of.lock().insert(key.clone(), deployment.to_string());
        let mut live = self.views_live.lock();
        if live.contains_key(&key) {
            return Ok(Some(roll_previews::ports::ViewStatus::Ready(self.views_unreached.lock().clone())));
        }
        live.insert(key.clone(), plain.to_vec());
        self.views_made.lock().push((key.0, key.1, key.2, plain.to_vec()));
        Ok(Some(roll_previews::ports::ViewStatus::Starting))
    }
    async fn delete_view(&self, preview: &str, service: &str, name: &str) -> anyhow::Result<()> {
        let key = (preview.to_string(), service.to_string(), name.to_string());
        self.views_of.lock().remove(&key);
        if self.views_live.lock().remove(&key).is_some() {
            self.views_deleted.lock().push(key);
        }
        Ok(())
    }
    async fn errors(&self, preview: &str, service: &str, _: i64, _: Option<&roll_previews::engine::ErrorMasks<'_>>) -> roll_previews::Result<Vec<roll_previews::ErrorGroup>> {
        // `pv_…/web` (one preview's) over `web` (every preview's).
        let errors = self.errors.lock();
        Ok(errors.get(&format!("{preview}/{service}")).or_else(|| errors.get(service)).cloned().unwrap_or_default())
    }
    async fn logs(&self, _: &str, _: &str, _: usize) -> Vec<String> {
        self.log.lock().clone()
    }
    async fn follow(&self, _: &str, _: &str, _: usize) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        let lines = self.followed.lock().clone()?;
        let (tx, rx) = tokio::sync::mpsc::channel(lines.len().max(1));
        for l in lines {
            let _ = tx.try_send(l);
        }
        Some(rx)
    }
    async fn traces(&self, _: &str, _: &str, _: i64) -> Vec<roll_previews::engine::traces::TraceRow> {
        self.app_traces.lock().iter().map(|(r, _)| r.clone()).collect()
    }
    async fn trace(&self, _: &str, _: &str, trace: &str) -> Option<Vec<roll_previews::engine::traces::Span>> {
        self.app_traces.lock().iter().find(|(r, _)| r.trace == trace).map(|(_, s)| s.clone())
    }
    /// What was written under `path` (nothing: an empty stream, as `docker cp` of a missing path).
    async fn read_files(&self, _: &str, _: &str, path: &str) -> anyhow::Result<Option<roll_previews::ports::FileStream>> {
        let got = self.files.lock().get(path).cloned().unwrap_or_default();
        Ok(Some(Box::new(std::io::Cursor::new(got))))
    }
    async fn write_files(&self, _: &str, _: &str, dir: &str, tar: &std::path::Path) -> anyhow::Result<bool> {
        self.files.lock().insert(dir.to_string(), std::fs::read(tar)?);
        Ok(true)
    }
    /// A forwarded port that echoes what it's sent.
    async fn forward(&self, _: &str, _: &str, _: u16) -> anyhow::Result<Option<Box<dyn roll_previews::ports::ShellIo>>> {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(theirs);
            let _ = tokio::io::copy(&mut r, &mut w).await;
        });
        Ok(Some(Box::new(ours)))
    }
    /// A terminal that echoes what it's sent.
    async fn shell(&self, _: &str, service: &str, _: u16, _: u16) -> anyhow::Result<Option<roll_previews::ports::Shell>> {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(theirs);
            let _ = tokio::io::copy(&mut r, &mut w).await;
        });
        Ok(Some(roll_previews::ports::Shell { id: format!("exec-{service}"), io: Box::new(ours) }))
    }
    async fn drain_from(&self, _: &str, _: &str, since: &str) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        self.drain_since.lock().push(since.to_string());
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        *self.drain_tx.lock() = Some(tx);
        Some(rx)
    }
    async fn seed(&self, job: &roll_previews::ports::SeedJob) -> anyhow::Result<(i32, String)> {
        let db = job.env.iter().find(|(k, _)| k == "DATABASE_URL").map(|(_, v)| v.clone()).unwrap_or_default();
        let ms = self.seed_ms.load(Ordering::SeqCst);
        if ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        }
        if let Some(f) = self.on_seed.lock().as_ref() {
            f(&db);
        }
        self.seeds.lock().push(db);
        *self.last_job_env.lock() = job.env.clone();
        self.seed_egress.lock().push(job.egress);
        let at_rev = self.deployed.lock().values().filter(|r| **r == job.revision).count();
        self.runs.lock().push((job.seed.run.clone(), job.revision.clone(), at_rev));
        // A job that prints what it was given.
        let printed: Vec<String> = job.env.iter().filter(|(k, _)| k == "STRIPE_KEY").map(|(k, v)| format!(", {k}={v}")).collect();
        Ok((self.seed_exit.load(Ordering::SeqCst), format!("seed output{}", printed.concat())))
    }
    async fn screenshot(&self, preview: &str, service: &str, opts: &roll_previews::ports::ShotOptions) -> anyhow::Result<Option<roll_previews::ports::Shot>> {
        let Some(png) = self.shot.lock().clone() else { return Ok(None) };
        self.shot_services.lock().push(service.to_string());
        self.shots_of.lock().push((preview.to_string(), service.to_string()));
        // The API the preview serves: by any revision it runs (whichever service is first).
        let revs: Vec<String> = self.deployed.lock().iter().filter(|((p, _), _)| p == preview).map(|(_, r)| r.clone()).collect();
        let api = opts.openapi.as_ref().and_then(|_| revs.iter().find_map(|r| self.api.lock().get(r).cloned()));
        self.shots.lock().push(preview.to_string());
        self.asked_pages.lock().push((preview.to_string(), opts.pages.clone()));
        if !opts.stories_first.is_empty() {
            self.stories_first.lock().push((preview.to_string(), opts.stories_first.clone()));
        }
        self.states.lock().extend(opts.states.iter().map(|s| s.name.clone()));
        if !opts.flows.is_empty() {
            self.flows.lock().push((preview.to_string(), opts.flows.clone()));
            self.flow_runs.lock().push((preview.to_string(), service.to_string(), opts.engine.clone(), opts.flows.iter().map(|f| f.name.clone()).collect()));
            self.flow_logins.lock().push((preview.to_string(), service.to_string(), opts.login.clone()));
            let together = self.flows_together.load(Ordering::SeqCst);
            if together > 0 {
                let now = self.flows_now.fetch_add(1, Ordering::SeqCst) + 1;
                self.flows_peak.fetch_max(now, Ordering::SeqCst);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while self.flows_peak.load(Ordering::SeqCst) < together && self.flows_together.load(Ordering::SeqCst) > 0 {
                    if std::time::Instant::now() >= until {
                        // They go in turn: no other waits as long, and the test reads the peak.
                        self.flows_together.store(0, Ordering::SeqCst);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                self.flows_now.fetch_sub(1, Ordering::SeqCst);
            }
        }
        // On roll's runtime a run on a copy (`web@flows`) starts with what the engine gives it.
        let mut vars = Vars::new();
        if self.runtime.load(Ordering::SeqCst) && service.contains('@') {
            let source = self.env_source.lock().as_ref().and_then(|w| w.upgrade());
            if let Some(source) = source {
                let (t, v) = source.env(preview, service).await?;
                self.started.lock().push((preview.to_string(), service.to_string(), t.revision, v.clone()));
                vars = v;
            }
        }
        // In a roll apps view (`<service>@<view>` to the test's page), with the view's variables.
        let mut on = service.to_string();
        if let Some(view) = &opts.view {
            if self.view_holder_old.load(Ordering::SeqCst) {
                return Err(roll_previews::ports::NoView("node-b".into()).into());
            }
            vars = self.views_live.lock().get(&(preview.to_string(), service.to_string(), view.clone())).cloned().unwrap_or_default();
            on = format!("{service}@{view}");
        }
        if let Some(f) = self.on_shot.lock().as_ref() {
            f(preview, &on, &vars);
        }
        if self.fail_shots.load(Ordering::SeqCst) > 0 {
            self.fail_shots.fetch_sub(1, Ordering::SeqCst);
            anyhow::bail!("the browser crashed");
        }
        let engine_fails = opts.engine.as_ref().is_some_and(|e| {
            self.fail_engine.lock().get_mut(e).is_some_and(|n| {
                let fails = *n > 0;
                *n = n.saturating_sub(1);
                fails
            })
        });
        if engine_fails {
            anyhow::bail!("its flows took over 145 s");
        }
        // A flows' run takes what the runtime's would (`pages_budget`), the rest said as skipped.
        let (asked, cut): (Vec<String>, Vec<String>) = if opts.pages_only {
            let (taken, cut) = roll_previews::runtime::shot_pages(opts);
            (taken.into_iter().cloned().collect(), cut)
        } else {
            (opts.pages.clone(), Vec::new())
        };
        let dropped = self.drop_pages.lock().clone();
        let this_run = if opts.flows.is_empty() { None } else { self.flow_reports.lock().get_mut(preview).and_then(|q| q.pop_front()) };
        let pages = asked
            .into_iter()
            .filter(|p| !dropped.contains(p))
            .chain(opts.browsers.iter().filter(|_| !self.no_browsers.load(Ordering::SeqCst)).map(|b| format!("browser:{b}")))
            // A Storybook with two stories, those asked for first, and a change's own.
            .chain(opts.stories.iter().flat_map(|_| ["story:button--primary".to_string(), "story:button--secondary".to_string()]))
            .chain(opts.stories.iter().flat_map(|_| opts.stories_first.iter().filter(|i| !self.new_stories.lock().contains(i)).map(|i| format!("story:{i}")).collect::<Vec<_>>()))
            .chain(opts.stories.iter().filter(|_| !opts.changed.is_empty()).flat_map(|_| self.change_stories.lock().iter().map(|i| format!("story:{i}")).collect::<Vec<_>>()))
            .map(|path| roll_previews::ports::PageShot { png: self.page_png.lock().get(&path).cloned().unwrap_or_else(|| png.clone()), report: this_run.as_ref().and_then(|r| r.get(&path)).or(self.page_report.lock().get(&path)).cloned().unwrap_or_default(), path, errors: 0 })
            .collect();
        self.crops_asked.lock().extend(opts.crops.iter().map(|c| c.note.clone()));
        self.logins.lock().push((preview.to_string(), opts.login.clone()));
        let login = opts.login.as_ref().map(|l| format!("signed in through {} before its pages", l.page));
        let crops = opts.crops.iter().filter(|c| c.selector != "#missing").map(|c| (c.note.clone(), png.clone())).collect();
        let health = self.page_says.lock().clone().map(|said| roll_previews::PageHealth { errors: 1, first_error: Some(said), failed: 0, first_failed: None, unstable: false });
        let mut skipped = self.skipped.lock().clone();
        skipped.pages.extend(cut);
        let coverage = if opts.coverage {
            let (said, lines) = (self.coverage.lock(), self.coverage_lines.lock());
            let covered = |f: &str| Some(roll_previews::coverage::Covered { sources: said.get(f)?.clone(), lines: lines.get(f).cloned().unwrap_or_default(), ..Default::default() });
            opts.flows.iter().filter_map(|f| Some(roll_previews::coverage::Ran { flow: f.name.clone(), covered: covered(&f.name)?, whole: true })).collect()
        } else {
            Vec::new()
        };
        let recordings = if opts.record {
            let said = self.flow_recordings.lock();
            opts.flows.iter().filter_map(|f| said.get(&f.name).map(|(json, steps)| roll_previews::recording::FlowTake { flow: f.name.clone(), steps: steps.clone(), json: json.clone() })).collect()
        } else {
            Vec::new()
        };
        Ok(Some(roll_previews::ports::Shot { png, speed: None, health, a11y: None, phone: None, pages, text: None, links: None, api, crops, bodies: self.served.lock().clone(), login, skipped, coverage, recordings, container_ms: *self.container_ms.lock() }))
    }
    async fn try_page(&self, _preview: &str, _service: &str, _path: &str, _steps: &[roll_previews::settings::Step], login: Option<&roll_previews::ports::Login>) -> anyhow::Result<Option<roll_previews::ports::Tried>> {
        self.try_logins.lock().push(login.cloned());
        Ok(self.tried.lock().clone().map(|t| roll_previews::ports::Tried { login: login.map(|l| format!("signed in through {} first", l.page)), ..t }))
    }
    fn status(&self, p: &str, s: &str) -> Option<ServiceState> {
        self.running.lock().contains(&(p.to_string(), s.to_string())).then_some(ServiceState::Running)
    }
    fn running(&self) -> Vec<(String, String)> {
        self.running.lock().iter().cloned().collect()
    }
    fn warm(&self, _: &str, _: &str) -> bool {
        false
    }
    async fn egress_refused(&self, p: &str) -> Vec<String> {
        self.refused.lock().get(p).cloned().unwrap_or_default()
    }
    async fn can(&self, _: &str) -> anyhow::Result<roll_previews::ports::Can> {
        anyhow::ensure!(!*self.can_fails.lock(), "the catalog couldn't be read");
        Ok(self.can.lock().clone().unwrap_or_else(|| roll_previews::ports::Can::of("fake", code_preview::Can::ALL)))
    }
    async fn intercepted(&self, _: &str) -> Option<roll_previews::AppsIntercepted> {
        None
    }
}

/// roll secrets as previews see it: every `ensure` (environment, trusted). With `dynamic`, each
/// A Git URL service's repository: records each status and comment (a comment gets id 77,
/// edits name it). `connected: false` posts nothing.
/// A project's log drains: whether they take previews' output (every source), and every line
/// sent (environment, service, source, line).
#[derive(Default)]
pub struct FakeDrains {
    pub wanted: std::sync::atomic::AtomicBool,
    pub sent: Mutex<Vec<(String, String, &'static str, roll_previews::ports::DrainLine)>>,
}

#[async_trait]
impl roll_previews::ports::Drains for FakeDrains {
    async fn wanted(&self, _: &str, _: roll_previews::ports::DrainSource) -> bool {
        self.wanted.load(Ordering::SeqCst)
    }
    fn send(&self, _: &str, environment: &str, service: &str, source: roll_previews::ports::DrainSource, lines: Vec<roll_previews::ports::DrainLine>) {
        self.sent.lock().extend(lines.into_iter().map(|l| (environment.to_string(), service.to_string(), source.as_str(), l)));
    }
}

/// A posted status: service, sha, state, description, link.
pub type PostedStatus = (String, String, String, String, Option<String>);

pub struct FakeGitReport {
    pub connected: std::sync::atomic::AtomicBool,
    pub statuses: Mutex<Vec<PostedStatus>>,
    pub comments: Mutex<Vec<(u64, Option<u64>, String)>>,
}

impl Default for FakeGitReport {
    fn default() -> Self {
        FakeGitReport { connected: std::sync::atomic::AtomicBool::new(true), statuses: Mutex::new(Vec::new()), comments: Mutex::new(Vec::new()) }
    }
}

#[async_trait]
impl roll_previews::ports::GitReport for FakeGitReport {
    async fn status(&self, service: &str, sha: &str, state: &str, description: &str, target_url: Option<&str>) -> anyhow::Result<bool> {
        if !self.connected.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.statuses.lock().push((service.into(), sha.into(), state.into(), description.into(), target_url.map(Into::into)));
        Ok(true)
    }
    async fn comment(&self, _service: &str, _repo: &str, number: u64, body: &str, existing: Option<u64>) -> anyhow::Result<Option<u64>> {
        if !self.connected.load(Ordering::SeqCst) {
            return Ok(None);
        }
        self.comments.lock().push((number, existing, body.into()));
        Ok(Some(77))
    }
}

/// resolve issues a credential (`DB_PASSWORD=pw-<n>` under lease `lease-<n>`); renewals and
/// revocations are recorded, and a lease in `ended` can't be renewed.
#[derive(Default)]
pub struct FakeSecrets {
    pub ensured: Mutex<Vec<(String, bool)>>,
    pub dynamic: std::sync::atomic::AtomicBool,
    pub issued: AtomicUsize,
    pub renewed: Mutex<Vec<String>>,
    pub revoked: Mutex<Vec<String>>,
    pub ended: Mutex<std::collections::HashSet<String>>,
    /// What each ensure said the preview branched.
    pub branched: Mutex<Vec<(Kind, String)>>,
    /// Keys resolve answers as followed (links to a branched parent: nothing of it resolved).
    pub followed: Mutex<Vec<(String, Kind, String, String)>>,
    /// The base's links (`links`), and what each ensure set as the environment's own keys.
    pub links: Mutex<Vec<(String, Kind, String, String)>>,
    pub own: Mutex<Vec<(String, String)>>,
    /// The references the last ensure sent.
    pub refs: Mutex<Vec<(String, String)>>,
    /// Resolves that asked for placeholders: (consumer, maker).
    pub placeholders: Mutex<Vec<(String, String)>>,
    /// What those resolves answer as placeholders: (key, its bound hosts).
    pub placeholder_hosts: Mutex<Vec<(String, Vec<String>)>>,
    /// Values every resolve answers (static secrets).
    pub values: Mutex<Vec<(String, String)>>,
    /// What every resolve says is wrong (`KEY: why`).
    pub problems: Mutex<Vec<String>>,
    /// Why each resolve was asked for (`logs`: values read to mask output).
    pub reasons: Mutex<Vec<String>>,
}

#[async_trait]
impl roll_previews::ports::Secrets for FakeSecrets {
    async fn ensure(&self, _: &str, env: &str, _: &str, vars: &[(String, String)], refs: &[(String, String)], trusted: bool, _: i64, branches: &[(Kind, String)]) -> anyhow::Result<()> {
        self.ensured.lock().push((env.to_string(), trusted));
        *self.refs.lock() = refs.to_vec();
        *self.branched.lock() = branches.to_vec();
        *self.own.lock() = vars.to_vec();
        Ok(())
    }
    async fn resolve_with_placeholders(&self, project: &str, env: &str, untrusted: bool, dynamic: bool, consumer: &str, maker: &str) -> anyhow::Result<roll_previews::ports::Resolved> {
        self.placeholders.lock().push((consumer.to_string(), maker.to_string()));
        let mut got = self.resolve(project, env, untrusted, dynamic, consumer).await?;
        got.placeholders = self.placeholder_hosts.lock().clone();
        Ok(got)
    }
    async fn resolve(&self, _: &str, _: &str, _: bool, dynamic: bool, reason: &str) -> anyhow::Result<roll_previews::ports::Resolved> {
        self.reasons.lock().push(reason.to_string());
        let followed = self.followed.lock().clone();
        let values = self.values.lock().clone();
        if !dynamic || !self.dynamic.load(Ordering::SeqCst) {
            return Ok(roll_previews::ports::Resolved { followed, values, problems: self.problems.lock().clone(), ..Default::default() });
        }
        let n = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let values = values.into_iter().chain([("DB_PASSWORD".into(), format!("pw-{n}"))]).collect();
        Ok(roll_previews::ports::Resolved { values, problems: Vec::new(), leases: vec![format!("lease-{n}")], followed, plain: Vec::new(), placeholders: Vec::new() })
    }
    async fn links(&self, _: &str, _: &str) -> anyhow::Result<Vec<(String, Kind, String, String)>> {
        Ok(self.links.lock().clone())
    }
    async fn renew(&self, _: &str, lease: &str) -> anyhow::Result<Option<i64>> {
        if self.ended.lock().contains(lease) {
            return Ok(None);
        }
        self.renewed.lock().push(lease.to_string());
        Ok(Some(i64::MAX / 2))
    }
    async fn revoke(&self, _: &str, lease: &str) -> anyhow::Result<()> {
        self.revoked.lock().push(lease.to_string());
        Ok(())
    }
    async fn delete(&self, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

pub struct Env {
    pub secrets: Arc<FakeSecrets>,
    pub _dir: tempfile::TempDir,
    pub ws: Arc<Workspace>,
    pub engine: Arc<Engine>,
    pub code: Arc<FakeCode>,
    pub pg: Arc<FakeData>,
    pub redis: Arc<FakeData>,
    /// A search cluster's fake, placed in the project only by [`env_with_search`].
    pub search: Arc<FakeData>,
    /// A storage bucket's fake, placed in the project only by [`env_with_bucket`].
    pub bucket: Arc<FakeData>,
    pub apps: Arc<FakeApps>,
    pub project: String,
}

impl Env {
    /// What the previews database keeps, to look for a value at rest: SQLite's file and its WAL,
    /// or on Postgres (`ROLL_CODE_TEST_DATABASE`) every row of every table.
    pub fn at_rest(&self) -> String {
        let file = self._dir.path().join("previews.db");
        if !std::env::var(code_sql::TEST_DATABASE_ENV).is_ok_and(|u| !u.is_empty()) {
            return ["previews.db", "previews.db-wal"].iter().map(|f| String::from_utf8_lossy(&std::fs::read(file.with_file_name(f)).unwrap_or_default()).into_owned()).collect();
        }
        // The schema the store made for this file.
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(file), "previews").unwrap();
        db.read(|c| {
            let mut rows = Vec::new();
            for table in c.query("SELECT tablename FROM pg_tables WHERE schemaname = current_schema()", (), |r| r.get::<_, String>(0))? {
                rows.extend(c.query(&format!("SELECT CAST(t AS TEXT) FROM \"{table}\" t"), (), |r| r.get::<_, String>(0))?);
            }
            Ok::<_, code_sql::Error>(rows.join("\n"))
        })
        .unwrap()
    }
}

/// Whoever wrote an `@roll preview …` command, as roll code vouches for them: someone who can
/// push to these repos (beyond the change's own).
pub struct Pushes(pub &'static [&'static str]);

#[async_trait]
impl code_control::ext::Commenter for Pushes {
    async fn can_push(&self, repo: &str) -> bool {
        self.0.contains(&repo)
    }
}

pub fn change(id: &str, n: i64) -> ChangeInfo {
    ChangeInfo {
        id: id.into(),
        repo: "acme/web".into(),
        number: n,
        title: format!("change {n}"),
        branch: Some(format!("feat/{n}")),
        base_branch: None,
        head: format!("cs_{n}a"),
        open: true,
        queued: false,
        draft: false,
        labels: Vec::new(),
        trusted: true,
        approved: false,
        author: "carol".into(),
        verified_author: Some("carol".into()),
        host: Some("github".into()),
        author_from_host: false,
        description_page: None,
        github_pr: Some(100 + n),
        owner_id: "own_acme".into(),
    }
}

/// A sealer for tests: hex, bound to its associated data (no value shows in the file).
pub struct HexSealer;

impl roll_previews::ports::Sealer for HexSealer {
    fn seal(&self, aad: &str, plain: &str) -> String {
        format!("v1:{}|{}", hex::encode(aad), hex::encode(plain))
    }
    fn open(&self, aad: &str, sealed: &str) -> Option<String> {
        let rest = sealed.strip_prefix(&format!("v1:{}|", hex::encode(aad)))?;
        String::from_utf8(hex::decode(rest).ok()?).ok()
    }
}

pub fn env(settings: serde_json::Value) -> Env {
    env_of(settings, &[], |_| {})
}

/// [`env`] with the engine's config changed.
pub fn env_with_config(settings: serde_json::Value, cfg: impl FnOnce(&mut Config)) -> Env {
    env_of(settings, &[], cfg)
}

/// [`env`] with a search cluster (`srch_logs`) in the project too.
pub fn env_with_search(settings: serde_json::Value) -> Env {
    env_of(settings, &[(roll_workspace::Kind::Search, "srch_logs")], |_| {})
}

/// [`env`] with a storage bucket (`bkt_files`) in the project too.
pub fn env_with_bucket(settings: serde_json::Value) -> Env {
    env_of(settings, &[(roll_workspace::Kind::Bucket, "bkt_files")], |_| {})
}

fn env_of(settings: serde_json::Value, more: &[(roll_workspace::Kind, &str)], cfg: impl FnOnce(&mut Config)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(Workspace::open(&code_sql::Target::Sqlite(dir.path().join("ws.db")), Default::default()).unwrap());
    let p = ws.create("", "shop", "", None).unwrap();
    for (kind, r) in [(roll_workspace::Kind::Repo, "acme/web"), (roll_workspace::Kind::Repo, "acme/api"), (roll_workspace::Kind::Postgres, "prj_db"), (roll_workspace::Kind::Redis, "rdb_cache")] {
        ws.place(roll_workspace::Scope::All, &p.id, kind, r, 0.0, 0.0).unwrap();
    }
    for (kind, r) in more {
        ws.place(roll_workspace::Scope::All, &p.id, *kind, r, 0.0, 0.0).unwrap();
    }
    let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("previews.db")), Default::default()).unwrap());
    // A deployment key, as rolld has one: pasted values are kept sealed.
    store.set_sealer(Arc::new(HexSealer)).unwrap();
    let s = Settings::default().patched(&settings).unwrap();
    store.put_settings(&p.id, &s).unwrap();
    let code = Arc::new(FakeCode::default());
    code.heads.lock().insert("acme/web@main".into(), "cs_web0".into());
    code.heads.lock().insert("acme/api@main".into(), "cs_api0".into());
    let pg = FakeData::new(Kind::Postgres, &["prj_db"]);
    let redis = FakeData::new(Kind::Redis, &["rdb_cache"]);
    let search = FakeData::new(Kind::Search, &["srch_logs"]);
    let bucket = FakeData::new(Kind::Bucket, &["bkt_files"]);
    let apps = Arc::new(FakeApps::default());
    let secrets = Arc::new(FakeSecrets::default());
    // Masked bases off unless a test turns them on: the others test a branch masking its own copy.
    let mut config = Config { domain: "preview.test".into(), otlp: Some("127.0.0.1:7070".into()), mask_base_for: std::time::Duration::ZERO, ..Config::default() };
    cfg(&mut config);
    let engine = Engine::new(
        config,
        store,
        ws.clone(),
        code.clone(),
        vec![pg.clone(), redis.clone(), search.clone(), bucket.clone()],
        apps.clone(),
        secrets.clone(),
        Box::new(|| true),
    );
    Env { secrets, _dir: dir, ws, engine, code, pg, redis, search, bucket, apps, project: p.id }
}

