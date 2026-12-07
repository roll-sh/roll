# Connecting Azure DevOps (Azure Repos)

roll connects to an Azure DevOps Services organization the same way it connects to GitHub: the
repository's history is imported into roll, its pull requests become changes, roll's checks show
on its commits and pull requests, and the landed head is pushed back. The client is
`crates/code-forge/src/azure/`, speaking REST 7.1.

## What a connection gives

- **Repositories.** Every Git repository the credential can see across the organization's
  projects, for the picker. A repository keeps its Azure id (a GUID), so a rename doesn't lose
  it. Its visibility is its project's (Azure has no per-repository visibility); a disabled
  repository shows as archived; its default branch is read without `refs/heads/`.
- **Pull requests become changes**: active, abandoned and completed ones, drafts included, with
  their source and target branches and commits (`lastMergeSourceCommit`,
  `lastMergeTargetCommit`), author and labels. roll fetches a pull request's head from its source
  branch: Azure keeps only the would-be merge at `refs/pull/<id>/merge`.
- **Pull requests from forks** are recognised (`forkSource`) and are outside code, so roll never
  runs their checks or previews until a writer approves the head.
- **Comments.** roll comments on a pull request as a new thread holding one comment, and can
  edit that comment later. Comment events from Azure arrive with their thread.
- **Reviews.** roll's reviews become active threads on the files' lines, a comment with their
  text, and the credentials' vote (approved, or waiting for the author); roll marks its threads
  fixed or active as they're resolved in roll, and replies in them come back into roll. Azure's
  votes are read into roll, but never decide (below). A comment event doesn't carry its thread's
  file and lines, so a thread someone starts on Azure stays in Azure.
- **Opening and closing.** roll can open a pull request from a branch it pushed (an agent's
  fallback) and abandons one that roll landed or that was closed in roll.
- **Checks.** Each of roll's checks is a status with genre `roll` (shown as `roll/<check>`): on
  the commit, and on every active pull request whose head is that commit, against the iteration
  that pushed it, so a branch policy can require it.
- **Branch protection.** A branch counts as protected when a required branch policy applies to
  it (Azure then takes changes only through pull requests). Push policies that name no branch
  (file size, path length) don't count.

## What it can't do

- **Who can push is unknown.** Azure's permissions are access control lists on security
  namespaces, and Azure DevOps only evaluates them for the caller, not for someone else. So roll
  treats every pull request author and commenter on Azure as outside the repository: `@roll`
  commands from Azure comments don't run, and votes made on Azure never count towards a change's
  approvals. Review and command in roll for an Azure-connected repo.
- **Issues aren't connected.** Azure Boards work items belong to a project, not a repository, and
  every project chooses its own work item types and states. Connecting them soundly needs a
  choice roll doesn't have yet: which work items belong to which repository (an area path or a
  query per connection), a map from each type's states to open, done and not planned (Azure's
  state categories: Proposed, In Progress and Resolved are open, Completed is done, Removed is not
  planned), and comments through the work item comments API, which is still a preview in 7.1.
  Until then, issues stay in Azure Boards.
- **A push's commits aren't per ref.** A single `git push` can move several branches; Azure
  sends one event for all of them, and roll reads one push per ref from it. Azure lists the
  pushed commits without saying which ref each went to, so with several refs each one carries only
  its new tip, and roll's fetch reads the rest.
- **Pull request listings are by date, not by update.** Azure filters pull requests by creation
  or closing time only. When catching up, roll reads every active pull request plus those closed
  since it last looked; webhooks carry the changes in between.
- **Long text is cut.** Azure keeps a pull request's description to 4,000 characters and its
  title to 400. Longer ones roll opens end in `…`.

## Which credential to create

Microsoft is moving people off personal access tokens. Creating global PATs (ones for "All
accessible organizations") was blocked in March 2026 and existing ones stop working in early
2027. Tokens scoped to one organization keep working. So, today:

- **Organizations connected to Microsoft Entra ID: a service principal or managed identity.**
  Register an app in Microsoft Entra (or use a managed identity), add its service principal to
  the organization under **Organization settings → Users** with the **Basic** access level
  (Stakeholder can't use Azure Repos), and add it to each project roll connects, in the
  **Contributors** group. To let roll register its service hooks, also give it **Edit
  subscriptions** on the project's service hooks (Project Administrators have it). Its tokens are
  minted for the Azure DevOps resource `499b84ac-1321-427f-aa17-267ca6975798` and last about an
  hour; roll requests a new one as it needs. With a service principal, permissions come from its
  groups in Azure DevOps, not from scopes.
- **Otherwise (Microsoft account organizations, or no Entra app possible): a personal access
  token scoped to the one organization**, with the shortest lifetime you can manage and these
  scopes:

| scope | why |
| --- | --- |
| Code: Read & write | list and read repositories and branch policies; import history and push the landed head over git; read, open and abandon pull requests and comment on them; register service hooks for repository events |
| Code: Status | report roll's checks as commit and pull request statuses |

The person who makes the token needs **Edit subscriptions** on each connected project's service
hooks for roll to register its webhooks.

Git over HTTPS uses the same credential: roll sends it as the password of HTTP Basic (a PAT with
any username, as Azure documents; an Entra token the way Git Credential Manager sends one).

### Replacing the credential

roll knows the credential's account by two things from the organization's connection data: its
unique name (`someone@contoso.com`), which is how comments and votes name their authors and so how
roll recognises its own, and the identity's id. A new token replaces the connection's only when it
is the same identity, by id: a tenant's admin can rename an account and give its old unique name to
someone else, so the name alone isn't proof. A new PAT of the same person, or a new secret of the
same service principal, is the same identity. A connection made before roll kept the id learns it
on its next look at Azure; see [hosts.md](../hosts.md), "Connections".

## What roll registers

Azure DevOps has service hooks rather than webhooks: one subscription per event. On each
connected repository roll makes these, with the **Web Hooks** consumer (`webHooks`,
`httpRequest`), filtered to that repository and pinned to a resource version so the payload's
shape doesn't change under it:

| event | resource version | read as |
| --- | --- | --- |
| `git.push` (code pushed) | 2.0 | a push: the ref, before and after, commits, pusher |
| `git.pullrequest.created` | 2.0 | the change as it is now |
| `git.pullrequest.updated` | 2.0 | the change as it is now (pushes, status, votes) |
| `git.pullrequest.merged` (merge attempted) | 1.0-preview.1 | the change as it is now |
| `ms.vss-code.git-pullrequest-comment-event` | 2.0 | a comment, with its thread (system comments are skipped) |
| `git.repo.renamed` | 1.0-preview.1 | the repository's new path |
| `git.repo.deleted` | 1.0-preview.1 | the repository is gone |

Each delivers to roll's URL for the connection with HTTP Basic credentials: username `roll`, and
a secret roll generates as the password. Azure doesn't sign deliveries; it keeps a subscription's
password hidden from people who can read the subscription (a custom header would be readable),
so the credentials are the check. roll compares them in constant time, and reads only a delivery
that matches. A delivery's `id` is the same on every retry, and roll ignores one it has seen.

roll keeps the subscriptions' ids (joined with `,`) as the hook's id. Connecting the repository
again finds the same subscriptions by event, repository and URL and updates them (a new secret,
for instance) instead of adding more. Disconnecting deletes them. They show under **Project
settings → Service hooks**, made by whoever owns the credential.
