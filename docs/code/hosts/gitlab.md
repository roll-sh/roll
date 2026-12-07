# Connecting GitLab

## GitLab

roll connects to gitlab.com and to self-managed GitLab through GitLab's REST API (v4) with a
token you give it. A connected project keeps living on GitLab too: roll imports its history
byte-exactly, reads its merge requests as changes and its issues as work items, and pushes the
landed default branch back.

What a connection does:

- **Repositories**: the picker lists the projects the token is a member of (directly or through
  a group), with search. roll keeps each project's numeric id, so a rename or a move to another
  group doesn't break the connection.
- **Merge requests** become changes: title, description, branches, head commit, labels, author,
  and whether it's a draft, closed or merged. A merge request from a fork is marked as outside
  code. roll fetches a merge request's head from `refs/merge-requests/<iid>/head`, so it needs
  no access to the fork. roll can open a merge request from a branch it pushed (as a draft:
  a `Draft:` title), and closes one without merging it once roll has landed it.
- **Issues** become work items, with their labels and state, and roll closes or reopens them.
  Issues closed as a duplicate count as "not planned".
- **Comments** (notes) on issues and merge requests come in, and roll posts and edits its own.
  `@roll` in a merge request's conversation runs for a Developer or above.
- **Reviews**: roll's reviews become diff discussions on the merge request (positioned on GitLab's
  current diff), a note with their text, and an approval of the head; roll resolves and reopens
  its discussions. Approvals and diff notes from GitLab become reviews and threads in roll. GitLab's
  REST API has no request for changes, so roll's says so in its note, and resolving a discussion
  on GitLab sends no event, so roll doesn't see it.
- **Checks**: each of roll's checks shows on the commit as an external status named after the
  check (`roll/test`), in GitLab's pipeline view.
- **Pushes** to GitLab reach roll at once through a project webhook.

What GitLab doesn't tell roll, and what roll does instead:

- A project hook isn't told when the project is renamed, moved, deleted or made public or
  private. roll reads the project by its id when it syncs.
- GitLab's payloads don't say what an issue's or comment's author may do in the project. roll
  asks GitLab for that person's membership before it trusts them: only a Developer or above
  counts as inside.
- GitLab has no "not planned" for closing an issue and no "error" for a status: roll closes the
  issue, and reports an errored check as failed with the reason in its description.
- Confidential issues and their comments stay on GitLab: roll's hook doesn't ask for them and
  roll's sync skips them, because roll can't know who on GitLab may read them.
- Tags, pipelines, wiki pages and comments on commits or snippets aren't read.

### The token

Use a **project access token** for one project, or a **group access token** for every project
in a group. They belong to a bot user rather than a person, so the connection doesn't break when
someone leaves. On gitlab.com they need a Premium or Ultimate plan; on the Free plan, create a
**personal access token** on an account made for roll. An OAuth token from an OAuth application
on the instance works too.

| setting | value        | why |
| ------- | ------------ | --- |
| Role    | Maintainer   | adding the project's webhook needs Maintainer. Developer is enough for everything else, but then roll registers no hook and can only poll. |
| Scope   | `api`        | read and write merge requests, issues, comments, approvals, commit statuses and the webhook, and read who the token is (`/user`). It also lets git fetch and push over HTTPS. |
| Expiry  | your policy  | access tokens expire. When it does, the connection shows as disconnected until you give roll a new token. |

`read_api` with `read_repository` is enough to import and keep a read-only copy, with no
comments, statuses, hook or mirror.

roll pushes the landed default branch back to GitLab. If the default branch is protected (it is
by default), allow the token's role to push to it: Settings → Repository → Protected branches,
*Allowed to push and merge*. Allow force pushes only if you want roll to be able to rewrite it.

git uses the token over HTTPS with the username `oauth2`. roll stores the token sealed with
`ROLL_SECRET_KEY` and never shows it again.

When a project or group access token expires or leaks, **rotate** it (the project's or group's
*Settings → Access tokens*, *Rotate*, or the rotate API) and give roll the rotated token
(*Replace token* on the connection, `roll code hosts token`). Rotating keeps the token's bot user,
so roll still recognises its own comments and approvals. A newly created access token has a new bot
user of its own, which roll refuses as the connection's token: it can't tell the old bot's comments
and approvals from a person's any more, and couldn't take the old bot's approvals back. Add a new
token like that as a new connection, and reconnect the repositories through it.

### Self-managed GitLab

- Give roll the address you open GitLab at, including a relative URL root
  (`https://example.com/gitlab`). roll adds `/api/v4` itself.
- roll calls GitLab only on public addresses and doesn't follow redirects, so give the final
  `https://` address. GitLab must be able to reach roll's webhook URL.
- From GitLab 19.0 roll also has GitLab sign every webhook delivery (see below); older
  versions send the secret token alone.

### What roll registers on the project

One project webhook named `roll`, pointing at the connection's URL on roll. Connecting again
finds it by its URL and updates it rather than adding a second one; disconnecting deletes it.

- Triggers: **Push events** (all branches), **Merge request events**, **Work item events**
  (issues) and **Comments**. Nothing else, not even confidential ones.
- SSL verification on.
- A **secret token**, which GitLab sends back in `X-Gitlab-Token`, and from GitLab 19.0 a
  **signing token** derived from the same secret, which GitLab uses to sign each delivery
  (`webhook-signature`). roll refuses a delivery without the right token, and one whose
  signature is present but wrong.
- roll de-duplicates deliveries by `webhook-id` (GitLab 19.0), `Idempotency-Key` (17.4) or
  `X-Gitlab-Event-UUID`, so GitLab's retries and **Resend Request** are safe.
