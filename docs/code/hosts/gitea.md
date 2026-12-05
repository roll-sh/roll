# Connecting Gitea, Forgejo or Codeberg

Gitea and Forgejo (Forgejo began as a fork of Gitea, and Codeberg runs Forgejo) share one REST
API, so roll connects to all three the same way: you give roll the instance's address and an
access token. The address can be `https://codeberg.org` or a self-hosted instance, including one
served under a sub-path such as `https://example.com/git`. roll speaks to the API under
`<address>/api/v1`. The client is `code_forge::gitea` (`crates/code-forge/src/gitea/`).

## What a connection gives

- **The repository's history.** roll imports it over HTTPS with the token and mirrors what lands
  back to the default branch.
- **Pull requests become changes.** That covers same-repository branches and forks, opened,
  updated, closed, merged and reviewed. roll fetches a pull request's head from
  `refs/pull/<n>/head` on the repository, and from the fork's clone URL for a fork. A title that
  starts with `WIP:` or `[WIP]` is a draft. roll can open a pull request from a branch it pushed,
  comment on one, and close one it landed. Closing a pull request that is already merged or
  closed is not an error.
- **Issues become work items**, with their labels, state and author. roll comments on issues,
  closes them and reopens them. These hosts have no "closed as not planned", so a work item roll
  closes as not planned is simply closed.
- **roll's checks show as commit statuses**, one per check under its `context` (`roll/test`).
- **A picker.** It lists the repositories the token's account owns, collaborates on, or reaches
  through its organizations' teams, and searches them by name.
- **Webhooks**, so roll hears about changes as they happen (see "What roll registers").

## What it can't do

- **Visibility and default-branch changes aren't sent as events.** Neither product sends one, so
  roll notices them the next time it reads the repository. Gitea sends an event when a
  repository is renamed; Forgejo doesn't. roll still follows a rename on its own: the old path
  answers with a redirect, roll follows it once within the instance's API, and the repository
  comes back under its new path. A repository moved to another owner is found again by its id.
- **The repository's own hook never reports its deletion.** The host deletes the hook together
  with the repository, so roll learns of it when the repository answers 404.
- **The record doesn't say whether an issue's or comment's author can push.** roll asks
  separately, through the collaborator permission API. Until it does, the author counts as
  outside.
- **Forced pushes aren't flagged.** roll can tell from the push's `before` and `after` over git.
- **Updated issues aren't ordered on Gitea.** Gitea ignores `sort` on the issues list and
  returns issues newest-created first, while Forgejo returns them oldest-update first. roll
  therefore reads every page of an incremental sync before it moves its cursor.
- **Pull requests can't be listed by update time.** roll finds the pull requests updated since
  its last sync through the issues list, then reads each one.
- **No webhook for a dismissed review.** roll reads each person's verdict from the pull request's
  reviews at the pull request's next event and at each reconcile, so a dismissed approval stops
  deciding in roll within a reconcile at most. It reads every page at the instance's own page size
  (`max_response_items` from `GET /api/v1/settings/api`, at most 50; `[api] MAX_RESPONSE_ITEMS`
  caps any larger `limit`), as many pages as `X-Total-Count` says, last page first. Other people
  can change the list while roll reads it (on Forgejo a pending review that's submitted appears
  among older ones, since it keeps its creation time), so a read counts only if it shows no sign
  that the list moved: no review read twice, none changed since just before the read began (its
  `updated_at`), the count the same after the last page, and no page longer than the page size.
  Anything else, including a page that couldn't be read, is a read that isn't whole. A pull
  request whose reviews keep changing reads that way until it's quiet for the few seconds a read
  takes, and is read again with backoff.
- **What a maintainer sees when the reviews can't be read whole.** The pull request's approvals
  from Gitea stop counting in roll (unknown counts as not approved), while the change requests
  roll last read keep counting, and the change shows a `host_verdict` notice that says why. The
  next whole read puts the approvals back and takes the notice away. A pull request with more
  reviews than roll reads (more than 40 pages; anyone who can read the repository can add them)
  stays that way: it's read again at its next review and at each reconcile, not retried in a loop.
  Approving in roll counts either way. Taking roll's own approval back can't be done there
  either, and is shown until it's done.
- **No resolving conversations over the API.** roll's line comments are reviews holding one comment
  each (a reply is another on the same lines, which the host shows as the same conversation), but
  resolving one is only in the web UI, so a thread resolved in roll stays open here. The hook's
  review deliveries don't carry their comments' lines, so line comments made here aren't read
  into roll; approvals and requests for changes are.
- **AGit-flow pull requests count as outside code.** People who can only read a repository can
  still propose a change with `git push origin HEAD:refs/for/main/<topic>`. Its head lives in the
  base repository with no branch of its own. roll treats it like a fork: it never runs the code
  on its own.

## The token

Create the token as an account that **administers the repository**: the repository's owner, an
organization owner, or a team member with admin access to it. Managing webhooks needs admin
access. So does asking whether *another* person can push: an account without admin access can
ask only about itself, and the host answers 403. So does taking roll's approval back: the host has
no withdrawing a review, only a dismissal, which needs admin access; without it roll's approval
of an older head stays on the pull request, and the change and the repo's link say so until it's
taken back.

On Gitea or Forgejo, go to **Settings → Applications → Generate New Token** (on Codeberg,
<https://codeberg.org/user/settings/applications>). Choose these scopes:

| scope              | why                                                                                                 |
| ------------------ | --------------------------------------------------------------------------------------------------- |
| `write:repository` | read the repository and its branches, fetch and push over git, pull requests, commit statuses, the webhook, collaborators' permissions |
| `write:issue`      | read issues, comment on issues and pull requests (pull request comments go through the issues API), close and reopen issues |
| `read:user`        | the picker: the token's own repositories, and a search limited to them rather than the whole instance |

Without `read:user`, everything except the picker works.

The token is used two ways:

- **API calls** send it as `Authorization: token <token>`. Both products also accept `Bearer`;
  roll uses `token` because every version accepts it.
- **git over HTTPS** sends it as the Basic-auth password. Both products ignore the user name when
  the password is a token.

roll keeps the token sealed. It never appears in a log line or an error, even when the host
quotes it back: Forgejo's 401 messages do.

## What roll registers

roll makes one webhook on the repository and keeps it. Connecting again finds roll's hook by its
URL and updates that hook rather than adding a second one. Disconnecting removes it.

- **Type `gitea`.** Forgejo accepts it and adds its own `X-Forgejo-*` headers either way.
- **Content type JSON, all branches (`*`), active.**
- **A secret.** Both products sign the body with it (HMAC-SHA256). They send the digest as
  `X-Gitea-Signature` (bare hex, both products), `X-Forgejo-Signature` (Forgejo) and
  `X-Hub-Signature-256` (`sha256=<hex>`, both). roll compares in constant time, and every one of
  these headers that is present must match. roll refuses a delivery with none of them, or with
  empty ones (a hook without a secret sends empty ones).
- **Events:**

  | event                                                                   | what roll does                                                          |
  | ----------------------------------------------------------------------- | ----------------------------------------------------------------------- |
  | `push`                                                                  | new commits, created branches and tags                                  |
  | `delete`                                                                | a deleted branch or tag (no `push` is sent for one)                     |
  | `pull_request`, `pull_request_sync`, `pull_request_label`               | the pull request's state now                                            |
  | `pull_request_review_approved`, `_rejected`, `_comment`                 | the pull request's state now                                            |
  | `issues`, `issue_label`                                                 | the issue's state now                                                   |
  | `issue_comment`, `pull_request_comment`                                 | a comment on an issue or a pull request (`@roll` commands)              |
  | `repository`                                                            | Gitea's rename and deletion                                             |

  Everything else that arrives is recorded as ignored.

Each delivery carries its id in `X-Gitea-Delivery` (and the same UUID in `X-Forgejo-Delivery`).
roll uses it to drop repeats: a retry, or a redelivery from the hook's settings page, keeps the
same id.

When you update the hook, send its whole event list, not only the fields that changed. The API
resets a hook updated without `events` to push events only, and clears its branch filter.

## Versions

roll was checked end to end against Gitea 28.4.0 and Forgejo 17.0.2, the version Codeberg runs.
On each, roll created a repository, a webhook, issues, pull requests, comments and statuses,
then read them back and verified and parsed the deliveries. Older versions use the same calls and
fall back where a field is missing (a missing `draft` is read from the title), but they weren't
tested.
