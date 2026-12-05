# roll code — connecting a git host

roll is where a repository lives and lands. A repository can also be kept on a git host:
GitHub, GitLab, Bitbucket, Gitea or Forgejo, Azure DevOps, or any git remote over HTTPS. roll
imports its history, brings in its merge requests and issues, lands in roll, and pushes the
landed default branch back. This page says what connecting does and how to set each host up.
The HTTP contract is in [http-api.md](http-api.md), "Hosts". GitHub connects through roll's
GitHub App ([github-app.md](github-app.md)). Everything else connects with an owner's own
credentials.

## What connecting does

The rules are the same for every host. They are described in
[architecture.md](architecture.md), "Connected repositories".

- **Import.** roll fetches every branch and tag over git and imports them byte for byte, so
  commit ids match the host's. Open issues become work items (`<host>#<number>`). Open merge
  requests into the default branch become changes. The host decides the default branch and,
  unless you say otherwise, whether the repo is private.
- **Merge requests.** A merge request into the default branch is a change. A merge request from a
  fork is untrusted (`trusted: false`), so roll doesn't run its checks or start its preview until
  a writer approves its head. Merge requests into other branches are ignored.
- **roll lands.** The mirror pushes roll's default branch to the host as one fast-forward every
  few seconds. A landed merge request is commented on and closed on the host, not merged: roll
  already put its commit on the default branch. A finished work item closes its issue.
- **Checks.** roll's checks on a merge request's change appear on the host as commit statuses
  named `roll/<check>`, where the host has statuses.
- **Pushes on the host.** A push to another branch updates the branch and its change. A push to
  the default branch counts as landed history. It fast-forwards when roll has nothing newer.
  When both sides moved, roll makes a merge whose first parent is roll's head. When both sides
  changed the same file, or history was rewritten, the mirror pauses and `remote.mirror.error`
  lists the paths.
- **Webhooks, then polling.** Where the host has webhooks, roll makes one on the repository that
  points at `/v1/code/hosts/hooks/<repo id>`, with a secret of its own. Each delivery is verified,
  recorded by the host's delivery id, and then handled, so a delivery sent twice is handled once.
  roll keeps only the headers it reads, never the hook's secret. A delivery about another
  repository (a host's "test" button) is ignored, and one that comes during the import waits for
  it. Every ten minutes the repo's owner node reconciles anyway. It compares branch heads
  (`ls-refs`) with roll's, then reads the merge requests and issues updated since its last look,
  and the repository itself (a rename some hosts never deliver). Without a webhook (a plain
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
  reconcile.

## Connections

A connection is an owner's credentials for one host. It has a kind, a base URL (the host's web
address) and a token, plus a username, workspace or token scheme where the host needs one. roll
checks the token with the host before it keeps it. The token is sealed with `ROLL_SECRET_KEY`,
bound to its row, and is never answered, logged or put in an error. Only the owner manages
connections (`Code::manages`); agent tokens can't. Removing a connection disconnects the repos
that use it, and their mirrors pause, until they're connected again through another of the
owner's connections (`roll code reconnect`, `PUT …/remote`): after a token is rotated, or to
use another account. Two owners may each connect the same repository with credentials of their
own; one owner connects it once.

```sh
roll code hosts                                   # what roll connects to
ROLL_HOST_TOKEN=glpat-… roll code hosts add acme gitlab   # a connection for owner acme (gitlab.com)
roll code hosts add acme gitea --base-url https://git.example.com   # the token is read from stdin
roll code hosts list acme                         # its connections
roll code hosts repos acme hc_…                   # what one reaches
roll code create acme/app --host hc_… --path group/app
roll code create acme/tool --remote https://git.example.com/acme/tool.git [--username u]   # a token: ROLL_HOST_TOKEN
roll code reconnect acme/app --host hc_…          # through another connection (a rotated token)
roll code hosts remove acme hc_…                  # its repos stay, disconnected, until reconnected
```

A plain git remote needs no connection: its URL, and a username and token if it isn't public,
go with the repo.

### In the dashboard

- **Connect a repository.** A project's *Add a repository* (and *New project*) lists GitHub
  first, then the owner's connections, then every other host this server connects to, then *Any
  git remote*. Choosing a host asks for exactly what it needs (an address only where it has no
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
  what happens to its repositories. *Bring in a repository* on a connection opens its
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
| Gitea, Forgejo, Codeberg | your server (`https://codeberg.org` for Codeberg) | an access token | `write:repository`, `write:issue` | yes | yes | yes |
| Azure DevOps | `https://dev.azure.com/<organization>` | a personal access token (`pat`), or a Microsoft Entra token (`entra`) | Code (read, write and status), Service Hooks (read, write) | no | yes | yes |
| Any git remote | the remote's URL | none, or a username and token sent as HTTP Basic | push access to the default branch | no | no (polled) | no |

Each host's own details (token scopes, what its webhooks send, what it can't do) are in
[gitlab.md](hosts/gitlab.md), [bitbucket.md](hosts/bitbucket.md), [gitea.md](hosts/gitea.md)
and [azure.md](hosts/azure.md).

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
  (`sync.rs`: import, events, reconcile), webhooks (`inbox.rs`) and outbound (`outbox.rs`, the
  `hs_<repo>` deliveries).
