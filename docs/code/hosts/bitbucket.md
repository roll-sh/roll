# Connecting Bitbucket

roll code connects to Bitbucket Cloud (bitbucket.org) through its REST API 2.0. roll keeps the
repository and lands changes itself; Bitbucket keeps a copy. The client is
`crates/code-forge/src/bitbucket/`.

## What a connection gives

- **History.** roll imports the repository over git and pushes the landed default branch back.
- **Pull requests become changes.** Open pull requests are read on connect, and every pull request
  updated since the last read after that. Their state (open, merged, declined), draft flag, branches,
  author and fork are read. roll can open a pull request from a branch it pushed, decline one it
  landed or closed, and comment on one and edit that comment.
- **Checks.** roll reports its checks as build statuses on the commit. Each check's name is the
  status key, so a later result replaces the earlier one. A merge check that requires passing builds
  also waits for roll's.
- **Webhooks.** roll registers one hook on the repository, so it hears about pushes and pull
  requests at once instead of polling.
- **Who is inside.** A pull request from a fork is outside code (`trusted: false`). A commenter
  counts as inside only when Bitbucket says they can write to the repository: their `@roll`
  commands run, and their approvals and requests for changes decide.
- **Reviews.** roll's reviews become inline comments, a comment with their text, and an approval
  or a request for changes; roll resolves and reopens its comments. Bitbucket's approvals, requests
  for changes, inline comments, replies and resolved comments come into roll.

## What it can't do

- **Issues.** Atlassian removed Bitbucket Cloud's issue tracker and wikis on 20 August 2026. The
  endpoints answer `410 Gone` (CHANGE-3071), and the content was deleted. A Bitbucket connection has
  no work items. Teams track issues in Jira, which roll doesn't read.
- **Pull request heads by ref.** Bitbucket keeps no ref for a pull request's head. roll fetches the
  source branch instead, from the fork's clone URL when the pull request comes from a fork. A fork
  that was deleted takes its head with it.
- **Full hashes in webhooks.** Bitbucket names a pull request's commits by 12-character hashes.
  When roll reads pull requests through the API, it looks up each head's full hash once (forks
  share the base repository's objects, so the base resolves them). A webhook delivery carries only
  the short hash, so roll reads the pull request again before it uses the head.
- **Visibility and default branch changes.** Bitbucket's `repo:updated` event only covers the
  name, description, website and language. roll notices other changes the next time it reads the
  repository.
- **Archived repositories.** Bitbucket Cloud doesn't have them.

## Which credential to create

App passwords no longer work. Atlassian stopped issuing them in September 2025 and turned the last
ones off in June and July 2026. Create one of the following instead.

### A repository, project or workspace access token (recommended)

Create it under the repository's (or project's, or workspace's) **Settings → Access tokens**. It
acts as a bot of its own, so it keeps working when the person who made it leaves. It reaches only
the repositories it was made for.

| permission           | why                                                                            |
| -------------------- | ------------------------------------------------------------------------------ |
| Repositories: Read   | read the repository; fetch over git; post build statuses                       |
| Repositories: Write  | push the landed default branch                                                  |
| Repositories: Admin  | optional: read branch restrictions, and whether a commenter can write          |
| Pull requests: Read  | read pull requests                                                             |
| Pull requests: Write | open, decline and comment on pull requests                                     |
| Webhooks             | register roll's hook                                                           |

Git uses the username `x-token-auth` with this token. roll sends the token as
`Authorization: Bearer`. Bitbucket doesn't report a bot's rights, so roll shows "can push" as
unknown until a push succeeds.

### A person's API token

Create it at **Atlassian account settings → Security → Create and manage API tokens → Create API
token with scopes**, choose Bitbucket as the app, and set an expiry. An API token acts as the
person and stops working when they lose access. It suits a person connecting their own
repositories.

| scope                         | why                                                              |
| ----------------------------- | ---------------------------------------------------------------- |
| `read:repository:bitbucket`   | read the repository and its permissions; fetch; build statuses   |
| `write:repository:bitbucket`  | push the landed default branch                                   |
| `read:pullrequest:bitbucket`  | read pull requests                                               |
| `write:pullrequest:bitbucket` | open, decline and comment on pull requests                       |
| `read:webhook:bitbucket`      | find roll's hook again                                           |
| `write:webhook:bitbucket`     | register and update roll's hook                                  |
| `delete:webhook:bitbucket`    | remove roll's hook when the repository is disconnected           |
| `admin:repository:bitbucket`  | optional: read branch restrictions, and whether a commenter can write |

A higher scope doesn't include a lower one: request each one. Git uses the static username
`x-bitbucket-api-token-auth` with an API token. Over the API, roll sends Basic auth with the
Atlassian account's email when one is given, and `Authorization: Bearer` otherwise (Bitbucket has
taken both since August 2026).

Either way, a connection also names its workspace: the repository picker lists that workspace's
repositories, newest first. With an API token it lists only the ones the person was given access
to.

## What roll registers on the repository

One webhook, described as `roll`, pointing at roll's URL for the connection. It's signed with a
secret only roll knows: Bitbucket sends `X-Hub-Signature: sha256=<HMAC-SHA256 of the body>`, and
roll refuses a delivery whose signature doesn't match. Connecting again updates the same hook
rather than adding a second.

| event                         | what roll does                                               |
| ----------------------------- | ------------------------------------------------------------ |
| `repo:push`                   | one push per branch or tag the delivery moved                |
| `pullrequest:created`         | a new change                                                 |
| `pullrequest:updated`         | the change's title, description, branches or head            |
| `pullrequest:fulfilled`       | merged on Bitbucket                                          |
| `pullrequest:rejected`        | declined on Bitbucket                                        |
| `pullrequest:comment_created` | `@roll` commands, inline comments and replies                |
| `pullrequest:comment_resolved`, `pullrequest:comment_reopened` | a thread resolved or reopened |
| `pullrequest:approved`, `pullrequest:unapproved` | a person's approval, given or taken back |
| `pullrequest:changes_request_created`, `pullrequest:changes_request_removed` | a person's request for changes |
| `repo:updated`                | a rename: roll follows the new path                          |
| `repo:transfer`               | moved to another workspace: roll follows the new path        |
| `repo:deleted`                | Bitbucket deleted the repository (up to 30 days after it was removed) |

roll ignores other events. `X-Request-UUID` is the delivery's id; Bitbucket retries a failed
delivery twice with the same id, so roll handles each id once.

roll keeps the repository's id (its `{uuid}`) as well as its path. It can find the repository by
that id after a rename or a transfer.

## Bitbucket Data Center

The self-hosted product has a different API (REST 1.0 under `/rest/api/latest`, projects and
repository slugs instead of workspaces, HTTP access tokens, and its own webhook payloads). It keeps
a pull request's head at `refs/pull-requests/<id>/from`. Supporting it would take a second client
beside this one, sharing the drafts, and its own webhook parser. roll doesn't support it yet.
