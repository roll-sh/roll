//! roll → GitHub: the default branch, pushed as one fast-forward that carries every landing
//! since the last push, by the hosts' mirror loop ([`crate::hosts::mirror`]) with the App's
//! installation credentials.

use super::{Hub, link_of, update_link};
use crate::Code;
use crate::hosts::MirrorView;
use crate::hosts::ingest::Endpoint;
use crate::hosts::mirror::{PushError, Target, push, start_in};
use crate::model::RepoRow;
use code_forge::{HostKind, MirrorConfig};
use code_git::Credentials;
use std::sync::Arc;

pub(crate) use crate::hosts::mirror::Cmd;

/// The App's side of a GitHub-connected repo.
struct GitHubTarget(Arc<Hub>);

#[async_trait::async_trait]
impl Target for GitHubTarget {
    fn kind(&self) -> HostKind {
        HostKind::GitHub
    }

    fn config(&self) -> MirrorConfig {
        self.0.opts.mirror.clone()
    }

    fn git(&self) -> code_git::Client {
        self.0.git.clone()
    }

    fn remote_head(&self, r: &RepoRow) -> Option<Option<String>> {
        link_of(r).map(|l| l.remote_head)
    }

    async fn endpoint(&self, code: &Code, repo: &str) -> Result<Endpoint, String> {
        endpoint(code, &self.0, repo).await
    }

    fn update(&self, code: &Code, repo: &str, f: &mut (dyn FnMut(&mut MirrorView, &mut Option<String>, bool) + Send)) {
        let _ = update_link(code, repo, |l| {
            let connected = l.connected;
            f(&mut l.mirror, &mut l.remote_head, connected)
        });
    }
}

async fn endpoint(code: &Code, hub: &Hub, repo: &str) -> Result<Endpoint, String> {
    let r = code.repo_by_id(repo).map_err(|e| e.to_string())?;
    let link = link_of(&r).ok_or("not connected")?;
    if !link.connected {
        return Err("the GitHub App lost access".into());
    }
    let creds = hub.client.git_credentials(link.installation_id, &link.owner, &link.repo).await.map_err(|e| e.to_string())?;
    Ok(Endpoint { url: creds.url, creds: Some(Credentials { username: creds.username, password: creds.password, vouched: false }) })
}

/// Start the repo's mirror if it isn't running (on the repo's owner only).
pub(crate) fn start(code: &Arc<Code>, repo_id: &str) {
    let Some(hub) = code.github_hub().cloned() else { return };
    start_in(code, Arc::new(GitHubTarget(hub.clone())), &hub.mirrors, repo_id);
}

pub(crate) fn observed(code: &Code, repo_id: &str, sha: Option<String>) {
    if let Some(hub) = code.github_hub()
        && let Some(tx) = hub.mirrors.lock().get(repo_id)
    {
        let _ = tx.send(Cmd::Observed(sha));
    }
}

/// Push commit `to` as branch `branch` of a connected repo's GitHub side (a change opened as a
/// pull request: `chatops::github`'s `github.pr`), over whatever the branch is there now.
/// `Err((transient, why))`.
///
/// This can replace someone's commits: a change made from a branch pushed to GitHub keeps that
/// branch's name, so a commit pushed there that roll hasn't brought in yet is replaced by the
/// change's head. It's never the default branch, roll's (the caller's) or the one GitHub's HEAD
/// names, and a change that has its pull request already never gets here.
pub(crate) async fn push_branch(code: &Code, repo: &str, branch: &str, to: &str) -> Result<(), (bool, String)> {
    let hub = code.github_hub().ok_or((false, "the GitHub App isn't configured".to_string()))?;
    let name = format!("refs/heads/{branch}");
    let ep = endpoint(code, hub, repo).await.map_err(|e| (true, e))?;
    let there = hub.git.ls_refs(&ep.url, ep.creds.as_ref()).await.map_err(|e| (true, e.to_string()))?;
    if there.head.as_deref() == Some(name.as_str()) {
        return Err((false, format!("{branch} is the default branch on GitHub: nothing is pushed over it")));
    }
    match push(code, &hub.git, &ep, repo, &name, None, to).await {
        Ok(()) => Ok(()),
        // The branch is there already: again over where it is.
        Err(PushError::Rejected(Some(remote))) if remote == to => Ok(()),
        Err(PushError::Rejected(Some(remote))) => match push(code, &hub.git, &ep, repo, &name, Some(&remote), to).await {
            Ok(()) => Ok(()),
            Err(PushError::Rejected(_)) => Err((false, format!("GitHub refused the push to {branch}"))),
            Err(PushError::Transient(e)) => Err((true, e)),
        },
        Err(PushError::Rejected(None)) => Err((false, format!("GitHub refused the push to {branch}"))),
        Err(PushError::Transient(e)) => Err((true, e)),
    }
}
