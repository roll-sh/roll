# Connecting Bitbucket Data Center

roll code connects to Bitbucket Data Center (the self-hosted product, called Bitbucket Server
until 2024) through its REST API, under `<server>/rest/…/latest`. roll keeps the repository and
lands changes itself; Bitbucket keeps a copy. The client is `crates/code-forge/src/bitbucket_dc/`.
For bitbucket.org, see [bitbucket.md](bitbucket.md).

The connection's kind is `bitbucket-dc`. That name appears in the API, in a repo's `source` and
in merge requests' `origin`. It is named after the product as Atlassian sells it now: Bitbucket
Server ended in February 2024, and the people who run it search for "Data Center".

**Written against** the REST reference Atlassian publishes for 8.19 and 9.4, the long-term
support releases (the OpenAPI documents at
`dac-static.atlassian.com/server/bitbucket/{8.19,9.4}.swagger.v3.json`), and the "Event payload",
"Manage webhooks", "HTTP access tokens", "Branch permission patterns" and "Markdown syntax guide"
pages of the Data Center documentation. **Verified with** a mock of the server built from those
documents (`crates/code-forge/tests/bitbucket_dc.rs`), and the webhook samples on the "Event
payload" page. Not yet against a real server: Data Center needs an Atlassian licence. The places
where a real server could disagree with the documents are listed at the end.

## What a connection gives

- **History.** roll imports the repository over git and pushes the landed default branch back.
- **Pull requests become changes.** Open pull requests are read on connect, and every pull request
  updated since the last read after that. Their state (open, merged, declined), draft flag,
  branches, full head and base hashes, author and fork are read. roll can open a pull request from
  a branch it pushed, decline one it landed or closed, and comment on one and edit that comment.
- **Forks without the fork.** Data Center keeps every pull request's head on the target repository
  at `refs/pull-requests/<id>/from`. roll fetches a fork's head from there, with the connection's
  own credentials, and never needs the fork's address or access to it. A fork's pull request is
  still outside code (`trusted: false`).
- **Checks.** roll reports its checks as build statuses on the commit, through the repository's
  builds resource (`/rest/api/latest/projects/{key}/repos/{slug}/commits/{sha}/builds`; the older
  `/rest/build-status/latest/commits/{sha}` is deprecated since 7.14). Each check's name is the
  build's key, so a later result replaces the earlier one. A merge check that requires passing
  builds also waits for roll's. A status needs a URL: roll's run, else the commit's own page.
- **Webhooks.** roll registers one webhook on the repository, so it hears about pushes, pull
  requests, comments and reviews at once.
- **Who is inside.** A commenter counts as inside only when the server says they can push (see
  below): their `@roll` commands run.
- **Reviews.** roll's reviews become comments on the pull request's lines (anchored on the line as
  the pull request's effective diff has it: added, removed or context), a comment with their text,
  and roll's account's status on the pull request (approved, needs work, or neither), at the head
  roll reviewed: the server refuses a status for a head that moved. roll resolves and reopens the
  threads it started. Data Center's line comments and replies come into roll.
- **Reviews here are shown, not deciding.** Approvals and "needs work" given on Data Center appear
  on the change in roll (`decides: false`, marked as being on the host), with a `host_verdict`
  notice saying so, but they don't count toward `required_approvals` and don't block. Approve or
  request changes in roll (the dashboard, the API, `roll code`); `@roll` commands from someone who
  can push, and roll's own verdict going out to the server, work as on every host. Each person's
  status is read from the pull request record whenever a review event arrives (the event only
  says to read: its own verdict is never applied) and in reconcile's rotation. The reason: two
  things decide whether a reviewer's status can be believed, and Atlassian's documents don't say
  either. Whether finishing a review (`PUT …/pull-requests/{id}/review`) moves the reviewer's
  `lastReviewedCommit` to the head (then an approval of an older head would read as of the new
  one), and whether a pull request record's `reviewers` always come whole (a cut list would miss
  someone's "needs work"). Someone with a licence who checks both on a real server turns deciding
  on in one place (`review::decides`); they are items 11 and 12 at the end of this page.

## What it can't do

- **Issues.** Data Center has none: teams track work in Jira, which roll doesn't read. A Data
  Center connection has no work items, and an issue key (`ABC-123`) in a pull request is only a
  link.
- **Multi-line comments.** 8.19's comment anchor names one line; roll anchors on the last line of
  a range.
- **Resolving on the host, in roll.** No webhook event says a thread was resolved, so a thread
  resolved on the server stays open in roll.
- **Deletion, visibility and the default branch.** No webhook event reports them. `repo:modified`
  reports a rename or a move to another project. roll notices the rest the next time it reads the
  repository (every ten minutes): it finds the repository by its numeric id among the ones the
  token reads, so a project's key changing doesn't lose it. It calls the repository gone only when
  the token reads at most 100 repositories (one page: across pages, a repository can move from a
  page not yet read to one already read). A token that reads more (a person's, on a big server)
  finds a moved repository but never proves one gone, and roll follows renames from the webhook
  then. A project's or a repository's token reads few, which is one more reason to prefer it.
  The search asks for archived repositories too (`archived=ALL`; the list holds only active ones
  unless asked, since 8.0, and a server older than 8.0 has no archiving and ignores the
  parameter): an archived repository is `archived`, never gone. The picker keeps the default and
  lists active repositories only, since roll can't push to an archived one.
- **roll's verdict with a project's or a repository's token.** The status call names the account
  by its slug, and a project's or repository's token acts as an account that has none. Its reviews
  still post comments, and their verdict is said in the text. Use a personal token on an account
  made for roll to have its approval count on the server.
- **Merging.** HTTP access tokens can't merge pull requests, and roll never asks to: it lands in
  roll, pushes the result, and declines the pull request.

## Which token to create

An HTTP access token. Atlassian's table of permissions decides what each kind can do:

| kind | where | acts as |
| --- | --- | --- |
| A repository's token | the repository's settings → HTTP access tokens | an account of its own, on that repository only |
| A project's token | the project's settings → HTTP access tokens | an account of its own, on the project's repositories |
| A personal token | your profile → Manage account → HTTP access tokens | you (or the account made for roll) |

Give it **Repository admin** (and, for a project's token, Project read or admin). Admin lets roll
register its webhook, read branch permissions, and ask who can push; write alone is enough for
everything else, and roll polls instead of hearing at once. Project and repository tokens need a
Data Center licence.

roll sends the token as `Authorization: Bearer` with every API request. Git signs in with HTTP
Basic: a project's or a repository's token with the username `x-token-auth`, a personal token
with its account's username. roll learns that username from the server, or takes it from the
connection's `username`.

The base URL is the address you open Bitbucket at, with its context path if it has one
(`https://example.com/bitbucket`). A repository is `PROJECT/slug`; a personal repository's project
is `~USERNAME`. The picker lists the repositories the token can read (`REPO_READ`, so not every
public one), searched by name.

## Who counts as inside

roll asks the server for the users who hold `REPO_WRITE` on the repository, filtered to the
commenter's username (`/rest/api/latest/users?filter=…&permission.1=REPO_WRITE&permission.1.projectKey=…&permission.1.repositorySlug=…`),
and counts them as inside only on an exact, active match. The server evaluates the permission
however the user holds it: their own grant on the repository, a group's, the project's, or a
global one. Anything else, or an error, counts as outside. The search finds the account by its
login (it can't by id), so the answer is kept for a minute under that login and the account's id
together: it is never reused for the account under a new login, nor for a login that changed
hands. Lists page by offset and can change
between pages, so a "no" that decides something (this, a protected branch, finding roll's own
hook or account) is believed only from one page the server says is the last; past that the
answer is unknown.

## Who roll is on the server

No REST call names the account a token acts as. Every answer to a signed-in request carries it in
the `X-AUSERID` and `X-AUSERNAME` headers (what Atlassian's own front end and other tools read);
roll reads them from `/rest/api/latest/application-properties` and finds the account's slug among
the server's users. A project's or a repository's token acts as `access-token-user/<scope>/<id>`.
A server that sends neither header is noted on the connection, and its comments and verdicts
aren't read (see [hosts.md](../hosts.md), "roll's own account").

## Branch protection

roll reads the repository's branch permissions (`/rest/branch-permissions/latest/…/restrictions`,
which needs Repository admin). A branch is protected when a "prevent changes" (`read-only`) or
"prevent changes without a pull request" (`pull-request-only`) restriction matches it: by branch
name, by any ref, or by a pattern matched as Data Center documents (Ant-style, `*` and `?` within a
path segment, `**` across segments, a suffix of the full ref). A restriction on the branching
model (a branch type or the development or production branch) can't be checked, since no REST
call reads the model: roll then says it doesn't know.

## What roll writes

Data Center renders comments as CommonMark and escapes HTML, so roll's mark is a link reference
definition, as on Bitbucket Cloud. A mention pings: `@name`, and `@"a name"` for names with spaces
or symbols; roll breaks both with a zero-width space after the `@`. Nothing else in a comment acts:
a Jira key (`ABC-123`) and a pull request reference (`#12`, `repo#12`, `PROJ/repo#12`) are only
links, a task is a comment flagged through the API (roll never flags one), and Jira's smart
commits read commit messages, not comments.

## What roll registers on the repository

One webhook named `roll`, pointing at roll's URL for the repository, with a secret only roll
knows (`configuration.secret`). Data Center signs each delivery with it: `X-Hub-Signature:
sha256=<HMAC-SHA256 of the body>`, and roll refuses one whose signature doesn't match before
reading anything. Connecting again updates the same webhook rather than adding a second.
`X-Request-Id` is the delivery's id, so a delivery sent twice is handled once; `X-Event-Key`
names the event. The webhook's "Test connection" sends `diagnostics:ping`.

| event | what roll does |
| --- | --- |
| `repo:refs_changed` | one push per branch or tag the delivery moved |
| `repo:modified` | a rename or a move to another project: roll follows the new path; a visibility change |
| `pr:opened` | a new change |
| `pr:from_ref_updated` | a new head |
| `pr:modified` | the change's title, description, target or draft flag |
| `pr:merged` | merged on the server |
| `pr:declined` | declined on the server |
| `pr:deleted` | deleted on the server: closed |
| `pr:comment:added` | `@roll` commands, line comments and replies |
| `pr:comment:edited` | an edit (never a command) |
| `pr:reviewer:approved`, `pr:reviewer:unapproved`, `pr:reviewer:needs_work` | a person's status now |

roll ignores other events (commit comments, forks, mirror and secret-scanning events, reviewer
changes, deleted comments).

## Where a real server could disagree

Everything here follows Atlassian's documents; a person with a licence should check these first:

1. `X-AUSERID` and `X-AUSERNAME` on API answers (roll's account): Atlassian's front end and other
   tools rely on them, but the REST reference doesn't document them.
2. The user list's `permission.1=REPO_WRITE` filter counting group, project and global grants (the
   reference describes the filter, not how it's evaluated).
3. A 401 for a missing permission carrying `X-AUSERID` (the server knew who asked), and a refused
   token's not: roll treats a 401 as a missing permission only with that header, and as a token
   to renew otherwise.
4. Pull request lists in `order=NEWEST` being by last update. roll's reads since a time stop at the
   first older pull request only while the rows come in update order (a page, and the last row of
   the page before); if they don't, it reads on to its bound, so a creation order costs reads, not
   missed pull requests.
5. The pull request diff's answer: the reference gives one file's diff; servers have wrapped it as
   `{fromHash, toHash, diffs}`. roll reads both.
6. `threadResolved` on a comment (resolving a thread) being writable through the comment's `PUT`.
7. The "changes requested" event's key: the "Event payload" page's text says
   `pr:reviewer:needs_work` and its sample says `pr:reviewer:changes_requested`. roll subscribes to
   the first and reads both.
8. Inline comments' `anchor` in webhook deliveries (the page's samples have none).
9. A project's or a repository's token reading `/rest/api/latest/users` and `application-properties`.
10. The personal token page's address the dashboard links to
    (`<server>/plugins/servlet/access-tokens/manage`).
11. Whether finishing a review (`PUT …/pull-requests/{id}/review`) moves a reviewer's
    `lastReviewedCommit` to the pull request's head: then an approval given at an older head would
    read as given at the new one.
12. Whether a pull request record's `reviewers` and `participants` arrays always come whole: a cut
    array would miss someone's "needs work".
