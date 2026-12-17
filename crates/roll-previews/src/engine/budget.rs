//! A budget that stops spending (docs/previews.md, "A budget that stops spending"): with
//! `budget_action: "sleep"`, a project whose month's budget is spent has its running previews put
//! to sleep and its optional runs (flows, other browsers' runs, `warm`) stopped, until the budget
//! is raised or the month ends.
//!
//! One row says a project is held ([`Store::budget_sleep`]): the node that discovers the project
//! begins it and lifts it, each in one write, so each is said once whichever node does. Every
//! preview's holder reads that row at its converge and puts its own previews to sleep, once a
//! hold ([`Slept`], a fact of the preview's): one that someone who can write the project woke
//! since is never put back to sleep by the same hold.

use super::*;
use crate::settings::BudgetAction;
use crate::store::BudgetSleep;

/// The hold a preview was put to sleep for.
const SLEPT: &str = "budget_slept";
/// The head whose screenshot run left the optional runs out: taken again once the hold lifts.
pub(super) const SKIPPED: &str = "budget_skipped";

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Slept {
    /// Which hold ([`BudgetSleep::month`], [`BudgetSleep::at`]).
    month: i64,
    at: i64,
    /// The head it ran then: a push since wakes it.
    head: String,
    /// Someone who can write the project woke it since (a visit, a push, a wake): awake as any
    /// preview is, for as long as this hold lasts.
    woken: bool,
}

impl Slept {
    fn of(&self, h: &BudgetSleep) -> bool {
        self.month == h.month && self.at == h.at
    }
}

/// Someone who can write the project woke `id` under its hold: it's awake as any preview is until
/// the hold ends (said once).
fn woken(store: &Store, id: &str, how: &str) -> Result<()> {
    let Some(mut f) = store.runtime_fact::<Slept>(id, SLEPT)? else { return Ok(()) };
    if f.woken {
        return Ok(());
    }
    f.woken = true;
    if store.set_runtime_fact(id, SLEPT, Some(&f))? {
        store.log(id, &format!("{how} while the project's preview budget is spent: it's awake again (its flows, other browsers' runs and warm still wait)"))?;
    }
    Ok(())
}

/// A visit that would start one of `id`'s services: whether it may. Yes unless the preview is
/// asleep for its project's budget; then only when `writes` says the visitor can write its project
/// (a person signed in to roll, under team access), whose visit wakes it. Anyone else sees the
/// page that says the budget is spent ([`crate::runtime`]). Unknown is a yes: a read that fails
/// never keeps a preview from a visitor. It reads the store (and `writes` roll's accounts): call
/// it off the async workers.
pub(crate) fn visit_starts(store: &Store, id: &str, writes: impl FnOnce(&str) -> bool) -> bool {
    let Ok(Some(f)) = store.runtime_fact::<Slept>(id, SLEPT) else { return true };
    if f.woken {
        return true;
    }
    let Ok(row) = store.row(id) else { return true };
    // The fact outlives its hold until the preview's next converge: the hold decides.
    if !store.budget_sleep(&row.project_id).ok().flatten().is_some_and(|h| f.of(&h)) {
        return true;
    }
    let writes = writes(&row.project_id);
    if writes {
        let _ = woken(store, id, "opened by someone who can write the project");
    }
    writes
}

impl Engine {
    /// The project's hold, kept by the node that discovers it: begun when `budget_action` is
    /// `sleep` and the month's cost (`spent`) reaches `max_usd_month`, lifted when that's no
    /// longer so (the budget raised or removed, the rule back to `notify`, a new month). Each is
    /// one write, and only the write that made it says so: the project's owners and admins are
    /// mailed once a month, its repos hear `budget` with `lifted` once, and every preview is
    /// converged (its holder puts it to sleep, or says the hold is over).
    pub(super) async fn budget_hold(&self, project: &roll_workspace::Project, repos: &[String], s: &Settings, spent: f64, month: i64) -> anyhow::Result<()> {
        let want = s.budget_action == BudgetAction::Sleep && s.max_usd_month > 0.0 && spent >= s.max_usd_month;
        let mut held = self.store.budget_sleep(&project.id)?;
        if let Some(h) = held
            && !(want && h.month == month)
        {
            if self.store.lift_budget_sleep(&project.id, h.month)? {
                let why = if h.month != month {
                    "month"
                } else if s.budget_action != BudgetAction::Sleep {
                    "notify"
                } else {
                    "raised"
                };
                info!(project = %project.id, why, "previews: the spent budget holds its previews no longer");
                let alert = crate::ports::BudgetAlert {
                    project: project.id.clone(),
                    project_name: project.name.clone(),
                    percent: if s.max_usd_month > 0.0 { (spent / s.max_usd_month * 100.0).floor().clamp(0.0, 100.0) as u32 } else { 0 },
                    spent_usd_month: (spent * 100.0).round() / 100.0,
                    max_usd_month: s.max_usd_month,
                    action: s.budget_action,
                    lifted: Some(why.into()),
                };
                if let Err(e) = self.source.budget(repos, &alert).await {
                    warn!(project = %project.id, error = %e, "previews: saying a spent budget was lifted");
                }
                self.budget_converge_all(&project.id);
            }
            held = None;
        }
        if want && held.is_none() {
            if self.store.begin_budget_sleep(&project.id, month, s.max_usd_month)? {
                info!(project = %project.id, "previews: the month's budget is spent: its previews go to sleep (budget_action sleep)");
                self.budget_converge_all(&project.id);
            }
            held = self.store.budget_sleep(&project.id)?;
        }
        if let Some(h) = held
            && !h.told
        {
            self.budget_tell(project, &h, spent).await;
        }
        Ok(())
    }

    /// Every preview of `project` that runs anything converges: its holder reads the hold.
    fn budget_converge_all(&self, project: &str) {
        for r in self.store.rows(Some(project)).unwrap_or_default() {
            if r.desired == Desired::Active && !matches!(r.state, State::Queued | State::AwaitingApproval | State::Deleting) {
                let _ = self.store.update(&r.id, |row| row.next_at = 0);
            }
        }
    }

    /// The project's owners and admins, mailed that its previews went to sleep: once a month
    /// (recorded after: a crash mails them again, never not at all; a mail that fails isn't sent
    /// again, the `budget` event and the dashboard say it too).
    async fn budget_tell(&self, project: &roll_workspace::Project, h: &BudgetSleep, spent: f64) {
        if let Some(v) = self.visitors.get().cloned() {
            let subject = format!("{}: its previews are asleep, the month's budget is spent", project.name);
            let mut text = format!(
                "{}'s previews have cost ${spent:.2} this month, and its budget is ${:.2} (max_usd_month).\n\n\
                 Its rule for a spent budget is \"sleep\" (budget_action), so its running previews were put to sleep, and its flows, other browsers' runs and warm wait. \
                 Someone who can write the project can still wake a preview: by opening it signed in to roll, by pushing to its change, or with Wake in roll.\n\n\
                 Raising the budget in the project's preview rules lifts this at once; otherwise the new month does.",
                project.name, h.max_usd
            );
            if let Some(web) = self.cfg.web_url.as_deref().map(|w| w.trim_end_matches('/')).filter(|w| !w.is_empty()) {
                text.push_str(&format!("\n\n{web}/dashboard/projects/{}/previews", project.id));
            }
            let id = project.id.clone();
            let mailed = tokio::task::spawn_blocking(move || v.managers(&id).into_iter().filter(|user| matches!(v.mail(user, &id, &subject, &text, None), Ok(true))).count()).await.unwrap_or(0);
            info!(project = %project.id, mailed, "previews: its owners and admins were told its previews are asleep for the budget");
        }
        if let Err(e) = self.store.set_budget_sleep_told(&project.id, h.month) {
            warn!(project = %project.id, error = %e, "previews: recording that a spent budget was told");
        }
    }

    /// Whether `project`'s optional runs wait for its budget now (a hold is in force). Unknown is
    /// a no: a read that fails never stops a run.
    pub(super) fn budget_spent(&self, project: &str) -> bool {
        self.store.budget_sleep(project).ok().flatten().is_some()
    }

    /// Whether `id` is asleep for its project's budget: put to sleep by a hold, and not woken
    /// since by someone who can write the project.
    pub(crate) fn budget_asleep(&self, id: &str) -> Result<bool> {
        Ok(self.store.runtime_fact::<Slept>(id, SLEPT)?.is_some_and(|f| !f.woken))
    }

    /// One at a time a preview: the hold putting it to sleep, and a wake.
    pub(super) fn budget_turn(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.budget_turns.lock().entry(id.to_string()).or_default().clone()
    }

    /// The hold at `r`'s converge, on its holder. In force and not this preview's yet: it goes to
    /// sleep, once. In force and its own: a push since by someone who can (its head runs: a
    /// fork's only once a writer approved it) wakes it. Over: its activity says so, once. `true`
    /// while the project is held (its optional runs wait).
    pub(super) async fn budget_converge(&self, r: &Row) -> anyhow::Result<bool> {
        let slept: Option<Slept> = self.store.runtime_fact(&r.id, SLEPT)?;
        let Some(h) = self.store.budget_sleep(&r.project_id)? else {
            if slept.is_some() && self.store.set_runtime_fact::<Slept>(&r.id, SLEPT, None)? {
                self.store.log(&r.id, "the project's preview budget holds it no longer (raised, or a new month): a visit wakes it, and its flows, other browsers' runs and warm run again")?;
            }
            return Ok(false);
        };
        match slept {
            Some(f) if f.of(&h) => {
                let approved = r.trusted || (r.state != State::AwaitingApproval && self.store.ran_head(&r.id)?.as_deref() == Some(r.build()));
                if !f.woken && f.head != r.build() && approved {
                    self.budget_woken(&r.id, "a push woke it")?;
                }
            }
            _ => self.budget_sleeps(r, &h).await?,
        }
        Ok(true)
    }

    /// `r` goes to sleep for hold `h`: its services down, and kept down where a visit would wake
    /// them by itself (roll apps; roll's own runtime asks [`visit_starts`] at each start),
    /// then the fact that says so, last: a crash before it stops them again, and its activity
    /// says it once. A wake waits its turn, so none is undone by the sleep it raced.
    async fn budget_sleeps(&self, r: &Row, h: &BudgetSleep) -> anyhow::Result<()> {
        let turn = self.budget_turn(&r.id);
        let _turn = turn.lock().await;
        self.store.set_runtime_fact(&r.id, "held_down", Some(&true))?;
        for svc in self.store.services(&r.id)? {
            self.apps.sleep(&r.id, &svc.name).await;
            self.apps.hold_down(&r.id, &svc.name, true).await.map_err(|e| anyhow::anyhow!("keeping {} down while the budget is spent: {e:#}", svc.name))?;
            if svc.state == ServiceState::Running {
                self.store.set_service(&r.id, &svc.name, ServiceState::Sleeping, None, None)?;
            }
        }
        let slept = Slept { month: h.month, at: h.at, head: r.build().to_string(), woken: false };
        if self.store.set_runtime_fact(&r.id, SLEPT, Some(&slept))? {
            self.store.update(&r.id, |row| {
                row.asleep = true;
                if row.state == State::Ready {
                    row.state = State::Sleeping;
                }
            })?;
            self.store.log(
                &r.id,
                &format!(
                    "asleep: the project's previews have cost its budget for the month (${:.2}, budget_action sleep). Someone who can write the project wakes it (a visit signed in to roll, a push, a wake); its flows, other browsers' runs and warm wait until the budget is raised or the month ends",
                    h.max_usd
                ),
            )?;
        }
        Ok(())
    }

    /// Someone who can write the project woke `id` under its hold ([`woken`]).
    pub(super) fn budget_woken(&self, id: &str, how: &str) -> Result<()> {
        woken(&self.store, id, how)
    }

    /// Whether `user` (`usr_…`) can write `project`'s previews now: no while nothing says
    /// ([`Engine::visitors`] unset). It reads roll's accounts: call it off the async workers.
    pub fn may_write(&self, user: &str, project: &str) -> bool {
        self.visitors.get().is_some_and(|v| v.writes(user, project))
    }

    /// Whether `r`'s screenshots are to take at its head: not taken there yet, or taken and
    /// main's stories or flows are due again, or a run under a spent budget left the optional
    /// runs out and the budget holds no longer. While it holds, nothing replays flows again.
    pub(super) async fn shot_due(&self, r: &Row) -> bool {
        if self.store.screenshot_head(&r.id).ok().flatten().as_deref() != Some(r.build()) || self.stories_due(r).await || self.pages_due(r).await {
            return true;
        }
        if self.budget_spent(&r.project_id) {
            return false;
        }
        // A page someone said the change is about since its run at this head: once more, with it.
        self.flows_due(r).await || self.store.runtime_fact::<String>(&r.id, SKIPPED).ok().flatten().is_some() || self.store.runtime_fact::<String>(&r.id, PAGE_RETAKE).ok().flatten().is_some()
    }
}
