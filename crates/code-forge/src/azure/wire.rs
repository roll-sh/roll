//! Azure DevOps' records as it sends them (REST 7.1 and service hook payloads share the shapes),
//! read leniently, and turned into drafts. Every field is optional where Azure has been seen to
//! leave it out (a shallow project reference has no visibility, a new pull request no merge
//! commits yet).

use crate::draft::{ChangeDraft, ChangeState};
use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Project {
    pub id: Option<String>,
    pub name: Option<String>,
    pub visibility: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Repo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub project: Option<Project>,
    pub default_branch: Option<String>,
    pub remote_url: Option<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub is_disabled: bool,
}

impl Repo {
    pub fn project_name(&self) -> &str {
        self.project.as_ref().and_then(|p| p.name.as_deref()).unwrap_or_default()
    }

    /// A repository's visibility is its project's. A shallow reference that doesn't say (or says
    /// `unchanged`, as hook payloads do) counts as private: the side that never exposes anything.
    pub fn private(&self) -> bool {
        self.project.as_ref().and_then(|p| p.visibility.as_deref()) != Some("public")
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Identity {
    pub unique_name: Option<String>,
    pub display_name: Option<String>,
}

impl Identity {
    /// The sign-in name (`someone@contoso.com`); the display name only when there's none.
    pub fn login(&self) -> Option<String> {
        self.unique_name.clone().or_else(|| self.display_name.clone()).filter(|s| !s.is_empty())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CommitRef {
    #[serde(default)]
    pub commit_id: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Tag {
    #[serde(default)]
    pub name: String,
    pub active: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct ForkRef {
    pub repository: Option<Repo>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PullRequest {
    pub pull_request_id: u64,
    pub status: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub source_ref_name: String,
    #[serde(default)]
    pub target_ref_name: String,
    pub last_merge_source_commit: Option<CommitRef>,
    pub last_merge_target_commit: Option<CommitRef>,
    #[serde(default)]
    pub is_draft: bool,
    pub created_by: Option<Identity>,
    #[serde(default)]
    pub labels: Vec<Tag>,
    pub fork_source: Option<ForkRef>,
    pub repository: Option<Repo>,
    #[serde(default)]
    pub reviewers: Vec<Reviewer>,
}

/// A pull request's reviewer and their vote: 10 approved, 5 approved with suggestions, 0 none,
/// -5 waiting for the author, -10 rejected. A group (`isContainer`) votes for nobody.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Reviewer {
    pub unique_name: Option<String>,
    #[serde(default)]
    pub vote: i32,
    #[serde(default)]
    pub is_container: bool,
}

/// Azure's list answers: `{"count": n, "value": [...]}`.
#[derive(Debug, Deserialize)]
pub(crate) struct List<T> {
    #[serde(default = "Vec::new")]
    pub value: Vec<T>,
}

/// `refs/heads/main` → `main`; anything else as it is.
pub(crate) fn branch_name(r: &str) -> &str {
    r.strip_prefix("refs/heads/").unwrap_or(r)
}

/// The organization a repository URL names: `https://dev.azure.com/<org>/…`,
/// `https://<org>@dev.azure.com/<org>/…` or `https://<org>.visualstudio.com/…`.
pub(crate) fn organization_of(url: &url::Url) -> Option<String> {
    let host = url.host_str()?;
    if let Some(org) = host.strip_suffix(".visualstudio.com") {
        return org.split('.').next_back().filter(|s| !s.is_empty()).map(str::to_owned);
    }
    url.path_segments()?.find(|s| !s.is_empty()).map(str::to_owned)
}

/// Where people and git reach a repository, built from a base (the connection's, or a hook's
/// own repository URL cut back to its organization): `<base>/<project>/_git/<repo>`.
pub(crate) fn repo_url(base: &url::Url, project: &str, repo: &str) -> String {
    let mut u = base.clone();
    u.set_query(None);
    u.set_fragment(None);
    if let Ok(mut p) = u.path_segments_mut() {
        p.pop_if_empty().push(project).push("_git").push(repo);
    }
    u.to_string()
}

/// How a pull request maps, given where its repository lives (`web`: the repository's URL) and
/// how to name and reach a fork.
pub(crate) struct Place<'a> {
    pub web: Option<&'a str>,
    /// A fork's path (`organization/project/repository`) and clone URL, from its repository.
    pub fork: &'a dyn Fn(&Repo) -> (String, Option<String>),
}

pub(crate) fn change_draft(pr: &PullRequest, place: &Place<'_>) -> ChangeDraft {
    let state = match pr.status.as_deref() {
        Some("completed") => ChangeState::Merged,
        Some("abandoned") => ChangeState::Closed,
        _ => ChangeState::Open,
    };
    let (fork, head_clone_url) = match pr.fork_source.as_ref() {
        // A fork is outside code whatever Azure tells us about it: even with no repository in the
        // reference, it's still a fork.
        Some(f) => match f.repository.as_ref() {
            Some(r) => {
                let (path, clone) = (place.fork)(r);
                (Some(path), clone)
            }
            None => (Some(String::new()), None),
        },
        None => (None, None),
    };
    ChangeDraft {
        number: pr.pull_request_id,
        title: pr.title.clone(),
        body: pr.description.clone().unwrap_or_default(),
        head_ref: branch_name(&pr.source_ref_name).to_owned(),
        head_sha: pr.last_merge_source_commit.as_ref().map(|c| c.commit_id.clone()).unwrap_or_default(),
        base_ref: branch_name(&pr.target_ref_name).to_owned(),
        base_sha: pr.last_merge_target_commit.as_ref().map(|c| c.commit_id.clone()).unwrap_or_default(),
        state,
        draft: pr.is_draft,
        url: place.web.map(|w| format!("{w}/pullrequest/{}", pr.pull_request_id)),
        author: pr.created_by.as_ref().and_then(Identity::login),
        author_name: None,
        fork,
        outside: false,
        head_clone_url,
        labels: pr.labels.iter().filter(|l| l.active != Some(false) && !l.name.is_empty()).map(|l| l.name.clone()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn organizations_read_from_both_url_forms() {
        let u = |s: &str| url::Url::parse(s).unwrap();
        assert_eq!(organization_of(&u("https://acme@dev.azure.com/acme/Shop/_git/web")).as_deref(), Some("acme"));
        assert_eq!(organization_of(&u("https://acme.visualstudio.com/DefaultCollection/_git/web")).as_deref(), Some("acme"));
    }

    #[test]
    fn repository_urls_encode_their_names() {
        let base = url::Url::parse("https://dev.azure.com/acme").unwrap();
        assert_eq!(repo_url(&base, "My Shop", "web"), "https://dev.azure.com/acme/My%20Shop/_git/web");
    }
}
