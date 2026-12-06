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
- **How the reviews are read.** A verdict from Gitea or Forgejo decides as one from GitLab does:
  a writer's approval counts toward `required_approvals` and their request for changes blocks.
  roll takes it from the pull request's list of reviews, read whole twice in a row. Each read is
  the count (`X-Total-Count`), every page at the instance's own page size (`max_response_items`
  from `GET /api/v1/settings/api`, at most 50; `[api] MAX_RESPONSE_ITEMS` caps any larger
  `limit`) from the last to the first, then the count again. One read is refused when the count
  is missing or changed, a page is longer than the page size, or a review is read twice; more
  than 40 pages is too many to read. The two reads are accepted only when they agree on every
  review's id, author (the account's id and login), state, dismissal, staleness, commit and
  `updated_at`. No clock is compared. A person is their account's id: a rename doesn't make two
  people of one, and the name roll shows is the one the read gave.
- **What two agreeing reads prove.** The list can change while roll reads it, and one read can
  miss a review and still pass: on Forgejo a pending review that's submitted keeps its place by
  creation, so it appears mid-list and can push a review not yet read into a page already read,
  while a deletion elsewhere keeps the count the same. But the part of the list not yet read
  always holds the same number of rows, and a row coming into it from pages already read is read
  twice (refused); so every review a read misses was replaced by one that became visible during
  that read, and the read returned it. A review that wasn't visible when the second read began
  wasn't visible at any point of the first (a review never goes back to pending, and ids are never
  used again), so two reads that agree missed nothing that was there throughout. This assumes the
  host's `created_unix` only increases: a clock stepping back could put a new pending review
  mid-list on Gitea, where it's counted but not shown. The argument, against each thing in Gitea
  and Forgejo that writes reviews, is in the doc comment of `Client::all_reviews`
  (`crates/code-forge/src/gitea/mod.rs`).
- **What it costs.** One pair of reads is at most 85 requests (the page size, then twice the count,
  40 pages and the count), made at each review event and each reconcile visit. A pull request whose
  reviews keep changing (an outsider commenting every few seconds) reads as incomplete until they
  stop: that's the safe direction, its approvals unknown and its requests for changes still
  blocking.
- **When the reviews can't be read.** A read that isn't whole (the list moved, a page couldn't be
  read, the host is down, more than 40 pages) makes the pull request's approvals from the host
  unknown at once: they stop counting, the requests for changes roll last read keep counting, and
  a `host_verdict` notice says why. It's tried again with backoff. More than 40 pages stays unknown
  until the pull request's next review or reconcile's rotation.
- **A dismissal takes up to ten minutes to reach roll.** Neither product sends a webhook when a
  review is dismissed (reviews created or submitted are delivered, and roll reads the list then).
  Reconcile reads the list again every ten minutes, and on these hosts it first reads the pull
  requests holding an approval that decides, 50 a look in a rotation of their own, then its usual
  rotation of every open pull request. So an approval dismissed on the host keeps deciding in roll
  for up to ten minutes while at most 50 open pull requests hold one, and up to ceil(A / 50) × 10
  minutes with A of them. To take it back at once, dismiss it in roll too, or have someone who can
  push request changes on the host (that's delivered).
- **roll's own verdict here.** roll's account still reviews, approves and requests changes on the
  pull request. Each verdict is a review of its own, and roll keeps the id the host gave it with
  the change, together with the repository and pull request it's on. To take its approval back,
  roll dismisses those reviews by their ids, so it never needs the list, even past 40 pages. A 404
  on one counts as the review gone only when the pull request still answers for roll's token
  (otherwise roll lost access, and the withdrawal is shown and retried). For an approval given
  before roll kept the ids, roll requests changes as its account (the host dismisses the account's
  older approvals and requests for changes as it makes it) and dismisses that at once: the pull
  request then shows roll's request for changes, dismissed, saying "roll took back its earlier
  verdict here." A dismissal the host refuses is tried again and shown on the change and the
  repo's link until it's done.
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
