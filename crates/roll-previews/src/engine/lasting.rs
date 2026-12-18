//! Lasting access for trusted previews (docs/previews.md, "Secrets"; docs/secrets.md, "Approved
//! reveals"): with `secrets.allow_production` on, a trusted preview resolves its secrets as
//! trusted, reading the base and the rules' references in protected environments too. Where one of
//! those asks for approved reveals, that's lasting access: the rule needs a lasting approval for
//! exactly it, recorded in roll secrets when the rules are saved, and a preview reads by it only
//! while roll secrets still has it: asked here at every start and converge, and by roll secrets
//! itself at every read of the preview's environment (a wake from roll apps' kept template
//! converges nothing first).

use super::*;
use crate::ports::{Asker, Reads};
use crate::settings::trusted_reads;

/// The runtime fact a preview keeps why it resolves as untrusted under rules that ask for trust,
/// so its activity says it once.
const LASTING: &str = "lasting";

impl Engine {
    /// `who` saving the rules from `old` to `new`: what trusted previews read now and not before is
    /// asked of roll secrets (their reveal there, and a lasting approval where it's asked), used
    /// and recorded there before the rules are saved; what they read before too is asked nothing
    /// (the form sends every rule back). Answers the lasting definitions those still wait on.
    pub(crate) fn keep_lasting(&self, who: &Asker<'_>, project: &str, old: &Settings, new: &Settings) -> Result<Vec<serde_json::Value>> {
        let Some(reveal) = self.reveal.get() else { return Ok(Vec::new()) };
        let place = |reference: &str| reveal.place(reference).ok();
        let (before, now) = (trusted_reads(old, place), trusted_reads(new, place));
        if before.is_empty() && now.is_empty() {
            return Ok(Vec::new());
        }
        let (kept, asked): (Vec<Reads>, Vec<Reads>) = now.into_iter().partition(|r| before.contains(r));
        reveal.keep_lasting(who, project, &asked, &kept)
    }

    /// Whether `r` resolves its secrets as trusted: a trusted change, in a project whose rules
    /// allow production, whose every read of an environment that asks for approved reveals still
    /// has its lasting approval in roll secrets (asked now, never cached). One that doesn't
    /// resolves as untrusted, said once in its activity.
    pub(crate) async fn secrets_trusted(&self, r: &Row, s: &Settings) -> anyhow::Result<bool> {
        if !(s.secrets.allow_production && r.trusted) {
            return Ok(false);
        }
        let unheld = match self.reveal.get().cloned() {
            Some(reveal) => {
                let reads = trusted_reads(s, |reference| reveal.place(reference).ok());
                // Its own variables' references (`set_vars_as` refuses one into an environment
                // that asks; one stored before, or before the environment asked, is here).
                let own: Vec<(String, String)> = self.store.vars(&r.id)?.into_iter().filter(|(_, v)| crate::settings::is_reference(v)).collect();
                let (project, base) = (r.project_id.clone(), s.secrets.base.clone());
                tokio::task::spawn_blocking(move || {
                    let mut why = reveal.unheld(&project, &reads)?;
                    for (k, v) in own {
                        let Ok((env, _)) = reveal.place(&v) else { continue };
                        if env != base && reveal.asks_approval(&project, &env)? {
                            why.push(format!("its own variable {k} names {env}'s keys, and {env} asks for approved reveals: put it in the project's rules instead"));
                        }
                    }
                    Ok::<_, String>(why)
                })
                .await?
                .map_err(|e| anyhow::anyhow!("reading the rules' lasting approvals in roll secrets: {e}"))?
            }
            // No roll secrets here: nothing resolves.
            None => Vec::new(),
        };
        let why = (!unheld.is_empty()).then(|| {
            format!("its secrets resolve as untrusted, as a fork's would: {}. A writer saves the rules again once a lasting approval for it is approved", unheld.join("; "))
        });
        if self.store.set_runtime_fact(&r.id, LASTING, why.as_ref())?
            && let Some(why) = &why
        {
            self.store.log(&r.id, why)?;
        }
        Ok(why.is_none())
    }
}
