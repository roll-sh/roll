# roll code — connecting a git host

roll is where a repository lives and lands. A repository can also be kept on a git host:
GitHub, GitLab, Bitbucket Cloud, Bitbucket Data Center, Gitea or Forgejo, Azure DevOps, or any git
remote over HTTPS. roll
imports its history, brings in its merge requests and issues, lands in roll, and pushes the
landed default branch back. This page says what connecting does and how to set each host up.
The HTTP contract is in [http-api.md](http-api.md), "Hosts". GitHub connects through roll's
GitHub App ([github-app.md](github-app.md)). Everything else connects with an owner's own
credentials.

## What connecting does

The rules are the same for every host. They are described in
[architecture.md](architecture.md), "Connected repositories".

- **Import.** roll fetches every branch and tag over git and imports them byte for byte, so
  commit ids match the host's. A big history comes in batches, each stored before the next
  (architecture.md, "Import"); a host without partial fetches (`filter`) sends it in one pack. Open issues become work items (`<host>#<number>`). Open merge
  requests become changes. The host decides the default branch and,
  unless you say otherwise, whether the repo is private.
- **Merge requests.** A merge request is a change. A merge request from a
  fork is untrusted (`trusted: false`), so roll doesn't run its checks or start its preview until
  a writer approves its head.
- **Merge requests into another branch.** A merge request into a branch other than the default
  one (a stack's upper merge request, one into a release branch) is a change too, with that
  branch kept as its `base_branch`. The rules, the same on GitHub and every host here:
  - **Its base** is where its head left that branch as roll has it, so a stack's upper change
    shows its own commits, not the ones under it. A base branch roll doesn't have yet counts as
    the default branch until the merge request is read again.
  - **roll doesn't land it.** roll's lander and merge queue land on the default branch only, so
    the change has a `base_branch` blocker ("into release/2, not main: roll lands on main only,
    so it's merged on GitLab") and `land` and `enqueue` answer 422 with it. No bypass lands it:
    an admin's bypass of a queue repo's queue lands on the default branch, which this change was
    never for. Its host merges it; merged there, the change is `landed` with its `base_branch`
    kept and no `landed_as`. Landing its head on the default branch by hand (`POST …/land` with
    its changeset, a push to the default branch) is a landing of its own: on a queue repo it
    becomes another change, into the default branch, never this one.
  - **Landing rules stay the default branch's.** Its own checks and preview read `roll.toml` at
    its own head, as any change's do. The rules that hold a landing (`roll.toml`'s settings,
    `.roll/review.yaml`, CODEOWNERS) are read from the default branch's head and still shown on
    it; they decide nothing here, because roll lands nothing.
  - **What still counts from the default branch.** Only the change's `base` (the diff its page
    shows) follows its base branch. Everything that decides or scans reads all it holds since it
    left the default branch, as for any change: its review's paths and code owners, roll's
    reviewer, its checks' path filters and the secrets scan. So a stack's upper change also
    counts what's under it, and a release branch's own commits are never left unread because
    the change is into that branch.
  - **When its base moves.** The host retargets it (by hand, or to the default branch when the
    branch under it merges and is deleted): the same change follows, its `base_branch` and base
    updated, with a `retargeted` line on its timeline, never a second change. Into the default
    branch it lands like any other; moved off it while queued, it leaves the merge queue. A look
    (the reconcile) notices a retarget no delivery told of.
  - **Forks.** A fork's merge request into another branch is untrusted like any fork's, until a
    writer approves its head (`approve-run`).
  - **Two from one branch.** One branch can be the head of two merge requests, into different
    branches. Each is its own change; the second doesn't take the branch (its merge request's
    deliveries move it, not the branch's pushes).
  - **A draft that names no base branch** is read again from the host, and refused if it still
    names none: roll would take it for one into the default branch and offer to land it there.
  - **Made in roll**, a change is always into the default branch: no API body sets
    `base_branch`.
  - Its preview compares with its base branch's preview (docs/previews.md, "Pull requests into
    another branch").
- **Who opened it.** A change made from a merge request is by the account that opened it, as the
  host shows the account (GitLab's, Gitea's and Bitbucket Data Center's username, Bitbucket Cloud's
  nickname, Azure DevOps' unique name): its `author`, and `origin.author`, which says it's an
  account on that host. The dashboard shows it with the host's name ("ada on GitLab"). It's never
  a roll user: a host's account name can be anyone's, and it vouches for nothing in roll (an author
  counts as inside only when the host says they can push). A delivery that doesn't name the opener
  (GitLab names them only when they're the one acting) makes roll read the merge request in full
  before it makes the change. A merge request roll opened as its own account has no
  `origin.author`.
- **roll lands.** The mirror pushes roll's default branch to the host as one fast-forward every
  few seconds. A landed merge request is commented on and closed on the host, not merged: roll
  already put its commit on the default branch. A finished work item closes its issue.
- **Checks.** roll's checks on a merge request's change appear on the host as commit statuses
  named `roll/<check>`, where the host has statuses.
- **Pushes on the host.** A push to another branch updates the branch and its change. A push to
  the default branch counts as landed history. It fast-forwards when roll has nothing newer.
  When both sides moved, roll makes a merge whose first parent is roll's head. When both sides
  changed the same file, or history was rewritten, the mirror pauses and `remote.mirror.error`
  lists the paths. The mirror never pushes over a commit roll's default branch doesn't contain,
  after a restart either.
- **Webhooks, then polling.** Where the host has webhooks, roll makes one on the repository that
  points at `/v1/code/hosts/hooks/<repo id>`, with a secret of its own. Each delivery is verified,
  recorded by the host's delivery id, and then handled, so a delivery sent twice is handled once.
  roll keeps only the headers it reads, never the hook's secret. A delivery about another
  repository (a host's "test" button) is ignored, and one that comes during the import waits for
  it. Every ten minutes the repo's owner node reconciles anyway. It compares branch heads
  (`ls-refs`) with roll's, then reads the merge requests and issues updated since its last look,
  and the repository itself (a rename some hosts never deliver). Each look also reads the verdicts
  of 50 open merge requests again, in turn by change id from where the last look stopped (a
  restart starts the rotation over), so with N open merge requests each is read again at least
  every ceil(N / 50) looks: every ten minutes up to 50, every 100 minutes with 500. Without a webhook (a plain
  remote, or a hook roll couldn't make), that look runs every minute and is the only way roll
  hears.
- **Big histories.** A look reads merge requests and issues page by page, up to 5,000 of them
  (and 64 MiB), and stops there. The next look, a few seconds later, goes on from the host's
  cursor, and `remote.catching_up` says so meanwhile. A look that stops early, or fails on one
  item, doesn't move its mark, so nothing is skipped.
- **Pushes, in any order.** A delivered push moves roll's branch only from where the push says it
  started, or forward: an older push delivered late never moves a branch back. The reconcile
  brings any branch that doesn't match the host's head level.
- **Leaked secrets.** On a roll secrets project, every pushed branch is read for the project's
  values, as GitHub's are ([docs/secrets.md](../secrets.md)). A value found is a leak, and the
  commit gets a failing `roll secrets` status where the host has statuses.
- **Either side down.** What roll tells the host goes through the durable delivery queue and is
  retried for as long as the host is down. Only the host's refusals (4xx) count towards giving
  up. Webhook deliveries are kept until they're handled. A missed one is picked up by the next
  reconcile (merge requests, issues, branches and, in rotation, verdicts; a missed comment isn't
  read again).

## Working on the host

People who work on the host's merge requests get what GitHub's pull requests get, wherever the
host can do it. The table below says what each host can't.

- **`@roll` commands.** A comment in a merge request's conversation that mentions `@roll` runs
  the command, as in a roll thread or on GitHub ([reviews.md](reviews.md), "Commands"), and roll
  answers in the conversation. It runs only for someone the host says can push (see "Who counts
  as inside" below). On a merge request from a fork, roll answers that a writer must approve its
  head first (`approve-run`), and runs nothing until then. Comments on issues aren't commands. A
  command runs only when its comment is made, never when it's edited (Gitea names the comment's
  author, not its editor), and at most once per comment.
- **Reviews, both ways.** A review made in roll (a person's, an agent's or roll's reviewer's) on
  a change from a merge request is posted as roll's account. Its comments on lines become threads
  on the merge request's diff, its text one conversation comment, and its approval or request for
  changes the host's own, where the host has them for the account. A line the host's diff doesn't
  have goes in the conversation, naming its file and line. Replies and resolving in roll follow.
  In the other direction, the host's verdicts become reviews in roll (`source` the host's kind),
  and comments on lines become threads. A verdict in roll is what one whole read of the host's
  current state says (GitLab's approvals, Bitbucket's participants, Azure's reviewers, Gitea's
  reviews), never what a delivery says: a review event is only a reason to read. Each read is
  made roll's as a whole (one per merge request at a time): every person's verdict in it applied,
  and any verdict from the host it doesn't list dismissed (a review deleted on the host stops
  deciding at the next read). A person's dismissal in roll stands until their verdict on the host
  changes: one taken back there and given again is a new verdict (a read that no longer lists it
  retires it; and where the host keeps one state per person, so the two read the same, the event
  saying they asked for changes again does: the only use of an event's verdict, and it can only
  add a block). More verdicts than roll reads on one merge request is "unknown", never the first
  of them. A verdict decides only when its author can push. Anyone else's approval is kept as a
  comment. A verdict is of the head the host says it reviewed (Gitea names one per review);
  elsewhere, of the head its event named, else of the head roll last recorded for that person's
  verdict (which errs towards stale), else, for a request for changes, the change's head. One of an
  older head is stale after a push, and an approval roll can't place (first seen by a read, its
  event lost) decides nothing until an event names its head. On Bitbucket Data Center the host's reviews are
  shown but don't decide (see the table). roll's account approves only a head
  a roll review approved, and only while it's the change's head: after a push, or when that review
  stops deciding in roll (dismissed, or followed by a request for changes), roll's account takes its
  approval back on the host (GitLab unapproves, Gitea dismisses roll's own reviews by their ids, Bitbucket and
  Azure withdraw). A withdrawal the host refuses is tried again from the delivery queue and, until
  it's done (or a later read shows the approval gone), shown on the change (a `host_verdict`
  notice) and on the repo's link (`remote.notes`). A read that isn't whole, for any reason (the
  list moved under it, a page couldn't be read, the host is down, more reviews than roll reads),
  leaves the merge request's approvals from the host unknown at once: they stop counting, the
  change requests roll last read keep counting (unknown never lifts a block: someone who can push
  dismisses one in roll to land without it), a `host_verdict` notice says why, and the next whole
  read puts the approvals back and clears it.
- **roll's comments.** Landing a merge request's change comments on it and closes it. A finished
  issue is commented on and closed. A change's preview keeps one comment on the merge request
  up to date (edited, not added again), with the same text GitHub gets. The preview's statuses
  (`roll/preview`, `roll/visual`, `roll/speed`, `roll/regressions`, `roll/browser-checks`,
  `roll/notes`, `roll/sign-off`) go on its head, where the host has statuses. On GitHub a fork's head waiting for
  approval also gets `roll/approve`, a check run whose Approve and run approves that head; on
  every other host `@roll preview approve` does (docs/previews.md, "Forks").

### roll's own account

A connection's token acts as an account on the host: a project or group access token's bot, an
Azure service principal, or a person. When a connection is made, roll asks the host which account
that is and keeps it (`account` on the connection; a connection made earlier learns it on first
use). Everything roll writes on the host is written as that account, so roll recognises it when
it comes back. Its comments are never commands, its approvals are never reviews, and a merge
request it opened has no host-checked author (roll previews' `skip_authors` doesn't trust it).

Until roll knows its account, it reads nobody's comments, verdicts or resolves from the host: its
own approval would count as a person's. A delivery that brings them waits and is tried again
until the host answers. A host that can't say at all (it refuses the call for this token) is
noted on the connection (`account_note`), and its comments and verdicts aren't read until a
connection whose host can say replaces it.

### What roll writes

Everything roll posts on a host as its account (comments, edits, line threads, replies, review
text, merge request descriptions) is built from parts by one builder (`code_forge::body`), so
nothing in it can act there as roll's account, whoever's words it carries. Recognising someone
else's markdown is a game a recogniser loses, so the builder doesn't: it decides by where a part
came from.

- **roll's own words and structure** are written as they are.
- **A tenant's value inside roll's line** (a branch, a path, a name) has every line break turned
  into a space, so it never starts a line.
- **Prose** (a model's or an agent's text, a person's words relayed from roll, a preview's pages,
  anything from a tree) is its own block between blank lines. Every character a host or a markdown
  parser may take as a line break becomes one (`\r`, form feed, vertical tab, NEL, U+2028,
  U+2029). Its top-level code blocks are written again inside fences roll makes: at column 0,
  longer than any run of backticks in the code, with a plain info string (GitLab's
  `suggestion:-n+m` kept), so nothing in them can close them. Every other line whose first visible
  character is `/`, `<`, `` ` `` or `~`, or that starts with `>>>` (GitLab's multiline quote), gets
  a backslash before it (it still reads as it was): none can open an HTML block, a fence or a quote
  that swallows what follows. On GitLab only, a fenced code block inside a list is kept as written
  (GitLab renders with comrak, as roll parses, and the last rule below runs there); elsewhere its
  lines are escaped like any other.
- **Mentions and character references, by the characters alone:** everywhere outside a fence roll
  wrote (prose, values, what looks like a code span, nested blocks), whatever roll thinks is code
  there, an `@` before anything that could start a name gets a zero-width space after it, and so
  does the `&` of every `&#` (numeric references, with or without `;`, as HTML decodes them) and of
  every `&name;` naming an HTML5 character (`&commat;`, `&amp;`): either could spell an `@`.
  Nothing else is touched, so `&self`, `&str` and `&mut x` read as they were, in code or out.
- **On GitLab, a last rule on the bytes sent, with no parser involved:** no line of the body, in
  any context, has the shape of a quick action. GitLab's extractor matches
  `^/(?<cmd>names)(?:[ ](?<arg>[^\n]*))?(?:\s*\n|$)` (`lib/gitlab/quick_actions/extractor.rb`: a
  slash, a command's name or alias, then a space or the line's end). Any line that is, after
  blanks, a slash, a letter, letters, digits, `_` or `-`, then whitespace or the line's end
  (`/approve`, `/health`, whatever names GitLab adds) gets a zero-width space after its slash, even
  inside a code block roll fenced, so where any parser thinks a fence ends doesn't matter.
  `/usr/bin/env`, `//` and `/*` aren't touched. A `suggestion` holding such a line is sent as plain
  code, to apply by hand: a suggestion is applied byte for byte.

What that stops, host by host:

- **GitLab** runs a quick action (`/merge`, `/approve`, `/close`, …) on a line of a top-level
  paragraph starting with `/`, as the comment's author, when a comment or description is made or
  edited (after deleting every `\r`). No line of a body roll renders starts with `/` outside a code
  block roll fenced. A property test throws thousands of hostile bodies at the builder and parses
  the result with GitLab's markdown options, and checks every line of the bytes for the shape
  above; and the corpus was posted to a real GitLab CE (as notes, edited notes, discussions and a
  description), where raw controls, a `>>>` one included, ran and roll's bodies ran nothing.
- **Gitea and Forgejo** close or reopen an issue that a pull request comment names right after a
  keyword, when the comment's author may: `closes #12`, `fixes: !3`, `resolves owner/repo#4`, a
  link, an autolink or an issue URL (the keyword, an optional `:`, exactly one space, the
  reference). roll puts a zero-width space after every default closing or reopening keyword's
  single space, whatever follows, and after any word's single space before a reference (an
  instance may configure keywords of its own).
- **Bitbucket Cloud** acts on nothing in a comment: smart commits (Jira) are read from commit
  messages only.
- **Bitbucket Data Center** acts on nothing in a comment either: Jira keys and pull request
  references (`#12`, `PROJ/repo#12`) are only links, and a task is a flag set through the API.
  Its mentions ping, `@"a name"` too.
- **Azure DevOps** acts on nothing in a comment: `#123` and `!123` only link work items and pull
  requests, and work items change state only from commit messages and a completed pull request's
  description.
- **Mentions.** Every `@` followed by a name (or a quote: Data Center's `@"a name"`) in prose and
  values gets a zero-width space after it, so roll pings nobody (GitLab's `@all` would notify every member), a signature naming a roll
  user included.
- **A mark** comes first, so a host that cuts a long comment keeps it: an HTML comment on GitLab,
  Gitea and GitHub, which keep it and don't show it, and a markdown link reference definition on
  Bitbucket and Azure DevOps, which show HTML comments as text (a definition nothing uses shows
  nothing). A comment carrying the mark is never read as anyone's command or note, whoever posted
  it, so two roll deployments on one repository can't answer each other. `@roll` inside code (a
  code block or an inline span, as comrak parses them, the same parser the builder uses) isn't a
  command either: roll's answers quote commands that way.

### Who counts as inside

A comment's or a verdict's author counts as inside only when the host says they can push to the
repository. Most hosts' webhooks don't say that, so roll asks the host (`Forge::can_push`). An
error, or a host that can't answer, counts as outside. The answer is kept for a minute per
repository and account (by the host's id for the account where its webhooks name one, GitLab's
and Gitea's: a username can change hands), and is dropped when the repository is renamed, moved,
deleted or connected through another connection. So when someone loses push access, their
commands and approvals stop counting within a minute.

- **GitLab**: a member with the Developer role or above, directly or through a group.
- **Bitbucket Cloud**: write or admin permission on the repository. Reading others' permissions
  needs the token to have repository admin.
- **Bitbucket Data Center**: the users holding `REPO_WRITE` on the repository, however they hold
  it (their own grant, a group's, the project's, a global one), as the server's user search
  filtered by that permission answers.
- **Gitea, Forgejo**: the collaborator permission API. Asking about others needs an admin token.
- **Azure DevOps** can't answer: its permissions are evaluated only for the caller. Nobody counts
  as inside there, so `@roll` commands in Azure comments never run, and Azure votes are shown in
  roll but never decide. Use roll to review and command on an Azure-connected repo.

### What each host can do

| | GitLab | Bitbucket Cloud | Bitbucket Data Center | Gitea, Forgejo | Azure DevOps |
| --- | --- | --- | --- | --- | --- |
| `@roll` commands | yes | yes | yes | yes | no (who can push is unknown) |
| roll's line comments | diff discussions | inline comments | line comments (one line each) | a review per comment | threads on the file |
| roll's verdict | approval (requesting changes is said in the text) | approval, request for changes | approval, needs work (a personal token's account) | the review's own | vote (approve, wait for author) |
| resolving from roll | yes | yes | yes | no (no API for it) | yes (`fixed`) |
| the host's verdicts in roll | approvals | approvals, requests for changes | shown, but don't decide: approve or request changes in roll ([bitbucket-dc.md](hosts/bitbucket-dc.md)) | approvals, requests for changes (an approval dismissed there keeps deciding for up to ten minutes, while at most 50 pull requests hold one: [gitea.md](hosts/gitea.md)) | votes (never decide) |
| the host's line comments in roll | diff notes and their replies | inline comments and replies | line comments and replies | no (deliveries don't carry the lines) | replies in roll's threads only |
| resolving on the host, in roll | no (no event for it) | yes | no (no event for it) | no | no |

Both Bitbucket products show HTML as text, so roll's preview comment there has its folded parts
unfolded.

## When roll is down

`roll land -R` and `roll change create` on a connected repo work while roll can't be
reached, as for GitHub ([architecture.md](architecture.md), "When roll is down"): the CLI pushes a
branch of its own to the host and opens a merge request from it with the user's own login on that
machine, then lands it through roll once roll is back. The login comes from where the user's
tools keep it: `GITLAB_TOKEN` (only for `GITLAB_HOST`, or gitlab.com when that's unset, as
`glab` reads it) or `glab` for GitLab, `tea` for Gitea and Forgejo, and git's credential helper for
the host otherwise (what `git push` there would use). Each is asked for the repo's origin
(scheme, host and port) and its answer used only for that origin. The repo's host address and git
URL must be one `https://` origin (plain HTTP only on loopback) before any login is looked up:
they come from the repo's description, which its owner wrote. roll never asks for a token and
never stores one; the login goes to the host only. A plain git remote has no merge requests, so it
has no fallback.

## Connections

A connection is an owner's credentials for one host. It has a kind, a base URL (the host's web
address) and a token, plus a username, workspace or token scheme where the host needs one. roll
checks the token with the host before it keeps it. The token is sealed with `ROLL_SECRET_KEY`,
bound to its row, and is never answered, logged or put in an error. Only the owner manages
connections (`Code::manages`); agent tokens can't. Removing a connection disconnects the repos
that use it, and their mirrors pause, until they're connected again through another of the
owner's connections (`roll code reconnect`, `PUT …/remote`), to use another account. Two owners
may each connect the same repository with credentials of their own; one owner connects it once.

When the host refuses a connection's token (revoked or expired), roll notes it on the connection
(`refused_at`) the next time a reconcile or the picker calls the host with it. Replace the token in
place (`roll code hosts token`, `PUT …/hosts/{id}`) and the repositories stay connected: the host
must take the new token, and it must act as the account the connection was made as, by the host's
id for the account. A name isn't enough: an account can be renamed, and its old name given to
someone else (on Azure DevOps a tenant's admin can do both to a unique name, so roll compares the
identity's id there). A token of another account would quietly move every repository connected
through the connection to that account, and roll would read its own earlier comments and approvals
there as a person's, so roll refuses it (409): add it as a new connection and reconnect the
repositories you mean to move.

- **A connection that knows only its account's name.** Azure DevOps connections made before roll
  kept the identity's id learn it on their next look at the host (any reconcile), and compare it
  from then on. One whose token was refused before it could learn it compares the name the first
  time its token is replaced, and the new token must also reach each of its repositories as the
  same repository (by the host's id); it learns the id from that token.
- **A connection whose host never said who its token is** takes a new token only when that token
  reaches each of its repositories as the same repository.
- **GitLab project and group access tokens.** GitLab makes a new bot account for every such token,
  so a newly created one is never the connection's account, whatever project or group it's for,
  and roll refuses it, saying so. Accepting a new bot would make roll read the old bot's comments
  and approvals as a person's, and the old bot's approvals on GitLab would stay where roll's token
  can't take them back; a bot's username names its project or group, but a username proves
  nothing. Rotate the token instead (the project's or group's *Settings → Access tokens → Rotate*,
  or GitLab's rotate API): GitLab keeps the same bot, and roll takes the rotated token in place.
  Or add the new token as a new connection and reconnect the repositories through it.

Once a token is kept, the connection's repositories look at the host at once, and their mirrors
retry within their backoff (30 seconds at most).

```sh
roll code hosts                                   # what roll connects to
ROLL_HOST_TOKEN=glpat-… roll code hosts add acme gitlab   # a connection for owner acme (gitlab.com)
roll code hosts add acme gitea --base-url https://git.example.com   # the token is read from stdin
roll code hosts add acme bitbucket-dc --base-url https://example.com/bitbucket
roll code hosts list acme                         # its connections
roll code hosts repos acme hc_…                   # what one reaches
roll code create acme/app --host hc_… --path group/app
roll code create acme/tool --remote https://git.example.com/acme/tool.git [--username u]   # a token: ROLL_HOST_TOKEN
roll code reconnect acme/app --host hc_…          # through another connection (another account)
roll code hosts token acme hc_…                   # replace its token (same account); from ROLL_HOST_TOKEN or stdin
roll code hosts remove acme hc_…                  # its repos stay, disconnected, until reconnected
```

A plain git remote needs no connection: its URL, and a username and token if it isn't public,
go with the repo.

### In the dashboard

- **Connect a repository.** A project's *Add a repository* (and *New project*) lists what's
  on roll, then GitHub's, the last pushed to first. *From another host*, at the list's foot, has
  the owner's connections, then every other host this server connects to, then *Any git remote*.
  Choosing a host asks for exactly what it needs (an address only where it has no
  public one, the credential fields it takes) and says which token to create, with which scopes,
  linking to the host's own page for it. The token is a password field, sent once and never shown
  again or kept in the browser. Then the connection's repositories are listed, searchable and a
  page at a time, with the ones the owner already connected marked.
- **Remote.** A connected repository's *Settings → General → Remote* shows the host and path, the
  mirror (in sync, pushing, failing or paused, with the host's or roll's reason), what's left to
  push, the last push, whether the host protects the default branch, and whether roll hears by
  webhook or polls. A disconnected or paused repository offers *Reconnect* there. The overview's
  rail carries the same in three lines.
- **Connected hosts.** The owner's page lists its connections (host, address, account, the
  repositories using each, with an import's progress), adds one, and removes one after saying
  what happens to its repositories. A connection whose token the host refused says so in its row
  and offers *Replace token* there. *Bring in a repository* on a connection opens its
  repositories in place, with the same list and form as *Add a repository*; what it makes
  belongs to the owner and goes on no project's canvas. A connection's id (`hc_…`, for the CLI
  and the API) is in its row's menu.
- **Names.** A connection or remote on codeberg.org is *Codeberg*. Any other `gitea` server is
  *Gitea or Forgejo* (the API doesn't say which), and is named by its address in sentences.

Every base URL and remote URL is the tenant's choice. Requests go only to public addresses, over
HTTPS, without following redirects, and git's fetches and pushes follow the same rules.
`ROLL_CODE_HOSTS_ALLOW_PRIVATE=1` allows private addresses and plain HTTP, for local development
only. An open local daemon (no `ROLL_CODE_TOKEN`) allows them by default.

## Hosts

| Host | Base URL | Credentials | Token scopes | Issues | Webhooks | Statuses |
| --- | --- | --- | --- | --- | --- | --- |
| GitHub | the App's | roll's GitHub App ([github-app.md](github-app.md)) | the App's permissions | yes | the App's | check runs |
| GitLab | `https://gitlab.com`, or your server | a personal, group or project access token (`scheme: access`), or an OAuth token (`oauth`) | `api` | yes | yes | yes |
| Bitbucket Cloud | `https://bitbucket.org` | an access token (`access`), or an API token with your email as `username` (`api`); `workspace` | repositories read and write, pull requests read and write, webhooks | no (removed from Bitbucket Cloud) | yes | yes |
| Bitbucket Data Center | your server, with its context path | an HTTP access token: a repository's, a project's or a person's (`username` optional, for git) | Repository admin | no (Jira's) | yes | yes |
| Gitea, Forgejo, Codeberg | your server (`https://codeberg.org` for Codeberg) | an access token | `write:repository`, `write:issue` | yes | yes | yes |
| Azure DevOps | `https://dev.azure.com/<organization>` | a personal access token (`pat`), or a Microsoft Entra token (`entra`) | Code (read, write and status), Service Hooks (read, write) | no | yes | yes |
| Any git remote | the remote's URL | none, or a username and token sent as HTTP Basic | push access to the default branch | no | no (polled) | no |

Each host's own details (token scopes, what its webhooks send, what it can't do) are in
[gitlab.md](hosts/gitlab.md), [bitbucket.md](hosts/bitbucket.md),
[bitbucket-dc.md](hosts/bitbucket-dc.md), [gitea.md](hosts/gitea.md) and [azure.md](hosts/azure.md).

### What roll needs from a host

roll fetches with git's protocol v2 (`ls-refs`, `fetch`) and pushes with `receive-pack` over
smart HTTP. Every host above speaks protocol v2. A remote that speaks only protocol v0 (a git
server older than 2.18, some appliances) can't be fetched from yet. Supporting one would mean
reading the v0 ref advertisement in `code-git`'s client.

## Where the code is

- `crates/code-forge`: the `Forge` trait, the host-neutral drafts and webhook events, one module
  per host, the plain git remote (`git.rs`), and `connect` (one way in, plus `verify` and `parse`
  dispatched by kind).
- `crates/code-control/src/hosts/`: connections (`connections.rs`), the host-neutral ingest
  that GitHub's App uses too (`ingest.rs`), the mirror loop (`mirror.rs`), the engine
  (`sync.rs`: import, events, reconcile), webhooks (`inbox.rs`), outbound (`outbox.rs`, the
  `hs_<repo>` deliveries), who counts as inside and roll's own account (`trust.rs`), reviews both
  ways (`reviews.rs`), and the `@roll` commands every host shares, GitHub's too (`commands.rs`).
- `crates/roll-cli/src/code/host_login.rs`: the user's own login for a host, for the CLI's
  fallback while roll is down (`fallback.rs`).
