# roll code — HTTP API shapes

This is the contract between `code-control` (Rust) and the dashboard's `lib/code-api.ts`. Routes
are listed in [architecture.md](architecture.md#http-api-v1code).

- Timestamps are Unix seconds.
- Ids are strings: changesets `cs_…` (full 64-hex ids are accepted too), git commits are 40-hex.
- Errors are `{error: string}` with a matching status: 400, 401, 403, 404, 409 or 422 (and 429 for
  too many event streams, 503 while a repo's search index is built, or with `Retry-After`
  while the database can't answer). A bad query string is a 400 too, and so is text with a NUL
  character where the database is Postgres.
- Writes without a token answer 401 (the dashboard's sign-in prompt), with a token that may not
  do it 403; reads of what the caller can't see answer 404.
- Every answer carries `Cache-Control: private, no-cache` unless its route says otherwise: a CDN in
  front caches by a URL's extension and keys on no cookie, so nothing a session reads may be a
  shared cache's. A public repo's blob at a full changeset id is `public, max-age=31536000,
  s-maxage=60, proxy-revalidate, immutable`: a browser that read it may keep it, a shared cache asks
  again after a minute, so one made private is closed there too (a private repo's `private,
  max-age=31536000, immutable`).

## Info and names

```
GET /v1/code → {storage, git_url /* the base of clone URLs: the web app's address where rolld knows it
                                     ("https://roll.sh"; `ROLL_WEB_URL` or `ROLL_DASHBOARD_ORIGIN`), which serves git at
                                     <web>/owner/repo.git; else the API's own "http://127.0.0.1:7070/git".
                                     `ROLL_CODE_GIT_URL` sets it outright */, repos,
                stats: {merges_today, merges_per_s, queue_depth}, github: {configured},
                auth: {required: bool /* ROLL_CODE_TOKEN or ROLL_ADMIN_TOKEN is set */,
                       operator: bool /* the token is rolld's operator token (ROLL_ADMIN_TOKEN): every product's API takes it */,
                       caller: {kind: "admin" | "owner" | "app" | "anonymous" | "invalid", owner: string | null,
                                app?: string /* kind app */,
                                orgs?: {[owner: string]: {repos: "read" | "write" | "admin" | null, manages: bool}}
                                       /* kind owner: a signed-in person's reach into their orgs' owners (docs/orgs.md) */,
                                reviewer: {kind: "user" | "agent" | "app", name} | null /* who it reviews and comments as,
                                           with the request's X-Roll-Agent / X-Roll-User; null when anonymous or invalid */}}}
                The caller is whoever the request's Bearer token is; the dashboard checks a token with it, and
                compares `reviewer` with a thread's or review's author to know which are the viewer's.
                To the admin (the operator's token, an admin's session; never a scoped token) also
                reseal: {key /* the current deployment key's id: a hash, never the key */,
                         resealed: "all" | number | null, unopened: number, finished_at: number | null}:
                after a key rotation (docs/secrets.md, "Key rotation") what roll code keeps sealed is
                sealed again with the new key (`src/reseal.rs`): its database's, and what the sandbox
                backend keeps outside it (Fargate's kept envs in S3); "all" once a pass under the current
                key finished over each that resealed nothing and opened every value (a pass that moved
                anything is confirmed by another), so roll code no longer needs the previous key; else how many it sealed again so far. Every node writes a heartbeat each minute
                saying which key it seals with, and "all" needs passes that started after every node on
                the old key stopped being live (5 minutes after its last heartbeat; docs/secrets.md, "Key
                rotation"). `unopened`: values no key opens (a key dropped too soon).
                null without ROLL_SECRET_KEY.

GET /v1/code/names/{owner}/{repo} → same shape, for a repo name within an owner
GET /v1/code/names/{name} → {name, available: bool, reason: null | "taken" | "reserved" | "invalid" | "kept_for", message: string | null, domain: string | null /* kept_for: a well-known name, whoever's proves this domain */}   "taken" too for a name an org gave up in the last 90 days, unless it was the caller's (docs/orgs.md, "Names")

GET /v1/code/health → 200 | 503 {status: "ok" | "unavailable", database: bool /* Postgres or SQLite answered within 5 s */,
                cluster: null /* one node */ | {node, healthy: bool /* a member whose leases are within their local
                deadline */, draining: bool, nodes: number /* live nodes it sees */, repos: number /* it owns */}}
                No caller needed: for load balancers. 503 (with Retry-After: 1) when the database doesn't answer, or in
                a cluster when the node can't trust its leases or is draining (shutting down).
```

**In a cluster** (docs/code/cluster.md) any node answers every route. Requests for a repo run on
the repo's owner node, forwarded there by whichever node received them; this is invisible to
clients except for the following:
- A repo that is moving between nodes (a handoff, or a dead node's lease that hasn't expired yet)
  makes the receiving node wait and try again for about a lease's length; past that the request
  answers `503 {error}` with `Retry-After` and `x-roll-code-unavailable`. Nothing ran: retry it.
- A write already forwarded to the owner when that node dies answers `502` (`forwarding to node
  … failed`, plain text): it may or may not have run, and the receiving node never sends a write
  twice. Retry it in a way that is safe either way: a landing that did land conflicts on its own
  paths when sent again (409 naming them).
- An event stream ends when its repo starts moving to another node: reconnect (the dashboard and
  `roll code watch` do).
- `x-roll-code-*` request headers belong to the cluster: a request carrying one that isn't signed
  by a node of the cluster answers 401.

## Owners

```
Owner = {name, kind: "user" | "org", display_name, bio: string | null, url: string | null,
         created_at, repos_count, show_usage: boolean /* its usage shows on its profile, below */}
GET  /v1/code/owners → Owner[]
POST /v1/code/owners {name, kind, display_name?} → Owner          admin only (401 without a token, 403 with another);
                                                                  409 when the name is taken, 422 when reserved or invalid
GET  /v1/code/owners/{owner} → Owner & {repos: Repo[], merges_yearly: number[] /* 365 daily counts of landings, oldest first, across those repos */}
                                                                  the repos the caller reads: public ones to everyone, private ones to
                                                                  the owner and, for an org, its members as its base permission allows;
                                                                  a renamed org's old name answers 301 with Location
                                                                  /v1/code/owners/{new} and {redirect: "new"}
PATCH /v1/code/owners/{owner} {display_name?, bio?, url?, show_usage?: boolean} → Owner
                                                                  the owner's own token or admin (401 without a token, 403 others);
                                                                  400 when show_usage isn't a boolean
```

An org's owner (kind `org`) is made, renamed and deleted with its org (docs/orgs.md): `POST
/v1/orgs`, not here. A signed-in person's reach into an org's owner is asked of the workspace on
every request: its owners and admins manage it (`Code::manages`; never an agent token) and are
admins of its repos; its members get the org's base repo permission (`none`, `read`, `write`,
`admin`). A private repo is a 404 to anyone it gives nothing.

### Profiles

An owner's public page: who follows it, what it pins, and, for a person, what they did.

```
GET /v1/code/owners/{owner}/profile?year=YYYY&day=N → {
  followers: number, following: number,
  viewer_follows: boolean,          // the caller follows this owner; false for anyone who isn't a person
  stars: number,                    // the repos this owner starred that the caller reads (see Stars)
  orgs: {name, display_name: string | null, bio: string | null, repos_count, members_count}[],
                                    // the orgs a person shows they're in (their own choice per org:
                                    // `PATCH /v1/orgs/{org}/members/me {public}`, docs/orgs.md), by name;
                                    // [] for an org
  pins: Repo[],                     // in order; only the ones this caller reads
  contributed: Repo[],              // the repos a person did anything in (all time) that aren't their own, among
                                    // the ones this caller reads: most contributions first, then by name, 50 at
                                    // most (from the 200 they did most in). What they can pin beside their own;
                                    // [] for an org
  contributions: {start: number /* unix day (UTC) of index 0 */,
                  landings: number[], agent_landings: number[], changes: number[], reviews: number[]},
                                    // a count a day, all four the same length: the 365 days ending today
                                    // (UTC), or Jan 1 to Dec 31 of `year` (365 or 366).
                                    // `landings` are the person's own; their agents' are `agent_landings`
  years: number[],                  // the years with any contribution, newest first (50 at most)
  totals: {landings, agent_landings, changes, reviews},   // all time, whatever `year` is
  activity: {month: string /* "2026-12" */, landings: RepoCount[], changes: RepoCount[], reviews: RepoCount[]}[],
                                    // the 6 newest months with anything in them, newest first; here
                                    // `landings` counts the person's and their agents' together
  day?: {day: number, landings: RepoCount[], agent_landings: RepoCount[], changes: RepoCount[], reviews: RepoCount[]},
                                    // only with `day` (a unix day, UTC): that one day, `landings` without
                                    // the agents' (they have their own list)
  usage: null | {public: boolean /* the owner's show_usage */,
                 days: {runs, input_tokens, output_tokens, cached_tokens}[] /* 30, oldest first, ending today (UTC) */,
                 models: {model: string, tokens: number /* input + output */}[] /* most tokens first, 5 at most */},
  people?: {count: number, items: Owner[]},
                                    // an org only (absent for a person): how many members it has, and the
                                    // members named to this caller, owners first, then by name, 100 at most
  affiliated?: {parent: AffiliatedOrg | null, orgs: AffiliatedOrg[]},
                                    // an org only (docs/orgs.md, "Affiliated organisations"): what's public,
                                    // and for its own people also what isn't
}
AffiliatedOrg = {name: string, display_name: string, bio: string | null, repos_count: number, members_count: number, public: boolean}
RepoCount = {repo: string | null, count: number}   // most first, then by name; repo is "owner/name"
PUT    /v1/code/owners/{owner}/follow → 204       the caller follows the owner; again is the same
DELETE /v1/code/owners/{owner}/follow → 204       and stops; not following is the same
GET    /v1/code/owners/{owner}/followers → {items: Owner[]}   newest first, 100 at most
GET    /v1/code/owners/{owner}/following → {items: Owner[]}   newest first, 100 at most
PUT    /v1/code/owners/{owner}/pins {repos: string[] /* "owner/name", 6 at most, in order */} → {pins: Repo[]}
```

The reads answer everyone, with the owner read's 404 and 301. `year` that isn't a year from 1970
to 9999, or `day` that isn't a number, is a 400.

- **Contributions** are counted for the person who did it, by the token or session the request
  came with, on the UTC day it happened: a `landing` per changeset landed over the API, by landing
  a change, or by a git push (one per change that lands through the merge queue, for whoever
  queued it); an `agent_landing` when a token bound to an agent (`agent:<name>`), an automation's
  token or a machine's grant landed it, for the person it belongs to; a `change` when the person
  opens one (`POST …/changes`, or pushing a new branch); a `review` when they submit one as
  themselves. An agent's changes and reviews count for nobody, and neither does anything the
  admin token, an org's own token, a review app or roll does. An org has none: its arrays are
  zeros. A count that couldn't be written never fails what it counts.
- **Private repos count, unnamed.** The daily counts and totals include what the person did in
  private repos. Where repos are named (`activity`, `day`), every repo the caller can't read, or
  that is gone, is summed into one entry with `repo: null`, last in its list, so a private repo's
  name never leaves. `Owner.repos_count` in `orgs` and the follow lists counts what the caller reads.
- **Following** is a person's: their own token or session (401 without one; 403 `not_a_person` for the admin
  token, an org's token, an agent's or a review app's; 400 for following yourself). People follow
  people and orgs.
- **Pins** are the owner's managers' (`Code::manages`: 401 without a token, 403 for anyone else,
  agents' tokens included). A pin is one of the owner's own repos (public or not) or, for a
  person, a public repo they contributed to (any `contributions` row: `contributed` lists them); an
  org pins its own only. Anything else, a name that isn't a repo's, or more than 6 is a 400 that
  changes nothing. A name given twice
  is pinned once. Each caller sees the pins they can read; a deleted repo's pin goes with it.
- **People** of an org: `count` is every member (a number names nobody). `items` are the members
  who made their membership public (`PATCH /v1/orgs/{org}/members/me {public}`, docs/orgs.md), as
  their roll code owners; a caller who is in the org themselves (a person's session or own token)
  gets every member, since they see each other already. Nobody else is ever told of a membership
  its member didn't make public: not the admin token, not an agent's. With more than 100 to name,
  the 100 are the org's owners, then whoever has been in longest.
- **Usage** is `null` unless the owner turned `show_usage` on or the caller manages the owner
  (`public` says which). `runs` are the runs the owner's agent machines mirrored, by the day they
  completed; the tokens are those runs' plus roll's reviewer's on the owner's repos. Reads are
  bounded: runs are looked for among the owner's 5,000 most recently changed mirrored records,
  the reviewer's usage over the 30 days.

### Explore

What's moving on roll, and a person's own feed: how each is ranked, and why, is [feed.md](feed.md).
Nothing here names a repo its caller can't read. Timestamps are Unix seconds.

```
GET /v1/code/trending?window=day|week|month&language=&topic=&limit= → {
  window, computed_at: number,
  items: {rank: number, repo: Repo, stars_gained, landings, contributors: number,
          daily: number[],          // stars a day over the window, oldest first (24 hours for `day`)
          people: Owner[]}[],       // up to 3 who landed in it in the window, most landings first
  languages: string[],              // the main languages in the window's whole list, most repos first
  recent: Repo[]}                   // public repos made or active last, 12 at most: only while there are fewer
                                    // than 8 to rank and nothing is filtered. They aren't trending: say so
    for everyone, anonymous too: public repos only. `window` is a week when left out (400 for another word), `limit`
    25 (at most 100). `language` is a main language, `topic` a topic, any case. Worked out every five minutes
GET /v1/code/trending/people?window=&limit= → {window, computed_at,
    items: {rank, owner: Owner, followers_gained, landings: number,
            repo: Repo | null,      // their public repo that gained the most stars
            viewer_follows: boolean}[]}
    for everyone too
GET /v1/code/feed?cursor=&limit= → {items: FeedItem[], next: string | null, as_of: number,
                                    cold: boolean}   // nobody followed and nothing starred: only suggestions
    FeedItem {id: string,           // the same on every page and every read of the same thing
              at: number,           // the newest thing it rolls up; a person's landings are known by their day
              kind: "starred" | "created" | "opened" | "landed" | "released" | "followed" | "suggested",
              actors: Owner[],      // who did it, 10 at most; [] for a repo's own day, a release and a suggestion
              repos: Repo[],        // what it's about, 3 at most
              owners: Owner[],      // followed: who was, 3 at most
              count: number,        // opened: pull requests; landed: a person's changes, or (no actors) a repo's
                                    // pull requests; otherwise how many repos or people there are, shown or not
              changes: {number, title}[],         // opened, landed: the newest of them, 3 at most
              release: {tag, name: string} | null, // released
              reason: {kind: "following" | "starred" | "contributed" | "similar" | "language" | "topic"
                             | "trending" | "recent",
                       detail: string}}   // the person, repo, language or topic it names; "" for the last two
    `limit` 30 (at most 100), 300 items in all. `next` is the next page's `cursor`: it continues the same list. A
    cursor over a week old, or not one of these, is a 400
GET /v1/code/feed/suggestions → {repos: {repo: Repo, reason}[], people: {owner: Owner, reason}[]}   6 of each at most
POST /v1/code/feed/hide {repo: "owner/name"} | {owner: "name"} → 204   not in this person's feed or suggestions again;
    again is the same. 400 for neither or both, 404 for one they can't see
```

The feed, its suggestions and hiding are a person's (their own token or session): 401 without one, 403
`not_a_person` for the admin token, an org's, an agent's or a review app's.

## Repos

```
Repo = {
  id, owner, owner_kind: "user" | "org" /* the owner's kind */, name, full_name /* "owner/name" */, description: string | null,
  visibility: "public" | "private",
  source: "native" | "github" | "gitlab" | "bitbucket" | "bitbucket-dc" | "gitea" | "azure" | "git" /* the host it's connected to */, default_branch,
  head: cs id | null, head_git: sha | null, generation, created_at, updated_at,
  land_policy: "post_merge" | "queue" /* "required_checks" is accepted as an old name for "queue" */,
  required_checks: string[] /* checks every change must have passed before it's queued: roll's own check when roll runs one, an outside report only for a check roll doesn't run */,
  land_methods: ("rebase" | "squash")[] /* how its pull requests may land (GitHub's merge methods), at least one */,
  default_land_method: "rebase" | "squash" /* the one they land by unless they chose another of land_methods */,
  clone_url /* https://roll.sh/owner/name.git */, web_url /* https://roll.sh/owner/name */,
  remote: null | Remote /* where else it's kept, for every connected repo (GitHub's App too): read this */,
  github: null | {installation_id, owner, repo, url,  /* the GitHub App's link, as before `remote`; kept until clients read `remote` */
                  default_branch_protected: bool | null,
                  repository_id?: number, repository_owner_id?: number /* GitHub's ids, kept when connected
                    (or from a delivery of the link's installation); absent on links from before */,
                  mirror: {state: "ok" | "pending" | "error" | "paused", last_push_at: number | null,
                           behind: number, error: string | null}},
  import: null | {state: "importing" | "done" | "error", commits, total: number | null, error: string | null},
  languages: {[name: string]: number /* bytes */},
  readme: string | null /* path of the README at head, if any: .github/'s, else the root's, else docs/'s (GitHub's order) */,
  stats: {merges_today, merges_per_s, queue_depth, changesets, open_changes, open_work, contributors,
          merges_daily: number[] /* 30 daily counts, oldest first */,
          queue_batch: number /* changes in the merge queue's batch being tested now; 0 when none */},
  stars_count: number /* how many people starred it */,
  viewer_starred: boolean /* the caller did; false for anyone who isn't a person */,
  topics: string[] /* what it's filed under, sorted */
}
Remote = {kind: "github" | "gitlab" | "bitbucket" | "bitbucket-dc" | "gitea" | "azure" | "git",
          connection: string | null /* the owner's host connection (hc_…); null for a plain git remote and for GitHub's App */,
          base_url /* the host's web address, or a plain remote's origin */, path /* on the host: group/sub/project */,
          id: string | null /* the host's own id for the repository: a rename never hands it to someone else */,
          web_url /* "" when the host names no http(s) address */, clone_url /* without credentials */,
          mirror: {state: "ok" | "pending" | "error" | "paused", last_push_at: number | null, behind: number, error: string | null},
          remote_head: sha | null /* the host's default branch as last seen */, connected: bool, private: bool | null,
          default_branch_protected: bool | null, hook_id: string | null /* roll's webhook on the host; null: roll polls */,
          catching_up: string | null /* set while roll is still reading the host's merge requests and issues: a look reads
            at most a budget of them, page by page, and the next goes on from the host's cursor */,
          notes?: string[] /* what roll couldn't do on the host that a person should know, by merge request ("#12: roll's approval on
            Gitea could not be withdrawn: …"); absent when none */,
          product?: "gitea" | "forgejo" /* which product a gitea-kind host is, as its connection learned; absent when unknown */,
          installation_id?: number /* GitHub only */}
GET    /v1/code/repos?owner=&topic= → Repo[]    `topic`: only the repos filed under it (any case; a word that isn't a
       topic lists nothing), among the ones the caller reads
POST   /v1/code/repos {owner, name, description?, visibility?, default_branch?, source} → Repo   409 name taken, or the old name of a renamed repo a project's required previews rules hold (the error names it); a GitHub source needs the admin token, or the owner's own GitHub authorization (see GitHub); a host or git source needs someone who manages the owner (see Hosts). A bot's turn (bots.md §4.5) makes only an empty repo: `owner` left out is the turn's own space (its subject's repo's owner, its chat's repo's or chosen place, its person's own space for a personal bot); naming the other space, an org bot's chat with no place yet, or a turn holding outside text (its row or its token's live flow-guard mark), answers 202 `{approval: BotRequest}` (`place: {what, ask, visibility}`, options `space:<owner>` and `decline`), made as the person on their answer, which the card keeps (`answer.place`: `{made}` or `{error, code}`); 403 `not_your_space` (an org other than the bot's own, or than one its person is in for a personal bot), `personal_bots_off`, `personal_work_off`, `beyond_your_rights`. Private unless `visibility` is `"public"`; a `visibility` that isn't `"public"` or `"private"` is a 400 here and for anyone's call. The bot keeps write access to what it made only where `PUT …/access` would allow it (an org's bot: its own org's repos).
GET    /v1/code/repos/{owner}/{repo} → Repo     an old name answers 301 with Location and {redirect: "owner/new"} (404 to callers who can't read the repo)
PATCH  /v1/code/repos/{owner}/{repo} {name?, description?, visibility?, land_policy?, required_checks?, default_branch?,
                                      topics?: string[], land_methods?, default_land_method?} → Repo
       409 when `name` is taken, as for POST. `land_methods`: `rebase`, `squash` or both (400 for none or another
       word); a default it leaves out becomes the one left, and `default_land_method` must be one of them (400). `topics` replaces the repo's topics (`[]` clears them): 20 at most, each
       1 to 35 of `a-z`, `0-9` and `-`, not starting with `-`; they're lowercased and kept once each. Anything else
       is a 400 that changes nothing of the patch
DELETE /v1/code/repos/{owner}/{repo} → 204
POST   /v1/code/repos/{owner}/{repo}/transfer {owner} → Repo   the repo moves to another owner (an org, docs/orgs.md): who
       manages both owners (403 otherwise, to who only has `admin` on the org's repos, and to agent tokens), 400 no `owner`, 404 no such owner, 409 the name is taken there;
       the old name answers 301 as a rename's does. Its history, changes and work items go with it
PUT    /v1/code/repos/{owner}/{repo}/star → 204        the caller stars the repo; again is the same
DELETE /v1/code/repos/{owner}/{repo}/star → 204        and unstars it; not starred is the same
GET    /v1/code/repos/{owner}/{repo}/stargazers → {items: Owner[]}   who starred it, newest first, 100 at most:
       for whoever reads the repo (404 otherwise)
GET    /v1/code/owners/{owner}/starred → {items: Repo[]}   the repos that owner starred, newest star first, 100 at most
       **Stars** are a person's: their own token or session (401 without one; 403 `not_a_person` for the admin token, an org's
       token, an agent's or a review app's), on a repo they read (404 otherwise). `starred` answers everyone, with
       only the repos its caller reads: a private repo someone starred is left out as if it weren't starred, and
       out of a profile's `stars`. Both look through the owner's 1,000 newest stars. A repo's stars go when it's
       deleted, a person's when their owner is. Every `Repo`, alone or in a list, carries `stars_count` and
       `viewer_starred`
GET    /v1/code/search?q=&kinds=&limit= → {results: [{id /* chg_… | wi_… */, title, url, kind: "change" | "work_item", repo, number, state,
                                               text /* a snippet */, outside, updated_at}
                                             | {id /* f.… */, title, url, kind: "file", repo, path, line, text /* the line */, outside: false}],
                                    skipped? /* with files */: [{repo, why: "limit" | "timeout" | "unavailable" | "indexing" | "off" | "error"}]}
       changes and work items whose title or text holds `q` (1-200 characters, any case), in the caller's own
       repos only (an owner's token: its owner's; a review app's: where it's installed; admin: every repo), most
       recently updated first (`limit` 1-50, default 20); a scoped token keeps only its repos' results.
       `kinds` (comma-separated `changes`, `work`, `files`; default `changes,work`): `files` adds files whose content
       holds `q` (3+ characters) from each repo's index on its owner (the 200 most recently changed repos, 5 matches
       each, 1 s each, 3 s in all), interleaved by repo; a repo not searched, or out of time with nothing found, is in `skipped`.
       roll's `search` tool (ChatGPT's deep research); docs/code/search.md
GET    /v1/code/documents/{id} → {id, title, text, url, metadata: {kind, repo, number, state, author?, branch?,
                                   work_item?, labels?, priority?, changes?, github_url?}, repo, outside}
       one change or work item of the caller's own repos, in full, or a file match (`f.…`): up to 400 lines around
       it at the revision searched, metadata {kind: "file", repo, path, rev, line, from, to, lines}; 404 for
       anything else. roll's `fetch` tool
```

## Reading code

```
GET /clone-snapshot → null | {generation, default_branch, head: sha, hash: sha,
      pack: {url, bytes, sha256}, idx: {url, bytes, sha256}}
     Read access, including a live one-repo machine grant. Private, no-store.
     URLs are paths on this API origin. Authenticate every GET as for the manifest.
     hash is the Git pack name without pack- or an extension. Both SHA-256 digests are hex.
     Seed origin’s default branch at head. Fetch for subsequent changes. null means use
     smart HTTP (including no ready generation, deleted or rewritten history).
GET /v1/code/clone-files/{owner}/{repo}/{generation}/{file} → binary pack or idx
     Same repo read check on every request. Only the current default branch generation
     is available. A stale generation, an unknown file or rewritten history gives 404.
     Accept-Ranges: bytes, one range (206 with Content-Range, 416 past EOF), or 200
     for the whole file. ETag is the quoted SHA-256. A public file with matching
     If-None-Match returns 304. All downloads are private, no-store to clients.
GET /refs?at=&within= → [{name /* "main" */, changeset, git: sha | null}]
     at: only the refs at these changesets (cs_… ids, comma-separated, 200 at most; 400 past that): a history page's marks
     within: only the refs whose name is this path or a prefix of it at a `/` (a tag's name is `refs/tags/…`):
       which branch a pasted `/tree/feature/login/src` names, at any depth
GET /landings?after=&limit=&latest= → {events: [/* a `landed` event's data */ & {seq, at, kind: "landed"}], next}
     what landed on the repo after a place in the land log, oldest first (`limit` 1-500, default 100);
     `next` is past everything read (other repos' landings too); `latest=1` answers no events and the
     newest place (400 with `after`). MCP Events' `code.landed` reads it.
GET /tree/{rev}/{*path}?fold= → {rev, changeset, path,
      entries: [{name, path, kind: "file" | "dir" | "symlink" | "submodule", mode /* "100644" */, size: number | null,
                 last_change: null | {changeset, message, time},
                 fold?: string /* with ?fold=1: a folder holding only a folder (and so on, 8 deep): the path past it,
                   "main/java" (the first 50 folders) */,
                 submodule?: {commit /* the git commit it pins */, url: string | null /* https://host/path from the root's
                   .gitmodules (an https, ssh or git@host: address; a relative one, ../lib, as the roll repo beside this
                   one; null for any other) */, at: string | null /* its page at `commit`, as its host writes it: GitHub's
                   and roll's /tree/<sha>, GitLab's /-/tree/<sha>, Bitbucket's /src/<sha>/, Gitea's and Forgejo's
                   /src/commit/<sha>, Azure DevOps' ?version=GC<sha>; null for a host roll can't tell (link `url`) */}}],
      last_change_limit: null | "entries" /* a folder of more than 200: none looked up */ | "history" /* some
      changed before the newest 5,000 changesets the scan reads: theirs are null */ | "busy" /* no place ("Places", below) to
      look past the newest 1,000 just now: theirs are null */}
GET /paths/{rev} → {changeset, paths: string[] /* every file path, for the file finder */, truncated: bool /* capped at 50k */}
GET /blob/{rev}/{*path} → raw bytes (Content-Type sniffed; X-Roll-Changeset header). `HEAD` answers the same headers
    without reading the file (Content-Length its size, Content-Type by its name): the dashboard asks before it downloads
     Range: bytes=… → 206 with that part (Content-Range; 416 past the end; If-Range with another ETag: the whole file); Accept-Ranges: bytes on every answer
     A file over 64 KiB, and the list of a folder of more than some 1,500 entries, take room on the node until they're sent
     (docs/cloud/README.md, "What requests take of a node"): 503 with Retry-After when there's none for 5 s; 413 `file_too_long` (over
     128 MiB; without a sign-in over 100) and `folder_too_long` (some 200,000 entries): clone it. One account has 256 MiB at a time, a
     file counting twice while it's read: two of more than 86 MiB each at once don't fit, and the second is a 503 (an org's token is
     one account: jobs that run side by side share it). While others wait, a client that takes nothing for two minutes, or less than
     8 KiB/s (64 KiB/s of a file over 4 MiB), is cut off: the body ends before its Content-Length.
GET /archive/{rev}.zip | /archive/{rev}.tar.gz → the files at rev under `<repo>-<rev>/` (a download: Content-Disposition;
     streamed as it's built; submodules have no files, symlinks stay symlinks, a path with an empty, `.` or `..` part
     is left out); past 100,000 files or 2 GiB, 413 `archive_too_large` (clone it); 404 for a rev that isn't one;
     429 with `Retry-After` past 8 being built on a node or the caller's stream slots (each download takes one, as an
     event stream does); a client that takes nothing for 30 s ends its download
GET /readme/{rev}?path= → {path, html /* rendered GitHub-flavoured markdown (alerts too: div.markdown-alert; math as MathML; `:emoji:` shortcodes as emoji), sanitized (classes only markdown-alert* and a code block's language-*), relative links rewritten to roll.sh; no path: .github/'s README, else the root's, else docs/'s (GitHub's order) */}
GET /notebook/{rev}?path= → {path, cells: [string | null]}
     a Jupyter notebook's markdown cells rendered as a README is (math as MathML, `$…$`, `$$…$$` and ```math,
     as GitHub writes it; pictures beside it and attached ones, `attachment:` as checked base64 `data:` images):
     one entry per cell the dashboard shows (each object among the first 2,000), null for the others;
     400 without a path, 404 for a file that isn't a notebook or is over 10 MB
GET /log?rev=&path=&author=&q=&since=&until=&follow=&limit=&cursor= → {items: (ChangesetSummary & {path?})[], cursor: string | null, cursor_path?}
     follow=1 (path a file): past the changeset that added it, the file it was renamed from (the same bytes and kind
     deleted there, else, a regular file, the one deleted there sharing the most of its lines when that's at least
     half of the larger, git log --follow's similarity: of 8 at most, the same name first, then extension, each 1 MB
     at most and not binary); an item where it had another name has path, and cursor_path is the name the next page
     goes on with (send it as path with the cursor). A page follows 4 renames with edits at most (its cursor goes on).
     author: the author's name or email holds it, or it's the handle (`@` or not) of the person who made it (Author, below); q: the message holds it (any case); since/until: authored at or
     after / before (unix seconds). A page reads at most 20,000 changesets: cursor is where the next one starts whenever
     history goes on, so a page shorter than limit with a cursor stopped there (the filters matched nothing more in it).
     Past the first 1,000 it takes a place ("Places", below).
GET /blame/{rev}/{*path} → {rev /* as asked */, changeset /* resolved */, path, lines, complete: bool, binary: bool,
      ranges: [{start, end /* 1-based, inclusive */, changeset, git_commit: sha | null, author: Author,
                time, message /* first line */, before: id | null, before_path: string | null}]}
      first-parent history (`git blame --first-parent`); `before` is the range's changeset's first parent when
      the file was there or where the changeset moved it from (an exact rename: `before_path` is its name there); null where
      the changeset added the file; `complete: false` when the walk stopped early (2,000
      changesets touching the file, or 8 seconds), with the remaining lines given to the oldest changeset reached; binary
      files and files over 1 MiB come back `binary: true` with no ranges; 404 for a missing file or revision.
GET /changesets/{id} → Changeset
GET /compare/{base}...{head} → {base, head, merge_base: id | null, merge_base_missing: "unrelated" | "too_far" | null, behind: number | null,
      changesets: ChangesetSummary[], changesets_truncated: bool, files: FileDiff[], files_total, files_truncated: bool}
      what head did since it left base (GitHub's three-dot compare): `changesets` are head's first-parent
      line down to base's history (250 at most, `changesets_truncated` past that), and `files` are head's
      tree against `merge_base`, the newest changeset both have (the first 1,000; `files_total` counts
      them all). Where they meet is one walk down both histories in generation order, at most 5,000 of
      head's own changesets and 200,000 in all: with no common history (`merge_base_missing:
      "unrelated"`) or none found within that (`"too_far"`), `merge_base` is null and `files` are
      against base's tree. `behind` counts base's changesets head lacks (null past the walk).
      503 with `Retry-After` while the server is busy with other large diffs (`/changesets/{id}` too).
GET /compare/{base}..{head} → the same, with `files` base's tree against head's (two dots: an interdiff)
GET /compare/{spec}?format=diff → text/plain: each file's unified diff after a `diff --git a/… b/…` line (a rename's
      `similarity index 100%`, `rename from`/`rename to`, and `old mode`/`new mode` when it changed); `X-Roll-Files-Total`
      counts every file, and a compare past its 1,000 ends with `# roll: N more changed files aren't in this diff …`

A read at a revision someone who can't push wrote says so for MCP's lockdown. Such a revision is
one recorded where it came in (`outside_changesets`): every commit a fork's pull request brought
from GitHub, an untrusted change's own writes, and the queue's tips built on one. Earlier
revisions stay recorded; one that has since landed on the default branch doesn't count. The
answer and its `entries`, `files`, `matches` and `statuses` carry `outside: true` (and a
`/documents/{id}` file match, and a compare whose base or head is one), and so do the `items`, `ranges`
and `changesets` that aren't on the default branch; `/blob` and `?format=diff` answer an
`x-roll-outside: true` header. A team's own branches and changes don't.

ChangesetSummary = {id, git_commit: sha | null, generation, parents: string[],
                    author: Author, message, files_changed,
                    message_cut?: true /* in a list (the log, a compare): the message is longer than 64 KiB; the changeset has all of it */}
Author = {name, email, time, handle? /* the roll person whose address it is, where they have a hand in the repo: they can work in it, or
          landed, opened or reviewed something there. Their account's address, their linked GitHub or Google account's, GitHub's private
          one, or roll's `<handle>@users.roll.sh`. A commit says any address it likes: it's who it says it's by, never proof. In a log,
          a changeset, a compare and a blame */}
Changeset = ChangesetSummary & {committer: Author, files: FileDiff[],
            change?: {number, title, outside} | null /* GET /changesets/{id}: the change it landed as, where one did (a pull request a host merged: the one whose head it is); outside: an outsider's title (lockdown) */}
FileDiff = {path, old_path: string | null /* a renamed file's old name */, change: "added" | "modified" | "deleted" | "renamed" /* the
            same bytes under a new name (git's exact rename: the same kind of file, the same name first, never an
      empty one): one entry, patch ""; or a regular file with half its lines kept (git's 50% similarity: the most
      similar pairs first, files of 1 MB at most and not binary, 400 pairs compared at most): one entry, its patch
      the old file's against the new one's */,
            mode: string | null, old_mode: string | null, binary: bool,
            additions, deletions, patch: string | null /* unified diff; null for a binary file and one too large to
      show: over the size limit, or over 20,000 lines removed and added together in it, or left once the
      answer's files took 10 s to compare. A renamed file's is "" when only its name changed */}
```

### Places

Work that may take long and that anybody may ask for has places on the node: 4 for looking through a repo (`/log` past its first 1,000
changesets, `/paths`, a `/compare` whose common base is further than 1,000 changesets away, a comment on the old side of a change that's as far from it, and the last changes in `/tree` past the newest 1,000) and 4 for code searches (`/search`, and each repo's part of
`/v1/code/search` with files), and 3 for what takes seconds for one answer: a `/blame`, and a `/ci/estimate` that isn't kept. Whoever asks has 2 of each at most, of the last kind 1: an account (a token counts for its owner; the operator by address), or without one an address (an IPv6 /48),
and the last free one goes to somebody who has none. All without an account leave one free. Others wait in order, 32 of one caller's at most. After 5 seconds without a place, or where that many wait
already, the answer is a 429 with `code: "busy"` and `Retry-After`: ask again then. Within the first 1,000 a `/log` with a path or a filter takes turns
with others, as many at once as the node has processors: only who has 32 waiting already, or finds 1,000 of everybody's, hears a 429. (`/tree` waits a second, and answers without what's missing;
`/v1/code/search` names the repo in `skipped` as `unavailable`.)

## Saved replies

A person's own canned comments (GitHub's saved replies), picked into any comment box: theirs alone,
in their own session (403 `not_a_person` for any token).

```
GET    /v1/code/me/saved-replies → {id, title, body, created_at, updated_at}[]    by title
POST   /v1/code/me/saved-replies {title /* 1-100 */, body /* 1-10,000 */} → 201 {…}    422 past 100
PATCH  /v1/code/me/saved-replies/{id} {title?, body?} → {…}    404 for one that isn't theirs
DELETE /v1/code/me/saved-replies/{id} → 204
```

## Collaborators

Paths under `/v1/code/repos/{owner}/{repo}` (docs/code/collaborators.md). A collaborator is a
person given `read` or `write` (never admin: the repo's settings stay its owner's) on one repo once
they accept its admins' invitation;
it's carried by their signed-in session (never an owner token, a bot's or an agent's), looked up
on every request, and taken back at once. It never reaches the owner (tokens, billing, bots,
packages). An organisation stands there too: everybody in it has the level while they're in it.

```
GET    /collaborators → {name, kind: "user" | "org", display_name, permission, state: "invited" | "accepted", invited_by, created_at,
       accepted_at}[]    whoever writes the repo; an invitation a week old is left out
PUT    /collaborators/{name} {permission?: "read" | "write" /* write */} → {name, permission, state}
       the repo's admins in their own session (403 otherwise; `not_a_person` for any token); a person or an org (400
       for a bot, nobody, or its owner); invites them, or changes an accepted one's level; an org the caller is in
       (403 for another) has it at once, `accepted`; audited; 409
       `recently_declined` (30 days), 422 past 1,000 a repo, 429 `too_many_invitations` (50 waiting for one person,
       50 sent a day)
DELETE /collaborators/{name} → 204    an admin takes them (or the invitation) off, or the person leaves, or an
       owner or admin of the org takes it out of it (their own session; any miss is the 404 of a repo they can't
       see); audited
POST   /collaborators/{name}/accept → {repo, permission, state}    the invited person themselves (403 `not_a_person`
       for a token with no person, 404 for anyone else and for no invitation or one a week old)
POST   /collaborators/{name}/decline → 204    the same; the repo doesn't ask them again for 30 days
GET    /v1/code/me/invitations → {repo, permission, invited_by, created_at, expires_at}[]    the signed-in person's
       pending invitations, newest first ([] for anyone else)
```

## Milestones

Paths under `/v1/code/repos/{owner}/{repo}`. A milestone (GitHub's) is a repo's named goal, with an
optional due date, that issues and pull requests are put in (`PATCH /work/{id}` and
`PATCH /changes/{id}` `milestone`: its number). Anyone who reads the repo reads them; its writers make,
change, close and delete them. Numbers count up in the repo and aren't given again. MCP:
`list_milestones`, `create_milestone`, `update_milestone`.

```
Milestone {number, title, description, due_on: "YYYY-MM-DD" | null, state: "open" | "closed",
           open_issues, closed_issues /* done or closed */, open_changes, closed_changes /* landed or closed */,
           created_at, updated_at, closed_at: number | null /* unix seconds */}
GET    /milestones?state= → Milestone[]    open (the default): soonest due first, undated last; closed: the latest
       closed first; all: open, then closed; 400 for another state
POST   /milestones {title, description?, due_on?} → 201 Milestone    open, numbered next; a title 1-255 characters, one
       per repo in any case (409 `milestone_exists`); a description at most 10,000 characters; due_on a real day (400
       otherwise; a time after it is dropped); 422 `too_many_milestones` past 500 a repo
GET    /milestones/{number} → Milestone
PATCH  /milestones/{number} {title?, description?, due_on?: string | null, state?: "open" | "closed"} → Milestone
       read and written in one write; closing dates it (`closed_at`), reopening clears that
DELETE /milestones/{number} → 204    its issues and pull requests are in none after
```

## Releases

Paths under `/v1/code/repos/{owner}/{repo}`. A release (GitHub's) is a tag with a title and notes;
its downloads are the archives of its tag (`/archive/{tag}.zip`, `.tar.gz`). Anyone who reads the
repo reads published releases; its writers also read drafts, and make, change and delete releases
(a bot never does: `403 bot_release`, as it pushes no tag). Deleting a release keeps its tag. A
draft makes no tag: it remembers where (`target`) and makes it when it's published, so a draft
announces nothing. A tag a release makes (or takes back) is a `push` event, as a git push of it is. MCP: `list_releases`, `create_release`.

```
GET    /releases?before=&limit= → Release[] newest first (made); drafts for writers only; `before` the
       last release seen (its id; 400 for one that isn't the repo's), `limit` 1-100 (30)
GET    /releases/latest → Release: the newest published that isn't a prerelease; 404 when none
GET    /releases/tags/{*tag} → Release; 404 for none (a draft, for a reader)
POST   /releases/notes {tag, target?, previous?} → {name, body} (writers; nothing stored): notes as GitHub generates
       them, in markdown: the pull requests landed in first-parent history from the tag (or where it would be made,
       `target`, the default branch) back to `previous`'s tag (the nearest published release in that history other
       than `tag`'s, so a hotfix branch's release isn't taken; 404 for a tag that isn't one, 422 `not_an_ancestor` for
       one outside the history), newest first with who landed each; then what landed without one (at most 50
       named); the people whose first pull request it is; the range. At most 1,000 changesets, saying so when no
       earlier release is among them
GET    /releases/watch → {watching} · PUT → 204 · DELETE → 204: the signed-in person watching the repo's releases
       (GitHub's Watch → Releases; anyone who reads the repo; 403 `not_a_person` for a token that isn't a person's).
       Each release published (made so, or a draft published) writes a `released` inbox row, its subject the
       release, to each watcher who reads the repo then, never to whoever published it: the 1,000 newest who do (one
       who no longer reads it takes no one's place). Deleting the release, or making it a draft again, takes the rows
POST   /releases {tag, target?: rev /* where a new tag is made: the default branch */, name?, body?,
       draft?, prerelease?} → 201 Release (writers). A tag that doesn't exist is made at `target`
       (404 for a target that isn't one; a draft only remembers it); one that does stays where it is
       (409 `tag_exists` for a `target` elsewhere). A tag this request made goes again when its
       release isn't stored (another release of the tag won). 400 for a name git refuses (`git check-ref-format`, at most 200), a
       title past 200 or notes past 125,000 characters; 409 `release_exists` for a tag with one
PATCH  /releases/{id} {name?, body?, draft?, prerelease?} → Release (writers); publishing a draft dates
       it (`published_at`) and makes its tag at its `target` when the tag still doesn't exist; making
       one a draft again undates it. Read and written in one transaction: 404 for a release deleted
       meanwhile
DELETE /releases/{id} → 204 (writers): the release and its files, never its tag
POST   /releases/{id}/assets?name=&replaces=&key= <the file's bytes> → 201 Asset (writers, never a bot): a file of the release
       (GitHub's release assets), streamed to object storage as it comes, its `Content-Type` kept (else
       application/octet-stream). `replaces` (a file of the release of this name, by id): the old one stays
       downloadable while this goes up and counts for neither the name nor the limits, then this takes its place
       in one write and the old one's bytes go (no moment without the file, nothing left over). `key` (the
       client's own, 1-100 letters, digits, `-` or `_`): the same request sent again after its answer was lost
       answers the file it stored (201), not a 409; 400 for a name with `/`, `\`, `:`, a control character, past 255, a Windows device name
       (`CON`, `nul.txt`) or ending in a dot or space (a download is saved under it); 409
       `asset_exists` for a name the release has; 413 `asset_too_large` past 2 GiB (refused before the bytes when
       `Content-Length` says so, as is a `repo_assets_full` it would cause), `repo_assets_full` past 10 GiB of
       the repo's release files together; 422 `too_many_assets` past 100 (each checked again as it's stored); 429 past
       the caller's stream slots (an upload takes one); a download's `Content-Disposition` carries `filename*` (UTF-8)
GET    /releases/{id}/assets/{asset} → the file (a download: `Content-Disposition`; a draft's only for writers);
       each one served whole counts in `downloads` (never a HEAD, which answers the headers alone, or a part). `ETag` is its SHA-256 (its id for a file kept before
       roll took one): `If-None-Match` → 304; one `Range: bytes=` → 206 with `Content-Range` (416 past the end; several
       ranges, or an `If-Range` naming another file, → the whole file), so a broken download resumes. A file's row comes before its bytes ('uploading', holding its name and
       its place in the limits) and goes after them ('deleting', its name and place freed at once); at the repo's
       next upload the sweep finishes every 'deleting' row (a delete that failed is tried again) and takes an
       'uploading' one an hour old whose upload isn't live, each with its object, so no object outlives its row
GET    /releases/download/{tag}/{name} → the file named `name` of the release tagged `tag` (GitHub's link that stays
       the same; a tag may hold `/`, a name never does), served as above; 404 for none (a draft's, for a reader)
GET    /releases/latest/download/{name} → the latest release's file named `name`, served as above; 404 for none
POST   /releases/{id}/assets/uploads?name=&size=&part_size=&content_type=&replaces= → 201 {id, name, size, part_size, parts} (writers, never a
       bot): a file whose bytes come in parts, each its own request (api.roll.sh sits behind Cloudflare's 100 MB request
       limit), its type `content_type` (else the request's). Its row is made at once, holding the name and `size` in the limits (the same refusals as an upload's);
       `part_size` at most 64 MiB (the default), at most 10,000 parts; 400 otherwise
PUT    /releases/{id}/assets/{asset}/parts/{n} <the part's bytes> → 204: part `n` (from 0), exactly `part_size` bytes
       (the last what's left; 400 for another length or a part past the last); sending one again replaces it. Each
       renews the file's hour before the sweep may take it; 404 for a file no longer going up (deleted meanwhile)
POST   /releases/{id}/assets/{asset}/complete → 201 Asset: every part there at its length (409 `parts_missing` naming
       the rest), none still going up (409 `parts_in_flight`: a part's retry racing its first try), its SHA-256 taken
       (carried part to part when they came in order and one at a time; read once otherwise), and it's listed and
       served (whole, or a range across its parts). It's 'completing' meanwhile, so no part is stored once it's
       ready; a refusal puts it back to going up
PATCH  /releases/{id}/assets/{asset} {name} → Asset (writers, never a bot): a file renamed (GitHub's asset name); its
       bytes, digest and downloads stay, its link follows the name; 400 for a name a release can't hold, 409
       `asset_exists` for one another of its files has
DELETE /releases/{id}/assets/{asset} → 204 (writers, never a bot); a file still going up may go too (an upload
       cancelled: its name is free at once)

Asset = {id /* ras_… */, name, size, content_type, downloads, created_at,
         digest: "sha256:<hex>" | null /* the bytes' SHA-256, taken as they came; null for one kept before */}
Release = {id /* rel_… */, tag, name /* the tag when it has no title */, body /* markdown */, draft,
           prerelease, latest: bool, author: {name, display_name} | null /* who made it */,
           changeset: string | null /* its tag's now; null once the tag is gone, or a draft's before it's made */,
           git: sha | null, target: string | null /* a draft's: where its tag is made when published */,
           assets: Asset[] /* oldest first */,
           created_at, published_at: number | null /* null for a draft */,
           previous?: string | null /* on reads: the release before it as its notes take it, the nearest published one
                                     in its tag's first-parent history (1,000 changesets back); null without one */}
```

## Writing and landing

```
POST /changesets {base, message, author?: {name, email}, files: {path: {content?: string, content_b64?: string, delete?: true, mode?: "100644" | "100755" | "120000"}}} → Changeset
     at most 10,000 files and 32 MiB a file; request bodies up to 64 MiB. 201 once it's written: while the
     server is busy with other large diffs its files' `patch` is null (`GET /changesets/{id}` has them)
POST /land  {base, message, files…, ref?, bypass?} | {changeset, ref?, bypass?} →     ref defaults to the default branch
     200 {status: "landed", changeset, git_commit, ref, generation, fast_forward: bool, merged_paths: string[]}
     202 {status: "queued", position, queue_id, change: Change}   land_policy "queue", default branch: the write becomes
          a change (title from the message) in the merge queue. bypass: true (admin token) lands directly, audited; 403 otherwise.
     422 {error, blockers: Blocker[]}                              it can't be queued (see Blocker)
     409 {status: "conflict", error, paths: string[], head, ref,
          conflicts: [{path, kind: "content" | "delete_modify" | "mode" | "file_directory" | "missing"}]}
```

## Changes

```
Check   = {name, status: "queued" | "running" | "success" | "failure" | "cancelled" | "skipped",
           source: "runner" | "external" | "github", url: string | null, summary: string | null,
           started_at: number | null, finished_at: number | null,
           decision?: {kind: "run" | "skipped" | "blocked" | "reused" | "tested_tree" | "deferred" | "removed", reason: string,
                       from?: string /* reused, tested_tree: the changeset whose pass stands (cs_…) */,
                       stage?: "change" | "queue" | "main" /* deferred: who runs it instead; reused: where the pass came from */,
                       retried?: true /* failed, flaky by its history, ran once more */,
                       errored?: true /* roll couldn't run it (its runner, not the check): never a pass, never an excuse */,
                       unrunnable?: true /* its tree's roll.toml asks for what can't run (no such image…): the tree's failure */,
                       run?: number /* its run record (GET …/ci/runs/{run}): the whole log, timings, cost */,
                       from_run?: number /* reused, tested_tree: the run whose pass stands, when known */,
                       from_runner?: string /* reused, tested_tree, a skip since main's last pass: the owner's own runner
                                               (run_…) that pass ran on; absent: roll's own (docs/code/ci-runners.md) */}
             /* roll CI's, on runner checks only (docs/code/ci-decisions.md); a reported check has none */,
           diagnosis?: {what, cause, look_at: [{path, why}] /* 5 at most */, model}
             /* a model's read of a failed runner check on a trusted change, with the owner's reviewer on: advice only */}
Preview = {state: "creating" | "running" | "sleeping" | "failed", url: string | null,
           postgres: {project_id, branch_id} | null, redis: {db_id, parent_id? /* the database it's a copy of, roll code's own previews */} | null,
           error: string | null /* why it failed, with what the app printed last; to who can't write to the repo: "This preview failed. People who can write to the repository see why.", or "Not all of this preview worked. …" while it runs */, created_at,
           environment?: {id /* pv_… */, slug, state /* roll previews' Preview.state */,
                          open?: true /* anybody with its address opens it (access: public). On a public repo, while it isn't, who can't write to the repo reads what its pages say only as that it's so and how many: no flow's why, no text diff's lines, no first or help of a page_a11y issue, pages[].step empty. slower_routes' grew is never there for them */,
                          services: [{name, url, state}], resources: [{kind, parent, ref: string | null, data?: "none" | "masked" | "real" /* what of the parent's data it gets; real: as it is */}],
                          sleeping_usd_month, active_usd_hour, dashboard_url: string | null,
                          github: {comment, status, deployment},
                          head?: string /* the changeset it's for: statuses are about it (after pushes that touched only ignored paths its services run an earlier one) */,
                          schema_changes?: string[] /* "+ …"/"- …": its Postgres schema against the parents'; on a public repo, to who can't write to it, "…" for each value (a default, a check, an enum's labels) */,
                          schema_risks?: string[] /* what in them would hurt production when it lands */,
                          schema_overlaps?: [branch, tables[]][] /* other open changes whose schema changes touch the same tables */,
                          release_checks?: "check" | "required" /* the project's rule for its release at each head */,
                          rehearsal?: {ok: boolean | null, error?} /* its release rehearsed on today's data at its head (ok null while it waits) */,
                          screenshot_url?: string /* a public preview's screenshot, signed and expiring */,
                          diff_url?: string /* the same for where it differs from the default branch's, when it does */,
                          expires_at?: number /* ms: when it goes (its TTL, or a keep, running out), once a day away */,
                          browser_checks?: [{service, name, state}] /* production's browser checks on this head: pending, passed or failed */,
                          browser_checks_read?: true /* they were read at this head (absent: not yet, which a required rule waits for; read and empty: production has none) */,
                          served_secrets?: [{key, path}] /* its secret values its pages serve: names and where, never values; on a public repo, to who can't write to it, both empty */,
                          skipped?: {pages, stories, first_stories} /* what its screenshot run left out: pages past a run's ten, stories it didn't take (ids are its code's) */,
                          browser_checks_rule?: "check" | "required" /* the project's rule: the roll/browser-checks status; required also a blocker */,
                          sign_off?: {state: 'pending' | 'nobody' | 'waiting' | 'signed', required: boolean, head, signed?: string[], waiting?: string[]} /* the project's sign_off rule (roll previews' "A sign-off from the people you name"): the roll/sign-off status, who signed off on its preview at head and who is still asked, by roll handle */,
                          open_notes?: {required: boolean, open: number, outside: number} /* the project's notes rule: the roll/notes status, pending while open > 0; required also a blocker; outside: of them, from outside the team */,
                          with?: [{services: string[], change, head, url?}] /* the changes the project's other repos run at in it (`@roll preview with acme/api#481`): the services that run it, the change as it's called (`acme/api#481`), its head, where it's shown */,
                          earlier?: [{service, head, url, own_data}] /* earlier pushes still reachable, newest first; own_data: on its own copy of the data, as its head left it (else the preview's) */,
                          visual_change?: {since, percent, phone_percent?} /* how much the first service's page changed since the screenshot at an earlier head */,
                          page_speed?: {ttfb_ms, fcp_ms: number | null, load_ms, bytes, before_load_ms: number | null} /* how fast that page loaded, timed with its screenshot */,
                          page_health?: {errors, first_error: string | null, failed, first_failed: string | null} /* what went wrong while it loaded: the page's own words, untrusted */,
                          page_a11y?: {issues: [{kind: "images" | "fields" | "buttons" | "links", count, first: string | null}], lang: bool, title: bool} /* what a screen reader can't name there; first is the page's markup, untrusted */,
                          base_change?: {branch, percent, phone_percent: number | null, head?: string | null, load_ms?: number, a11y_added?: number, errors_added?: number, text?: TextDiff, links_added?: number, seo_added?: number, api?: TextDiff /* its API operations against the branch's */, api_breaking?: string[] /* what it breaks inside the operations both keep */, endpoints?: {path, ms, status, main_ms: number | null, slower, shape_changes?: {path, main, now: string | null}[]}[] /* checks.endpoints' times against the branch's */} /* how much the page differs from the preview it's compared with: the project's preview of the default branch, or of the change's `base_branch` when the project has one (`branch` says which) */,
                          base_branch?: string /* the branch its change is into, when that isn't the default branch (Change.base_branch): the comment says which branch's preview it was compared with */,
                          pages?: [{path, errors, percent: number | null, base_percent: number | null}] /* the project's other pages (checks.pages): errors while each loaded, its change since the push before, against the default branch */,
                          speed_budget?: {load_ms, bytes} /* the project's checks.budget (0: no limit), for roll/speed */,
                          visual_review?: {state: 'unchanged' | 'changed' | 'accepted' | 'refused' /* refused: by is who, reason why; roll/visual fails */, branch, percent, by: string | null, required, head?, pages?: {path /* '': the first page; 'stories:untaken': the stories below */, percent, by: string | null, failed? /* a flow's checkpoint under review because its flow failed there where main's same steps didn't: "step 4: click #pay: nothing matched" */}[] /* each page that differs, accepted per page */, untaken? /* stories the change touched its preview's run didn't take: under review until accepted as not taken */, flows?: {name, engine? /* 'firefox' | 'webkit' | 'webkit-phone': its replay in that engine (checks.flow_browsers; webkit-phone is WebKit at a phone's size), a result of its own; none: Chromium's */, state: 'passed' | 'failed' | 'broken_on_main' | 'needs_sign_in' /* stops at a sign-in the same way on main, its service's flows signed out (checks.logins): holds nothing */ | 'stopped' | 'flaky', step?, why?, sign_in? /* needs_sign_in: the service */, quarantined? /* [flaky, runs]: in quarantine in its engine, flaky on main lately; it runs and reports, never held */, retried? /* its first try failed on timing and it was replayed once more: "step 3: its 20 s were up" */, steady_on_main? /* flaky here where main never was: how many of main's runs of its steps there are (5 or more), none flaky; said, never held */, kept_from? /* not replayed at this head (nothing its run starts from changed since it passed there): the head whose result it keeps */, kept_why? /* 'unchanged': nothing its run starts from changed; 'not_its_code': its service was rebuilt, but none of the files the push touches is one its run's flows ran on main (docs/previews.md, "Flows picked by what a change's code reaches") */}[] /* each of the project's flows replayed at its head (docs/previews.md, "A failed flow is its own result"); broken_on_main and flaky (passed on its second try) hold nothing */, engines_missed?: {engine, why: 'copies' | 'broke' | 'out_of_time' | 'nothing_back' | 'own_data'}[] /* the other engines the flows didn't replay in at its head ("Best effort"): said on the comment, never a blocker */} /* the roll/visual status (the project's visual_review; required: a visual blocker too) */,
                          notes?: {path, note, by, crop_url?}[] /* the preview page's open notes, newest first, at most 10; untrusted text; crop_url: a public preview's signed picture of the note's element */, issues?: string[] /* the Linear issues the change names: `ENG-123` in its title, or at the start of its branch's last part (`ada/eng-123-fix`); at most 3 */} /* roll previews (docs/previews.md) */}
Change  = {id, repo_id, repo /* full name */, number /* per-repo, from 1 */, title, body, author,
           bot?: {handle, owner} | {via} | {} /* a bot opened it (docs/code/bots.md §4.3): its handle and owner; a person's own bot
                                                 outside their own space only `via`, its person ("@ana's bot", §4.7); {}: a bot deleted since */,
           state: "open" | "queued" | "landed" | "conflict" | "closed",
           base, head, revision, work_item: string | null, branch: string | null /* git branch it was pushed as */,
           base_branch?: string /* the branch its host's merge request is into, when that isn't the repo's default branch (a stack's
                                   lower branch, a release branch): `base` is where it left that branch, roll never lands it (a
                                   `base_branch` blocker; its host merges it) and its preview compares with that branch's; absent
                                   for one into the default branch, as every change made in roll is (docs/code/hosts.md, "Merge
                                   requests into another branch") */,
           github_pr: number | null, github_url: string | null /* the merge request's number and URL on any host */,
           origin: null | {host: "github" | "gitlab" | "bitbucket" | "bitbucket-dc" | "gitea" | "azure", number, url: string | null,
                    author?: string /* who opened it there, as the host shows the account (Bitbucket's nickname); an account on
                                       that host, never a roll user's, and vouching for nothing in roll; absent until the host
                                       names them, and for a merge request roll opened as its own account */} /* the host's merge request */,
           trusted: bool /* false for a pull request from a fork: no automatic checks or preview */,
           run_approved: bool /* a writer approved running this untrusted change's current head */,
           outside: bool /* !trusted: written by someone outside the repo; MCP's lockdown withholds its text */,
           draft: bool,
           labels: string[] /* a GitHub pull request's, or set with PATCH; roll previews reads "preview" and "no-preview" */,
           checks: Check[], preview: Preview | null,
           preview_teardown?: string /* what the project's teardown said when it failed as the preview went; to who can't write to the repo: "People who can write to the repository see why." */,
           landed_as: string | null, conflict: {paths, head} | null,
           ended_at?: number /* when it landed or was closed (set once as it ends, absent while open and on changes that ended before it was kept) */,
           ended_by?: string /* who closed or landed it by hand, by their name now (absent for an agent, the queue, the server) */,
           queue: QueueInfo | null /* its latest time in the merge queue */,
           blockers: Blocker[] /* why it can't be queued or land right now; [] when it can */,
           notices?: Blocker[] /* what it should know but needn't block on: secret_missing (it reads an environment variable a roll secrets environment doesn't set), secret_unstored (a credential roll secrets doesn't hold, unless roll.toml makes it a blocker); absent when none */,
           review: ReviewSummary /* see Reviews */,
           created_at, updated_at}
Blocker   = {kind: "state" | "draft" | "untrusted" | "checks" | "settings" /* queue repos: the default branch's roll.toml can't be used, the queue holds */
                   | "ci" /* queue repos: roll couldn't run the queue's checks lately; holds the queue, keeps no change out of line */ | "needs_approval" | "needs_codeowner"
                   | "rules_unread" /* what a rule needs couldn't be read (the default branch's .roll/review.yaml or CODEOWNERS, its reviews, who wrote it): the rules aren't known (a direct landing opens a change); try again */ | "secret_unread" /* roll secrets couldn't be asked whether it adds a secret's value; try again. The operator's `bypass` lands over it, audited as `secret_unread_bypass` */ | "paths_unknown" /* its paths aren't known (no merge base within 5,000 of its own commits: too far from the default branch, or an unrelated history that long), while code owners or auto-approval are on; merging the default branch fixes the first */ | "changes_requested"
                   | "unresolved_threads" | "review_pending" | "review_required"
                   | "base_branch" /* a host's merge request into another branch than the default one: roll lands on the default branch only, so its host merges it; no bypass lands over it */
                   | "visual" /* its preview's pages differ from main's, or a flow failed where main's didn't, and nobody accepted them (visual_review = "required") */
                   | "sign_off" /* someone its preview asked hasn't signed off on it at its head, or nobody was asked there yet (roll previews' sign_off = "required"); its own author's never counts */
                   | "bot_authored" /* a bot wrote a changeset of it: a person with write access approves it at its current revision (Bots) */
                   | "secret_leak" /* it adds a roll secrets value; names keys, never values (docs/secrets.md) */
                   | "secret_missing" /* a notice, on a trusted change in a repo that isn't public: it reads an environment variable some roll secrets environment doesn't set (the key only) */
                   | "host_verdict" /* a notice, on a change from a host's merge request: roll's account's approval there couldn't be taken back (why), retried */
                   | "secret_unstored" /* a notice, or a blocker with roll.toml's [secrets] unstored_credentials = "block": it adds a credential
                                          roll secrets doesn't hold (kind, path and line, never the value; the first 20, then one counting the rest);
                                          one its provider said is revoked or invalid (validity.result "invalid") stays a notice */
                   | "strict" /* it touches a path roll.toml's [ci] strict protects, and a check hasn't passed on its head */
                   /* more may come: show unknown kinds by message */,
             message,
             key?: string, environments?: string[] /* secret_leak, secret_missing: the roll secrets key and where */,
             rotate?: {environment, folder}[] /* secret_leak: where a person may rotate the key with roll secrets' rotate route, as themselves (a managed
                                                credential, in a project whose leaks.rotate is off); absent when none (docs/secrets.md "When a value leaks") */,
             path?: string, line?: number, fingerprint?: string /* secret_unstored: where (1-based line) and what .roll/secrets-allow names to keep it */,
             validity?: {fingerprint, result: "live" | "invalid" | "unknown", account?: string, checked_at?: number, rotator?: "aws-iam" | "github-app"}
               /* secret_unstored, with the project's roll secrets validity checks on: whether it works, as its provider answered (a live one is listed first); docs/secrets.md "Is it live?" */}
QueueInfo = {id /* qe_… */, position: number | null /* 1-based while queued; null once it left */,
             lane: "urgent" | "normal", state: EntryState, error: string | null /* why it was ejected: one line */,
             output: string | null /* the failing checks' log tail behind `error`, "<check>:\n<tail>" per check */,
             batch: string | null /* qb_… while being tested */, enqueued_at, enqueued_by: string | null, finished_at: number | null}
EntryState = "waiting" | "testing" | "bisecting" | "landing" | "ejected" | "landed"

A change in the queue has state "queued". Ejected for a conflict: state "conflict" (with `conflict`);
for failing checks or a blocker: back to "open", with `queue.state` "ejected" and `queue.error`.

GET  /v1/code/repos/{owner}/{repo}/changes?state=&before=&q=&author=&label=&review_requested=&draft=&assignee=&milestone=&sort=&direction=&page=&limit= → Change[]    newest first; sort: `created` (its number), `updated` or `comments` (its conversation's), direction `desc` (the default) or `asc`, the number breaking ties; page: from 1 (1-1000), `limit` rows each (`before` pages only newest first: 400 with another order); milestone: in that one (its number; `none`: in none; `*`: in any); state: one or several, comma-separated (`open,queued,conflict`: what's in flight); before: numbered below it (the next page after one ending there); q: the title holds each of its words, any case (at most 200 bytes, the first 10 words); author: by them, any case (roll's author, the account on its host, or the person who opened it); label: with it, any case; review_requested: waiting on that person's review at its head (unfinished request); `@me` in author or review_requested is the caller (a bot's token: its bot; 400 for one that's neither); draft: true only drafts, false none; assignee: assigned to that person (`@me`: the caller; `none`: to nobody); author, label, review_requested and assignee at most 100 bytes; limit 1–200 (200); 400 for another state or limit
POST /v1/code/repos/{owner}/{repo}/changes {title, body?, changeset | (base + message + files), work_item?, author?, draft?} → Change
GET  /v1/code/repos/{owner}/{repo}/changes/{number} → Change
GET  /v1/code/changes/{id} → Change (404 when missing)
GET  /v1/code/changes/{id}/revisions?before= → ChangeRevision[]    newest first, 100 at most; before: numbered below it (the next page). Each push (or revise) is one
GET  /v1/code/changes/{id}/events?after= → ChangeEvent[]    oldest first, 200 at most; after: a `seq` (the next page). What happened to it
     besides its pushes and comments (the dashboard's timeline): its title, draft and labels as they change (by `PATCH`),
     the merge queue (however it was queued: `enqueue`, `land` on a queue repo, a revert; and taken out: `DELETE
     …/enqueue`, the queue ejecting it with `data.reason`, marked draft or closed), closing and reopening; 200 a page
ChangeEvent = {seq, kind /* labeled | unlabeled | renamed | draft | ready | queued | dequeued | closed | reopened | auto_land
                             | retargeted (its host's merge request is into another branch now: data {from, to}, branch names) */, at,
               by?: string /* who did it by hand, by their name now; absent for an agent, the queue, a host */,
               data /* {label} | {from, to} | {lane} | {reason} (the queue took it out) | {on, reason?} (auto_land: turned on or off; reason "conflict") | {} */, outside /* a fork's pull request: MCP's lockdown withholds its text */}
ChangeRevision = {revision /* from 1 */, base, head /* changeset ids: base the change built on, head its tip */, created_at,
                  summary /* the first line of head's message; "" when it can't be read */, outside /* a fork's pull request: MCP's lockdown withholds summary */,
                  by?: {name, agent} /* who pushed it: a person by their roll code name, `agent` when their agent did; absent on the first revision, the server's own and older ones */}
PATCH /v1/code/changes/{id} {title?, body?, draft?, labels?: string[] /* at most 20, 50 characters each */, work_item?, assignee?: string | null, milestone?: number | null} → Change    marking a queued change draft dequeues it; work_item (wi_…, of the change's repo) links it as if it had been opened with it: 409 if it does another item or is landed/closed
      assignee (GitHub's): a person's name, someone who reads the repo (400 otherwise), or null for nobody; `Change.assignee`
      {kind: "person", id, name, display_name}; someone else's assignment writes theirs an `assigned` inbox row, and the
      timeline gets `assigned` {to} / `unassigned` {from}; 403 `cannot_summon` for a bot's token
      milestone: one of the repo's milestones (its number, open or closed; 400 for none), or null; `Change.milestone`
      {number, title}; the timeline gets `demilestoned` / `milestoned` {milestone: its title}
POST /v1/code/changes/{id}/approve-run → Change                       writers; recorded in the audit log (`approve_run`, detail {change, head, via}); 409 when the change moved to another head meanwhile. From a host: GitHub's `roll/approve` check run's Approve and run, and `@roll preview approve` (docs/previews.md, "Forks")
POST /v1/code/changes/{id}/revise {changeset | (base + message + files)} → Change
POST /v1/code/changes/{id}/land {bypass?, lane?, method?: "rebase" | "squash"} → same bodies as /land (409 if landed or closed; 422 with the `base_branch` blocker for a change into another branch than the default one, `bypass` or not: its host merges it)
      `method` (kept as the change's choice for its later landings, the queue's and auto-land's too; 400 for another word,
      400 `method_not_allowed` for one its repo's `land_methods` leaves out; `Change.land_method` is how it lands: its
      choice while the repo allows it, else the repo's `default_land_method`): `squash`
      lands it as one commit on its base (GitHub's "Squash and merge"): its head's files at every path its commits touched,
      `<title> (#<number>)` then its description the message, its last commit's author the author; made once a head, so the
      queue lands the commit it tested (made again when its head, base, title or description changes); the other commits'
      authors are `Co-authored-by` trailers; a branch that merged main squashes to its own changes. `rebase`: its commits
      as they are. 409 `squash_too_long` past 250 commits over its base, `nothing_to_squash` when they change
      nothing (the queue ejects it saying so; auto-land goes off saying so)
POST /v1/code/changes/{id}/enqueue {lane?: "urgent" | "normal", method?: "rebase" | "squash" /* as /land's */} → 202 {status: "queued", position, queue_id, change}    (422 with its blockers, `base_branch` among them for a change into another branch)
     409 if landed or closed; 422 {error, blockers}; enqueueing a queued change returns its entry as it is
PATCH /v1/code/changes/{id}/enqueue {lane: "urgent" | "normal"} → Change     writers; 400 without a lane, 409 if it isn't queued
     moves it to the other lane, keeping its place in time (`enqueued_at` and the entry id stay); its
     position is recomputed by the queue order (urgent first, then by when it was queued). A change in
     the batch being tested moves for the next batch. Recorded in the audit log (`queue_lane`).
DELETE /v1/code/changes/{id}/enqueue → Change (back to "open"; 409 if it isn't queued)
POST /v1/code/changes/{id}/close → Change
POST /v1/code/changes/{id}/revert → 201 Change    a landed pull request undone (GitHub's Revert button): a new pull request,
      the caller's, titled `Revert "<title>"`, "Reverts #n." its description, whose one commit sets every file its
      landing touched back to what the default branch had before it. It sits on the changeset it landed as (what
      landed, never the pull request's own head: a rebased or squashed landing's commits aren't the head's), so landing
      it merges 3-way onto what landed since (kept, or a conflict); a revert reverts too. Not landed: it's reviewed and
      landed like any other. Writers, people (403 `person_revert` for a bot or an agent's token); 409 for one that
      hasn't landed, `nothing_to_revert`, `revert_too_long` (more than 250 commits), `revert_unknown` (landed before
      roll kept where it landed, rebased onto a moved branch; or squashed or rebased on its host)
POST /v1/code/changes/{id}/reopen → Change     writers, people (403 `person_reopen` for a bot or an agent's token); a closed change
     open again at its head, checked in the write that opens it (409 when it isn't closed, landed included; a host's pull
     request, which reopens on the host; its branch gone, or moved on since it closed; another change open for its
     branch, which has its pushes now); its `change` event as a close's. Closing a closed change returns it as it is
POST /v1/code/changes/{id}/update → Change     writers, people (403 `person_update` for a bot or an agent's token): GitHub's
     Update branch (with rebase). The change's own changesets (its first-parent line since it left the default branch)
     replayed onto the default branch's head, each file merged 3-way as the lander merges, authors and messages kept,
     the caller their committer: linear, so it lands as any change does. It's the change's next revision; its pushed
     branch moves there from the head the change had (a `push` event; a push meanwhile wins). 409 for a landed or closed
     change, a host's pull request or a branch of a repo a host keeps (update it there), one already on the default
     branch or with everything on it, no shared history or too far to find it, or a conflict (naming its files, at most
     20: rebase on a machine; nothing changes); 422 for a merge in its line or more than 250 changesets to replay; a push meanwhile is a 409 (it revises only from the head it rebased)
PUT    /v1/code/changes/{id}/auto-land → Change     writers, people (403 `person_auto_land` for a bot, an agent's token or a
     token with no person; a scoped token needs `deploy`, as Land does): GitHub's auto-merge, on a repo that lands directly.
     It lands as their landing as soon as nothing holds it (every blocker of Land, none bypassed, an outsider's change's
     `untrusted` too) and its checks have passed at its head: every one reported finished and none failed or cancelled,
     and every one it must have (the repo's required, and each `roll.toml` declares at the default branch's head)
     reported and satisfied; one not reported yet is waited for (a revision starts with none). Tried whenever the change
     is told (a check reported or finished, a review, a push, a reopen) on the repo's owner, again after an attempt a
     tell came during, and when the repo resumes there; it lands only the head it checked, claimed in one write while
     it's open with auto-land on (a push, a close or Turn off meanwhile wins). Only while that person may write the repo
     then: no longer, it goes off (`reason: "access"`); a conflict turns it off (`"conflict"`), and so does closing
     (`"closed"`). 409 for a landed or closed change, a merge-queue repo (Land queues it there) or a host's pull request
     (auto-merge on the host). `Change.auto_land: {by}` while on; `auto_land` events on the timeline. A body's
     `method` ("rebase" | "squash") is how it lands, as /land's
DELETE /v1/code/changes/{id}/auto-land → Change  writers: off
POST /v1/code/changes/{id}/checks {name, status, url?, summary?, head?, source?: "external" | "github"} → Change
     /* a reported check is its own row (keyed by source): it never overwrites or stands for roll's runner's
        check of the same name, and its `skipped` passes nothing; source "runner" is refused (400).
        Outside CI that filters by path reports a check it didn't need to run as `success`, with a
        summary saying so ("no changes under src/"): `skipped` keeps a required check unmet */
     head: the changeset the check ran on (any unique prefix); 409 if the change has moved past it
     url: an absolute http:// or https:// URL with a host, at most 2048 characters, else 400 (the
     dashboard and the hosts' statuses link it); a check stored before the rule with any other
     link reads back with `url: null`
POST /v1/code/changes/{id}/preview → Change · DELETE → Change
GET  /v1/code/changes/{id}/unstored/{fingerprint} → UnstoredTarget            writers
POST /v1/code/changes/{id}/unstored/{fingerprint}/store {key?, environment?, path?} → UnstoredStored     writers
     "Store in roll" for a `secret_unstored` notice (docs/secrets.md, "Credentials roll doesn't hold"): roll
     reads the credential from the change's own blob at the notice's path and line (its current head, the
     default branch's .roll/secrets-allow applied) and stores it through roll secrets as a new key of the
     project roll secrets trusts the repo for (Workspace::trusts, never canvas membership alone), as the
     caller: roll secrets checks `write` in the folder with the request's own grant, session or operator
     token, and makes one change, or a change request where the environment or folder needs approval.
     Defaults: the notice's key; the environment and folder roll.toml's first `[checks.*] secrets` names
     ("staging:/api"), else `development` and "/". Recorded in the audit log (`secret_unstored_stored`:
     key and where, never the value). Neither answer ever holds the value; roll never rewrites the change.
     404: no such notice on the change's head; 409 if landed or closed, from outside the repo (`trusted:
     false`, a fork's pull request: its credential isn't the repo's), or the key is already there
     (never overwritten); 422 when no project roll secrets trusts the repo for, or roll secrets is off;
     403 without `write` in the folder.
UnstoredTarget = {kind, file, line, fingerprint, key /* suggested */, project: {id, name},
                  environments: string[] /* the caller may read, in order */, environment: string | null /* suggested */, path}
UnstoredStored = {key, project, environment, path, file, line, replacement /* the file's language's read: os.environ["KEY"] */,
                  change: number | null /* the environment's change */, request: string | null /* req_…, where it needs approval */}
```

## Merge queue

```
GET  /v1/code/repos/{owner}/{repo}/queue → Queue          readable by whoever can read the repo
POST /v1/code/repos/{owner}/{repo}/queue/pause → Queue    writers; the batch being tested finishes
POST /v1/code/repos/{owner}/{repo}/queue/resume → Queue
GET  /v1/code/repos/{owner}/{repo}/audit → AuditEntry[]   writers; newest first, 200 at most
GET  /v1/code/repos/{owner}/{repo}/ci → Ci                readable by whoever can read the repo
POST /v1/code/repos/{owner}/{repo}/ci/suggest → {suggestions: [{check, paths, why}], files: {"roll.toml": {content}} | null, model, note}
                                                          writers; a model's paths rules for checks without one, as a change's
                                                          `files`; nothing applied. 422: the reviewer is off, no roll.toml, no model, past the cap
POST /v1/code/repos/{owner}/{repo}/ci/reset → {repo, reset: true}
                                                         managers (not agent tokens); throws away what roll CI
                                                         keeps for the repo (docs/code/ci.md); audited `ci_reset`

Queue = {repo /* full name */, policy: "post_merge" | "queue",
         state: "idle" | "paused" | "held" /* the default branch's roll.toml can't be used (settings.error) */
                | "retrying" | "stalled" /* roll couldn't run a check itself: see trouble */ | "testing" | "bisecting" | "landing", paused: bool,
         batch: null | {id /* qb_… */, changes: string[] /* change ids, landing order */, tip: string | null,
                        started_at, state: "testing" | "bisecting" | "landing",
                        testing_prefix: number | null /* how many of `changes` (from the first) the test running
                                                         now covers: all while testing, fewer while bisecting */,
                        checks: Check[] /* the latest test's */},
         entries: Entry[] /* in the queue, in order (the batch first) */,
         recent: Entry[]  /* the 20 that left most recently, newest first */,
         stats: {depth, landed_1h, avg_wait_s /* enqueue → landed, last hour */, batch_size /* current, adaptive */, max_batch_size},
         settings: {checks: string[] | null /* [queue] checks; null: every [checks.*] */, change_checks: string[],
                    batch_size, timeout_s, require_change_checks: bool, auto_revert: bool,
                    error: string | null /* roll.toml on the default branch couldn't be read; defaults apply */},
         last_green: string | null /* newest default-branch head whose checks all passed */,
         trouble: null | {scope: "queue", state: "retrying" | "stalled", check, attempt, of, why, since,
                          changes: number[] /* the batch's change numbers, in landing order */, said}
                  /* roll couldn't run a check (its runner, or a base that couldn't answer): retried, a batch
                     past the bound halved, never blamed on a change; over when a batch lands or ejects one */}
Ci    = {repo, counters: {ran, skipped, reused, tested_tree, deferred, retried, audited, audit_wrong,
                         saved_ms /* the avoided runs at each check's average */,
                         saved_nanos: number | null /* that time at what the repo has paid for a run's; null: nothing */, since: number | null},
         checks: [{name, runs, failures, flakes, mean_ms, flaky: bool, last_main_pass: string | null,
                   prefixes: [{prefix, runs, failures}] /* most failures first, 20 at most */}],
         rules: {select: "all" | "auto", reuse_hours, strict: string[], second_look: "ask" | "auto", checks: {[name]: {paths: string[], needs: string[], reuse: bool}}},
         error: string | null,
         trouble: [{scope: "queue" | "main", state: "retrying" | "stalled", check, attempt, of, why, since, changes: number[] /* queue only */, said}],
         problems: string[] /* paths patterns that name nothing on the default branch (their checks always run) or match no file there */}    /* docs/code/ci-decisions.md */
Entry = {id, change, number, title, author, position: number | null, lane, state: EntryState, error: string | null,
         output: string | null, batch: string | null, enqueued_at, enqueued_by: string | null, finished_at: number | null}
AuditEntry = {id, at, actor, action: "queue_bypass" | "queue_pause" | "queue_resume" | "queue_lane" | "approve_run"
                                     | "review_bypass" | "review_dismiss" | "review_settings" | "review_app_create"
                                     | "review_app_update" | "review_app_rotate" | "review_app_delete"
                                     | "preview_bypass" /* an admin landed over the project's previews rules */
                                     | "ci_reset" | "ci_cancel" | "ci_rerun" /* detail: {run, check, …} */, detail: object}
```

## CI runs

Every decision roll CI makes about a check on a head, and every run of one (a flaky retry and a
person's rerun each get their own), is a record numbered per repo (docs/code/ci-runs.md). A
repo keeps its newest 10,000 records and none older than 90 days; usage isn't pruned with them.

```
GET  /v1/code/repos/{owner}/{repo}/ci/runs?change=&check=&status=&stage=&changeset=&before=&limit= → RunList
                                    readers of the repo; newest first; change: a number or chg_…; status: RunStatus;
                                    stage: RunStage; before: a run number (the next page); limit 1-200 (50).
                                    400 for a status, stage or change that isn't one; 404 for a change that isn't the repo's
GET  /v1/code/changes/{id}/runs?all= → ChangeRuns
                                    readers; the change's runs at its current head (every head's with all=true), newest
                                    first, and the failed ones' summaries: which check failed and why in one call
GET  /v1/code/repos/{owner}/{repo}/ci/runs/{number} → Run        readers; 404 when there's no such run
GET  /v1/code/repos/{owner}/{repo}/green → Green             readers; the default branch's newest commit where everything passed, and where new work starts
GET  /v1/code/changes/{id}/receipt → Receipt                  readers; what was checked on its head and what wasn't (docs/code/proofs.md)
POST /v1/code/changes/{id}/second-look {what: "old_tests" | "new_tests"} → 202 SecondLook
                                    writers; look again at its head (proofs.md, "A second look"): its old tests on its new
                                    code, or tests roll writes. The one already there is answered; a failed one runs
                                    again. 409 for a landed or closed change; 403 for a fork's; 422 when there's nothing
                                    to look at or the repo's model features are off (new_tests)
POST /v1/code/changes/{id}/second-look/{look}/verdict {test: number /* its place in the look's tests, from 0 */, right: bool} → SecondLook
                                    writers who are people (never an agent token): was the finding right?
GET  /v1/code/repos/{owner}/{repo}/ci/starter → CiStarter     readers; checks for a repo that declares none, read from its GitHub Actions jobs or its manifests; nothing is applied
GET  /v1/code/repos/{owner}/{repo}/ci/estimate → CiEstimate   readers; of the default branch's last landings, how many needed each check; nothing runs
GET  /v1/code/repos/{owner}/{repo}/ci/runs/{number}/files → RunFiles   readers; 404 when there's no such run
GET  /v1/code/repos/{owner}/{repo}/ci/runs/{number}/log?offset=&limit=&tail= → LogPiece
                                    readers; bytes [offset, offset + limit) of the masked log (limit default 65,536,
                                    at most 1,048,576), or the last `tail` bytes (at most 1,048,576); 400 with both
                                    offset and tail. A piece never splits a UTF-8 character: `next` is where the next
                                    one starts. While the run goes it holds what's in object storage so far.
GET  /v1/code/repos/{owner}/{repo}/ci/runs/{number}/log/stream?offset= → text/event-stream
                                    readers; under the event streams' limits (429 past them, as /events); on a cluster
                                    it runs on the repo's owner; a run waiting to start is waited for. Events:
                                      log  {offset, next, text}       what's there from `offset`, then each piece as it's written
                                      end  {size, cut, incomplete, status: RunStatus | null, outcome: string | null}   once, last
                                      error {error}                    reading the log failed; the stream ends
                                      waiting {status: "queued", said}   the run hasn't started within 5 minutes: the
                                                                        stream ends; follow again from the same offset
                                                                        (`roll code ci logs -f` does, and so does the
                                                                        dashboard's run page: lib/ci-follow.ts)
POST /v1/code/repos/{owner}/{repo}/ci/runs/{number}/cancel → Run
                                    writers (agent tokens too); stops a change's own run: one waiting to start never
                                    starts (free); a running one's container goes and its room is given back, and it's
                                    charged for the time its job had; answers once its record says so (status
                                    "cancelled", outcome {kind: "cancelled", stopped_by}). 409 when it already ended,
                                    or for the merge queue's and the default branch's runs (pause the queue or dequeue
                                    the change). Audited `ci_cancel`.
POST /v1/code/repos/{owner}/{repo}/ci/runs/{number}/rerun → 202 Run (queued)
                                    writers; runs that run's check again on its change's current head, always as a run
                                    (no skip, reuse or deferral; decision.rerun_by says who). 409 for a run that isn't a
                                    change's, or a change that's landed or closed; 403 for a fork's change (trusted:
                                    false) whose head no writer approved (approve-run); 404 when the head's roll.toml
                                    doesn't declare the check; 422 when checks don't run on this server. Audited `ci_rerun`.
GET  /v1/code/repos/{owner}/{repo}/ci/usage?month=YYYY-MM → CiUsage   the repo's managers (not agent tokens); 400 for a bad month
GET  /v1/code/owners/{owner}/ci/usage?month=YYYY-MM → CiUsage         those who manage the owner (not agent tokens); default:
                                                                      this UTC month

RunStatus = "queued" | "running" | "success" | "failure" | "skipped" | "cancelled"
RunStage  = "change" /* a change's head */ | "queue" /* a batch's tip, a bisecting step, a change's deferred check */
          | "main" /* the default branch after a landing, and finding the culprit of a red one */
          | "probe" /* roll asking whether a check runs on the base at all: roll's cost */
          | "look" /* a second look at a change */
Run = {repo /* full name */, number, check, stage: RunStage,
       change: {id, number: number | null} | null /* the change it ran for (stage change) */,
       changes: number[] /* the change numbers the tree was for: the change's, a batch's in landing order */,
       changeset /* cs_… */, tree: string | null /* the git tree id, when derived */,
       trusted: bool, outside: bool /* !trusted: what it printed is a fork's text; MCP's lockdown withholds `summary` */,
       decision: {kind: "run" | "skipped" | "blocked" | "reused" | "tested_tree" | "deferred" | "removed", reason,
                  from: {changeset, stage: string | null, run: number | null} | null /* reused, tested_tree, a skip since main's last pass */,
                  retry_of: number | null /* a flaky retry: the run it retried */,
                  rerun_by: string | null /* who asked for it to run again */},
       status: RunStatus,
       waits_for: string | null /* what it waits for before it starts, in words: the plan's vCPUs, or room on
                                   roll's machines */,
       outcome: null /* not ended */ | {kind: "passed" | "failed" | "timed_out" | "out_of_memory" | "couldnt_run"
                                            | "cancelled" | "lost" /* its node went away before it ended */
                                            | "not_run" /* decided without running, or blocked */,
                                      exit_code: number | null,
                                      whose: "roll" | "spec" | null /* couldnt_run: roll's failure, or its roll.toml's */,
                                      about: "image" | "secrets" | "size" | "table" | null /* spec: the part of its table */,
                                      stopped_by: string | null /* cancelled: who; "roll" when roll stopped waiting, "a newer push" or "closing the change" when its head no longer counts */},
       summary: string | null /* the end of its output (masked), as the change's check */,
       warm: {warm: bool, why: string} | null /* on the repo's kept state or a fresh copy, and why */,
       node: string | null /* "local", or the cluster node */,
       runner: {class: "roll"} | {class: "self", id /* run_… */, name} /* where it ran: roll's own runner, or the
                                                                          owner's own machine (free: cost.free says so) */,
       size: {cpus, memory_mb} | null,
       timings: {queued_ms, preparing_ms, running_ms, first_output_ms} | null /* each number | null; null until it started */,
       log: {bytes /* in object storage */, cut: bool /* passed the cap (16 MiB); the log says where */,
             incomplete: bool /* it stops short of the job's output: the runner couldn't read all of it,
                                 or object storage refused its end; the log's last line says why */,
             short_why: string | null /* that reason */, live: bool /* still being written */},
       cost: null /* not ended */ | Money & {billed_ms, charged_to: "owner" | "roll" | "none",
                                             free: string | null /* why the owner pays nothing */,
                                             free_kind: FreeKind | null},
       created_at, started_at: number | null, finished_at: number | null}
FreeKind = "no_rates" /* it ran on a node with no runner rates set */ | "roll" /* roll's failure */
         | "probe" /* roll ran it on the base */ | "audit" /* roll ran it to test a pass that would have stood */ | "unrunnable" /* what its roll.toml asks for can't run */
         | "stopped" /* stopped or cancelled before its job started */
         | "not_run" /* skipped, reused, tested tree, deferred, blocked, removed */ | "lost" /* its node went away */
         | "own_runner" /* it ran on the owner's own runner (docs/code/ci-runners.md) */
Money = {price_nanos /* nano-dollars, exact */, price_usd /* the same in dollars, to the micro-dollar */}
RunList    = {repo, runs: Run[], next_before: number | null /* pass as before= for the next page */}
ChangeRuns = {repo, change /* number */, id, head, runs: Run[],
              failed: [{run, check, outside: bool, summary: string | null, log_bytes}]}
Green      = {repo, branch, green: Commit | null /* everything passed there */, head: Commit | null,
              behind: number | null /* landings after green */, broken: [{number, title, since}] /* open broken-main issues */,
              start: Commit | null /* the head; green while the branch is broken */}
             where Commit = {changeset, git: string | null, summary: string | null}
             git serves green as refs/green/<branch>, read-only: `git fetch <url> refs/green/main`
Receipt    = {repo, change /* number */, id, head, said /* in a line or two */,
              settled: bool /* no check still to end, none failed */,
              checks: [{name, source, status, how: "ran" | "still_valid" /* an earlier pass that holds here */
                                                 | "not_affected" | "failed" | "running" | "later" | "not_run",
                        why: string | null, run: number | null,
                        passed: {run, changeset, stage, at, ms} | null /* still_valid: the run whose pass holds */,
                        ms: number | null, files: number | null /* how many it used; null: not followed */,
                        always_runs: string | null /* why its pass can't stand for a later head */,
                        audit: bool /* roll ran it to test its own answer */}],
              unknown: [{check, why}] /* passes whose files aren't known: no file is "unchecked" while there's one */,
              unchecked /* how many */,
              files: [{path, state: "checked" | "unchecked" | "no_code" /* prose, pictures */ | "removed" | "unknown",
                       checked_by: string[]}] | null /* unchecked first, 1,000 at most; null: can't be listed in full */,
              files_total: number | null,
              audits: {checked, wrong, one_in, since: number | null} /* the repo's */,
              risk: {level: "low" | "medium" | "high", reasons: string[] /* most telling first */},
              tests: {edited: string[], removed: string[]} /* existing tests the change edits or removes */,
              second_look: {mode: "ask" | "auto" /* [ci] second_look */, looks: SecondLook[] /* at this head */,
                            judged, right /* findings people judged lately in the repo */,
                            paused: bool /* too few were right: roll writes no tests by itself */},
              preview: {url: string | null, against /* the branch compared with */, new_errors,
                        errors: [{service, title? /* not on a public repo for a caller who can't write to it */}],
                        slower_routes: [{name, p50_ms, main_p50_ms}],
                        replay: PreviewReplay | null} | null /* null while it wasn't compared */}
PreviewReplay = {asked, differs /* requests asked of its preview and main's, and how many answered differently */,
                 differ: [{service, method, path, status /* 0: no answer */, main_status,
                           removed?: string[] /* fields main's JSON answer has and this one hasn't */}] /* 10 at most; empty on a public repo
                           for a caller who can't write to it */}
SecondLook = {id, what: "old_tests" | "new_tests", state: "running" | "done" | "failed", changeset, asked_by,
              created_at, finished_at: number | null, error: string | null,
              result: null | {said /* in one line */, found: bool /* something for a person to look at */,
                              files?: string[], checks?: [{check, state: "passed" | "failed" | "couldnt_run",
                                                           run: number | null, output: string | null}] /* old_tests */,
                              model?, tests?: [{path, check, command, checks /* in a sentence */, content,
                                                state: "found" | "set_aside" | "passed" | "unusable",
                                                why: string | null, output: string | null,
                                                before: number | null, after: number | null /* the runs */,
                                                right: bool | null /* what a person said */}] /* new_tests */}}
CiStarter  = {repo, base /* a change's `base` */, declares: bool /* it has checks already */,
              checks: [{name, image, setup: string | null, run, from /* the file it comes from */}],
              left_out: [{what, why}], files: {[path]: {content}} | null /* a change's `files` */}
CiEstimate = {repo, head: string | null, landings /* looked at, 200 at most */, cut_short: bool /* there are more */,
              since: number | null, declares: bool /* false: the checks are ones changes ran */,
              checks: [{name, known: bool /* false: never watched passing, left out of the totals */,
                        needed: number | null /* landings that needed it */, mean_ms: number | null,
                        always_runs: string | null, from_run: number | null /* the pass it goes by */}],
              every: {runs, ms} /* every known check on every landing */, needed: {runs, ms},
              saved_nanos: number | null /* the difference at what the repo has paid for run time; null: nothing */}
RunFiles   = {repo, run, of /* the run that used them: this one, or whose pass stands for it */,
              known: bool /* false: the lists are null */, read: string[] | null, looked: string[] | null /* asked about, not read */,
              listed: string[] | null /* directories */, absent: string[] | null /* looked for, not in the tree */,
              network: string[] | null, always_runs: string | null}
LogPiece   = {repo, run, offset, next, size /* bytes so far */, done: bool /* the run ended */, cut: bool,
              outside: bool /* a fork's text: MCP's lockdown withholds it */, text}
CiUsage = {owner, repo: string | null, month,
           repos: [UsageAmounts & {repo, checks: [UsageAmounts & {check}]}],
           totals: UsageAmounts,
           plan: null /* this server bills nobody */ | {free_minutes /* a month, a 2 vCPU / 8 GB check's */, used_minutes /* this month */,
                  vcpus: number | null /* at once; null: no limit */, stops: bool /* checks stop after the free minutes */}}
UsageAmounts = Money & {runs /* charged to the owner */, not_run /* decided without running, or blocked by a need: free */,
                        free_runs /* ran or tried at no charge to the owner: roll's failures, probes */,
                        free: {no_rates, roll, probe, audit, unrunnable, stopped, own_runner /* free_runs by why (FreeKind) */,
                               unrecorded /* counted before roll kept why */},
                        preparing_ms, running_ms, billed_ms /* the owner's runs */}
```

Repo `stats.queue_depth` (and `GET /v1/code`'s) counts changes waiting for the lander and in the
merge queue.

## CI runners

Runners on owners' own machines (docs/code/ci-runners.md): registered to an owner, enabled per
repo by its managers (a repo setting, never `roll.toml`), each job a hardened container of the
machine's Docker. A run there is free (`Run.runner.class` is `self`); its passes stand only for
runs that would go to that same runner, and go when it's disabled or revoked.

```
GET    /v1/code/owners/{owner}/ci/runners → {runners: CiRunner[]}
                                    those who manage the owner (not agent tokens); anyone else 404
POST   /v1/code/owners/{owner}/ci/runners {name} → 201 {runner: CiRunner, token /* rlci_…, answered once */}
                                    those who manage the owner; name 1-64 of [A-Za-z0-9._-]; 409 when the owner
                                    has a runner of that name, or 100 runners
DELETE /v1/code/owners/{owner}/ci/runners/{runner} → 204
                                    those who manage the owner; runner: its id or name. Its token stops at once, its
                                    link closes (4401), its enablements go, its passes are void, and the attempts it
                                    held are lost (roll's failure, retried as docs/code/ci-decisions.md says).
                                    Audited `ci_runner_revoked` in each repo it was enabled for
GET    /v1/code/repos/{owner}/{repo}/ci/runners → RepoRunners    the repo's writers
PATCH  /v1/code/repos/{owner}/{repo}/ci/runners {fallback: bool} → RepoRunners
                                    the repo's managers (not agent tokens): with fallback on, a check whose runners
                                    are all away (or none takes it within a minute) runs on roll's own runner, and
                                    so does one whose secrets environment no enabled runner may receive; off (the
                                    default), it waits for one of them (an hour at most, then it's roll's failure).
                                    Audited `ci_runner_fallback`
PUT    /v1/code/repos/{owner}/{repo}/ci/runners/{runner} {environments?: string[]} → RepoRunners
                                    the repo's managers; one of the owner's runners; environments: the secrets
                                    environments it may receive for the repo's checks (default none; at most 20);
                                    a protected environment never reaches a check, a runner's included. Each is
                                    registered with roll secrets as the sender (the person behind a session or a
                                    person's own token; a roll code owner token is no one to roll secrets), who must
                                    be able to reveal it (403 otherwise; 422 without roll secrets or a project
                                    holding the repo); the runner receives it only while they still may, asked at
                                    every start (docs/code/ci-runners.md, "Secrets"). 404 for a runner that isn't
                                    the owner's. Audited `ci_runner_enabled` (with `secrets_by`)
DELETE /v1/code/repos/{owner}/{repo}/ci/runners/{runner} → 204
                                    the repo's managers; its passes in the repo are void, and what it runs for the
                                    repo now is lost. 404 when it isn't enabled. Audited `ci_runner_disabled`

CiRunner    = {id /* run_… */, name, owner, registered_by, created_at,
               online: bool /* its link was heard within the last minute */,
               machine: RunnerHello | null /* what its last hello said: version, os, arch, slots, cpus, memory_mb, docker */,
               repos: string[] /* full names of the repos that enabled it */}
RepoRunners = {repo, fallback: bool,
               runners: [{id, name, online: bool, environments: string[], enabled_by, enabled_at}]}
```

The runner's own calls take only its token (`Authorization: Bearer rlci_…`), looked up on every
call; a job that isn't one of its owner's jobs that may go to it is a 404. On a cluster a job's
calls run on its repo's owner (`/v1/code/ci/jobs/` is a routed prefix). The wire types are
`agent_proto::ci`.

```
GET  /v1/code/ci/connect           WebSocket: RunnerFrame up (hello, pong, room), LinkFrame down (welcome, offer,
                                   ping, notice); without an upgrade → {runner, name, owner}. 401 without a live
                                   runner token. Close codes: 4400 protocol, 4401 revoked, 4409 replaced by a newer link (that runner
                                   process stops), 4429 too many frames (120 a minute)
POST /v1/code/ci/jobs/{job}/{attempt}/claim {seal_key} → Start
                                   takes `attempt` of a waiting job, fenced in one write (the job waits at attempt − 1,
                                   the runner is enabled for its repo, holds fewer leases than its slots, 16 at most);
                                   the answer holds the attempt's grant, its env (no secret value) and `sealed_env`: the
                                   values of a secrets environment the repo lets this runner receive, read now, sealed to
                                   the claim's `seal_key` (the claiming process's public key, X25519 base64url;
                                   agent_proto::seal, context `roll-ci-job:{job}:{attempt}`). With `watch` {setup, run}
                                   (a trusted job of a repo that records what its checks use), the runner runs those two
                                   under roll's watcher in place of `run`: the same commands, the setup's files told apart
                                   from the check's; one that can't, or runs with `--no-watch`, runs `run` and reports
                                   nothing, and that pass is never reused. 400 without a seal_key;
                                   409 when it isn't waiting for that attempt or another runner took it; 503 when it
                                   couldn't start in time
POST /v1/code/ci/jobs/{job}/{attempt}/renew → {cancel: bool, lease_ms}
                                   every lease_ms / 3; 409 once the attempt isn't live (lost, ended, another's)
POST /v1/code/ci/jobs/{job}/{attempt}/output?seq=N  (raw bytes, at most 1 MiB) → {cancel, lease_ms}
                                   numbered from 1; a number sent again is answered and not taken twice; 409 before
                                   the attempt started (nothing is taken before the run's log is armed with its
                                   values), out of order, or once it isn't live
POST /v1/code/ci/jobs/{job}/{attempt}/used  (the watcher's report, gzip, at most 4 MiB) → {taken: true}
                                   which files the job's check used, when `Start.watch` asked for it, before its end
                                   (docs/code/ci-runners.md, "What its watcher says"). Unpacked within a bound and taken
                                   whole or not at all: 400 otherwise; 409 for an attempt that isn't live
POST /v1/code/ci/jobs/{job}/{attempt}/ended {end, prepare_ms, run_ms} → {taken: true} | {taken: false, already: true}
                                   taken once; the same attempt's end again is answered, never counted; 409 for an
                                   attempt that isn't live (its lease lapsed, it was cancelled)
GET  /v1/code/ci/jobs/{job}/{attempt}/tree?have= → application/gzip (a roll_fetch bundle, no env), streamed
                                   `?have=<changeset>`: a tree of the repo the runner still holds. The answer is then only the
                                   difference from it, when that's small (`x-roll-tree-delta: 1`). A tree is packed once
                                   for everyone who asks. Only with the attempt's grant (Bearer rlg_…), while it runs, before its deadline, at
                                   most twice per attempt; 401 otherwise (the runner's own token included; nothing is spent
                                   for a grant that doesn't open it); 503 while the node holds as many tree answers as it
                                   may (128), or the owner does (64), or packs as many as it may (2): nothing spent, try again.
                                   An answer ends 10 minutes after it began, in an error if it wasn't read to its end

Every call above but the link's upgrade spends the runner's budget on the node (20 calls a second,
200 at once; output also 4 MiB a second; renewals a budget of their own, 5 a second, 20 at once):
past it, 429 with Retry-After. A runner's links open at most every 2 s per node (429 otherwise); a
newer link replaces an older one on another node at the older one's next ping (4409).

roll's own machines for checks (docs/code/ci-hosted.md): each one's own token (rlcm_…), on its repo's owner
(`/v1/code/ci/machines/` is a routed prefix). Not for anyone else to call.
GET  /v1/code/ci/machines/{machine}/connect   WebSocket: a hello up, then numbered binary pieces (output, used, ended);
                                   LinkFrame down (welcome, start, stop, took, forget, rest, ping). 401 without that
                                   machine's token; 409 while it's told to sleep
GET  /v1/code/ci/machines/{machine}/trees/{changeset}?have= → application/gzip
                                   as a job's tree above, for a changeset one of its jobs runs on; 404 for any other
```

### GitHub Actions on roll

How it works is in [ci-actions.md](ci-actions.md).

```
GET /v1/code/owners/{owner}/ci/actions → ActionsOnRoll        those who manage the owner (not agent tokens); 404 to others
PUT /v1/code/owners/{owner}/ci/actions {on: bool, installation_id?: number} → ActionsOnRoll
                                   jobs of that GitHub organisation that say `runs-on: roll` (or roll-1, roll-4, roll-8, roll-16)
                                   run on roll's machines, or don't any more: jobs going end where they are.
                                   `installation_id` when several are connected. 409 for a personal account
                                   (GitHub shares runners in organisations only) or none connected; 503 where
                                   roll has no machines for it. Audited `ci.actions_on`, `ci.actions_off`

ActionsOnRoll = {available: bool, unavailable_because: string | null,
                 organisations: {installation_id: number, account: string, organisation: bool, on: bool,
                                 problem: string | null /* what GitHub refused, in words */}[],
                 sizes: {label /* what runs-on says */, vcpus, memory_gb, nanos_per_minute /* USD / 1e9 */,
                         running /* machines with a job */, starting}[],
                 vcpu_limit: number | null /* at once, from the plan, roll's own checks counted too; null: no limit */,
                 refused_because: string | null /* why its jobs wait at GitHub: free minutes, spend cap */,
                 waits_for_room: bool /* some wait because roll's machines are full: they go in turn */,
                 cache_bytes: number, cache_limit_bytes: number}
```

Its repositories on GitHub, and one's jobs moved by one call. They're read and changed on GitHub: none has to be
on roll.

```
GET  /v1/code/owners/{owner}/ci/actions/repos?q= → {repos: RepoActions[], accounts: {installation_id, account, organisation: bool, on: bool}[],
                                   without: number /* read, with no GitHub Actions */, more: number /* older ones not read: q finds them */,
                                   unavailable_because: string | null}
                                   those who may write in the owner (404 to others, agent tokens too). The 100
                                   pushed to last whose name has `q`, of its GitHub organisations; nothing is changed
POST /v1/code/owners/{owner}/ci/actions/repos/{account}/{repo} → RepoActions   turns it on for the organisation if it wasn't (those who
                                   manage the owner), and opens a pull request on GitHub that changes the jobs' `runs-on` lines
                                   and nothing else. Asked again while it's open: the same one. 403 `manager`, 503 `machines` or
                                   GitHub not answering, 409 for every other `needs`, with nothing to move, and when GitHub
                                   refuses it. Audited `ci.actions_moved`

RepoActions = {repo /* on GitHub */, account: string, private: bool, on: bool,
               needs: null /* the call works */ | "machines" | "organisation" | "public" | "permission" | "manager" | "minutes",
               needs_because: string | null, approve_url: string | null /* on GitHub, for "permission" */,
               moves: {workflow, job, line, from, to /* what runs-on says, and would */, vcpus, memory_gb,
                       nanos_per_minute, tried: bool /* it runs on that pull request */}[],
               stays: {workflow, job: string | null /* the whole file */, why}[],
               here: number /* jobs that say one of roll's sizes already */,
               pull: {number, url} | null /* while it's open */}
```

What ran here this month, for Home and a project's CI cards. Nothing is asked of GitHub.

```
GET /v1/code/ci/repos → {available: bool, accounts: {account /* on GitHub */, owner /* on roll */, on: bool /* its jobs run here */}[],
                         repos: CiRepo[]}   of every owner the caller may write in; 401 anonymous

CiRepo = {repo /* on GitHub */, owner /* on roll */, running: number /* jobs, now */,
          minutes: number /* this month (UTC), of 2 vCPU, as the plan counts them */,
          price_nanos: number | null /* null for those who don't manage the owner */,
          last_at: number | null /* unix ms, to ten minutes */, days: {day: "YYYY-MM-DD", minutes: number}[]}
```

A job's machine calls these with its own token (rlca_…), and nobody else:

```
POST /v1/code/ci/actions/machines/{machine}/task → {jit} | 204   its GitHub runner's config; held until it's known, 45 s at
                                   most (204: ask again). 401 once the machine isn't wanted
POST /v1/code/ci/actions/machines/{machine}/done → 204          its runner ended: the machine is deleted
POST /v1/code/ci/actions/cache/…                                GitHub's cache service (v2) for its job
POST /v1/code/ci/actions/ci-cache/open                          where the cache's bytes go to and come from
```

## Reviews

The design is in [reviews.md](reviews.md). People, agents, review apps, GitHub reviewers and roll's
own reviewer all leave the same records.

```
Reviewer = {kind: "user" | "agent" | "app" | "roll", name, app: string | null /* the review app's id */,
            bot?: {id, handle} /* in ReviewStatus: an agent reviewer that's one of the repo owner's bots */}
Review   = {id /* rv_… */, change, revision /* the change revision it reviewed */, head, reviewer: Reviewer,
            verdict: "approve" | "request_changes" | "comment", body, source: "roll" | the host's kind ("github", "gitlab", "gitea"…), url: string | null,
            outside: bool /* its author can't push to the repo (GitHub's author_association, or a roll caller without write access); MCP's lockdown withholds it */,
            decides: bool /* its verdict counts toward the rules; false for reviews shown for information (Bitbucket Data Center's: hosts.md's table) */,
            stale: bool /* reviewed an older revision */, dismissed: bool, dismissed_by: string | null,
            dismiss_reason: string | null, created_at, updated_at,
            ai: null | ReviewAi /* roll's reviewer only, see "roll's reviewer" */,
            threads?: Thread[] /* only in the response to POST …/reviews: the threads it opened */}
Thread   = {id /* th_… */, change, review: string | null, path, side: "new" | "old",
            line, start_line /* the lines it's on now (start_line..=line, 1-based; both 0: on the whole file) */, revision /* … in this revision */,
            original_line, original_start_line, original_revision,
            outdated: bool /* its lines changed in a later revision */, resolved: bool, resolved_by: string | null,
            resolved_at: number | null, source: "roll" | "github", created_at, updated_at, comments: Comment[]}
Comment  = {id /* cm_… */, thread, author: Reviewer, body, suggestion: string | null /* a ```suggestion block's lines */,
            source, outside: bool /* as on Review */, created_at, updated_at,
            finding: null | {severity, title, confidence: number | null} /* roll's finding comments, see "roll's reviewer" */}
ReviewSummary = {state: "approved" | "changes_requested" | "pending" | "auto_approved", approvals /* that count */, required}
ReviewStatus  = {state, required, approvals: [{reviewer, review, stale, counted: bool, reason: string | null}],
                 codeowners: [{path_pattern, owners: string[], paths: string[], satisfied: bool}],
                 changes_requested: Reviewer[], unresolved_threads, pending: Reviewer[] /* required reviews owed */,
                 blockers: Blocker[], auto_approved: {rule: string} | null, rules: Rules}
Rules = {required_approvals /* 0-20 */, require_codeowners, count_ai_approval, block_on_request_changes, dismiss_stale,
         require_resolved_threads, allow_self_approval, auto_approve: [{paths: string[], comment_only: bool}]}

GET   /v1/code/changes/{id}/reviews → Review[]                      oldest first
POST  /v1/code/changes/{id}/reviews {verdict, body?, comments?: [{path, line, start_line?, side?, body}]} → 201 Review
      approve / request_changes need write access (or a review app installed on the repo); comment needs a sign-in.
      request_changes and comment need a body or comments. 400 bad input; an inline comment that can't be placed
      (off the file, past its last line, a path not in that side) answers 400 {error: "comment 1: …", comment: 1 /* 0-based
      index into comments */} and nothing is written. 409 landed/closed.
POST  /v1/code/changes/{id}/reviews/{rid}/dismiss {reason?} → Review   writers, or the reviewer themself; 409 already;
      400 for comment reviews
GET   /v1/code/changes/{id}/review-status → ReviewStatus
GET   /v1/code/changes/{id}/threads → Thread[]
POST  /v1/code/changes/{id}/threads {path, line, start_line?, side?: "new" | "old", body, subject?: "line" | "file"} → 201 Thread    signed in
      subject "file": on the whole file (GitHub's file comment), no line: kept as line 0 (`line` and `start_line` 0),
      the file needed on that side (a binary one too), carried to a new revision while the file is there, never a
      suggestion to apply (422), and mirrored to GitHub as `subject_type: "file"` (and from it; a review's go after
      it, one by one); on GitLab, Bitbucket, Gitea and Azure DevOps it's said in the conversation, naming the file
GET   /v1/code/threads/{id} → Thread
POST  /v1/code/threads/{id}/comments {body} → 201 Thread             signed in
PATCH  /v1/code/threads/{id}/comments/{cid} {body} → Thread           its author (403 others); 409 for a host's comment or one roll
       mirrored to a host (it's changed there)
DELETE /v1/code/threads/{id}/comments/{cid} → 204                     its author, or the repo's admins (people); a host's comment: 409.
       The thread's last comment deleted resolves it, and a change's threads leave out one with none
POST  /v1/code/threads/{id}/resolve · /unresolve → Thread           writers, or whoever started the thread
POST  /v1/code/changes/{id}/suggestions/apply {threads: (string | {thread, comment?})[]} → {change: Change, threads: Thread[]}
      writers; several threads' suggestions (each its `comment`'s, default its latest) as one revision, 1 to 50, every
      thread resolved (GitHub's "Add suggestion to batch"). As one: 409 when a thread's lines changed since or two
      threads change the same lines of a file, 422 without a suggestion or on the old side, 404 for a thread of
      another change
POST  /v1/code/threads/{id}/apply {comment?, seen?} → {change: Change, thread: Thread}    seen: the comment's `updated_at` as read; edited since: 409
      writers; applies the comment's (default: the latest) suggestion as a new revision and resolves the thread.
      409 when its lines changed since (outdated, or for an older revision); 422 without a suggestion or on the old side
GET   /v1/code/inbox?all=&done=&unread=&reason=&repo=&before=&before_id=&limit= → [{id, reason: "mention" | "reply" | "assigned" | "review_requested" | "reviewed" | "released" | "subscribed" | "landed" | "closed" | "failed" | "auto_land" /* to whoever turned it on: it landed, or went off by itself */, read: bool, done: bool,
      updated_at /* unix seconds */, cursor, repo: "owner/name", subject: {kind: "change" | "work" | "release", id, number /* 0 for a release */, title, state, tag /* a release's */, outside: bool}, actor: {kind: "person", user, name} | {kind: "bot", bot, handle, owner},
      comment: string | null, excerpt: {text, outside: bool} | null, muted: bool}]
      a signed-in person's inbox (GitHub's Notifications): one row per pull request or issue, written with what caused it
      (a comment @mentioning them; a comment on a pull request or issue they opened, where they commented before, or on an
      issue assigned to them; roll's own
      comments on a pull request's diff, to the thread's people and whoever opened it (a host's synced ones aren't); an issue
      assigned to them by someone else; a review of a pull request asked of them (`review_requested`, never by themselves;
      a person who reads the repo); a review given on roll of a pull request they opened (`reviewed`; a host's synced ones
      told them there); a pull request they opened landing, closing, or a check of it turning to failure,
      `actor` roll), back unread with the newest cause. Newest first, `limit` 1-100 (50); `before` and `before_id`:
      the last row's `cursor` and `id` (the next page; rows of one millisecond are never skipped); `unread=true` only
      unread rows, `reason` only rows of these reasons (comma-separated; 400 for another word), `repo` only one repo's
      (`owner/name`, one the caller reads: 404 otherwise); `all=true` keeps done rows, `done=true` lists only them. A mention
      reaches only people who read the repo when it's written, a reply never overwrites an unread mention, issue
      given to them, review asked of them or failed check, and a pull request's outcome never reaches the person who did it (closing their
      own) nor comes twice (closing a closed one). Only rows in repos the caller
      reads now. `subject.outside`: an issue anyone opened or a fork's pull request; `excerpt`: the start of the comment
      that caused the row (280 characters at most; none when it's gone), `outside` when its author couldn't push when
      they wrote it or can't now (roll's MCP lockdown withholds both). An agent's token (`agent:<name>`, a bot's turn's)
      gets 403; the operator's has none ([])
GET   /v1/code/{changes|work}/{id}/reactions → {subject: Reaction[], comments: {[comment id]: Reaction[]}}    readers;
      Reaction = {emoji, count, mine: bool, people: string[] /* the first 10 names */}, in the order below
PUT|DELETE /v1/code/{changes|work}/{id}[/comments/{cid}]/reactions/{emoji} → 204    a signed-in person who reads the repo
      (GitHub's reactions): emoji one of +1, -1, laugh, hooray, confused, heart, rocket, eyes; once per person per thing,
      both ways idempotent; a pull request's comments are its conversation's and its threads' (a comment on its lines),
      listed together under `comments`; a comment of another conversation is a 404; anyone else (an agent's token) gets 403 `not_a_person`
GET   /v1/code/me/changes → Change[]    a signed-in person's open pull requests (open, queued or conflicting) across the repos
      they read now, the ones they opened (`opened_by`: through the API, or a push of theirs), most recently moved first,
      100 at most (GitHub's Pull requests page); anyone else (an agent's or the operator's token) has none ([])
GET   /v1/code/me/work → WorkItem[]    the same for the open issues assigned to them (open, claimed or in review; Linear's
      My issues)
GET|PUT|DELETE /v1/code/changes/{id}/viewed → {[path]: print} | 204    a person's Viewed marks on a pull request's files (GitHub's), kept
      with roll so they follow them: PUT {path, print /* the fingerprint of the diff it was viewed at, 1-64 letters and digits */},
      DELETE ?path=; theirs alone, at most 5,000 a pull request (400 past it); a token with no person reads {} and gets 403 on a write
POST  /v1/code/repos/{owner}/{repo}/attachments?name= <the picture's bytes> → 201 {id /* att_… */, name, content_type, size, url, markdown /* ![name](url) */}
      a picture for a comment (GitHub's paste or drop into a comment box): whoever may comment (a person or a bot who reads
      the repo; 401 for nobody, 403 `not_a_person` for the operator or a token with no person, 403 `bot_picture_elsewhere`
      for a bot's turn token outside the repo its turn works in, 404 for a repo they don't read). PNG, JPEG, GIF or WebP,
      told by its bytes (415 `not_an_image` for anything else, SVG too); 413 `image_too_large` past 10 MiB,
      `attachments_quota` past 300 pictures or 200 MiB a day (a person's, or a bot's own; someone who doesn't write the
      repo: 20 pictures or 20 MiB a day there), `repo_attachments_full` past 2 GiB a repo of pictures something links,
      or past 256 MiB of pictures from people who don't write it, together. A picture nothing in the repo links (a
      comment, a review, a description, release notes, a milestone) a week after it went up is deleted. `url` is absolute (this API's public address)
GET   /v1/code/repos/{owner}/{repo}/attachments?before= → {items: {id, name, content_type, size, by /* who uploaded it */,
      linked, outside, created_at, url}[], linked_bytes, outside_bytes}    the repo's pictures, newest first (100 a page;
      before: the last one's id), for its writers (403 otherwise) to find one to take down. A linked picture's link is
      looked for again daily: one nothing links any more stops counting and is deleted a week later
GET   /v1/code/repos/{owner}/{repo}/attachments/{id} → the picture    for whoever reads the repo (404 otherwise): its own
      type, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox`, cached privately
      for a year (never rewritten; ETag is its SHA-256, 304 for `If-None-Match`). A renamed or moved repo's answer 301
      to the same picture under its new name. They go with the repo
DELETE /v1/code/repos/{owner}/{repo}/attachments/{id} → 204    a picture taken down (it stops showing where comments link
      it): whoever uploaded it or a writer of the repo (403 for anyone else who reads it, 404 otherwise)
GET|PUT /v1/code/me/email → {level: "off" | "participating" | "all", available: bool}    a person's email for their inbox
      (GitHub's notification emails): what writes their inbox's row mails them too, one mail a pull request, issue or
      release per minute (what happens there meanwhile is that mail's), to their own account's address only, and only
      while they read the repo. `participating` (until they choose): mentions, review requests, assignments, replies and
      their own pull requests' outcomes; `all` adds what they subscribed to and releases they watch; `off`: nothing (what
      waits goes too). `available`: whether mail goes out here at all. PUT {level} (400 for another word): the person's
      own; 403 `not_a_person` for any other token. Anyone else reads `{level: "off"}`
GET|POST /v1/code/email/unsubscribe?t= → a small page    every mail's one-click link (`List-Unsubscribe`, RFC 8058),
      signed for its person: the GET says what it does and offers the button (it never acts), the POST turns their
      email off; no session needed. 400 for a link roll didn't sign
GET|PUT|DELETE /v1/code/repos/{owner}/{repo}/watch → {level: "participating" | "all" | "ignore"}    a person watching a repo
      (GitHub's Watch). `all`: every pull request and issue a person (or a bot) opens there, every comment, and every landing or
      close writes their row (`subscribed`; imports, which no person opened, tell nobody), every watcher who reads the
      repo then, a couple of seconds after (queued in the write that caused it, then told a page at a time); `ignore`: only what's asked
      of them by name (a mention, an assignment, a review request) and what they subscribed to themselves; `participating` (no row, the default): what they take part in. PUT {level} (400 for another word), DELETE
      (back to participating): the person's own (403 `not_a_person` for any other token); anyone else reads
      `participating`. Readers of the repo (404 otherwise)
GET|PUT|DELETE /v1/code/{changes|work}/{id}/mute → {muted, subscribed} | 204    a person's own mute of a pull request or
      issue (GitHub's Unsubscribe): while muted only a mention of them writes their row there; their row stays as it was;
      muting unsubscribes. Readers of the repo; anyone else (an agent's token) gets `{muted: false, subscribed: false}`
      and 403 on a write
PUT|DELETE /v1/code/{changes|work}/{id}/subscription → 204    a person subscribing to a pull request or issue they read
      without taking part (GitHub's Subscribe): every comment there, on its diff too, writes their row (`reply`, after
      the conversation's people, within the same 100), and a pull request landing or closing (`subscribed`; the row's
      state says which). A person asked for a review is subscribed to it, unless they muted it.
      Subscribing unmutes; 403 for a token that isn't a person's
GET   /v1/code/inbox/count → {unread, latest}    the same rows, unread and not done, in the 1,000 repos with the newest
      rows (as the list reads); `latest`: when the newest row that isn't done changed (unix ms), which moves for a new
      reply on a row already unread
POST  /v1/code/inbox/undone {ids: string[]} → 204    done rows back in the list (an undo of Done; at most 200)
POST  /v1/code/inbox/unread {ids: string[]} → 204    the caller's rows back to unread (GitHub's Mark as unread; at
      most 200; done rows stay done)
POST  /v1/code/inbox/read {ids?: string[], upto?: number, unread?, reason?, repo?} · /done {…} → 204    without
      `ids`, only the rows the list's same filters show    the caller's rows: `ids` (at most 200), or
      without them every row up to `upto` (the newest `cursor` they saw; none: all of them); done marks read too and leaves the list until something new happens there; ids that
      aren't the caller's change nothing. 403 for a caller with no inbox
GET   /v1/code/review-requests → [{repo: "owner/name", change, number, title, outside /* a fork's */, required, requested_at}]    what waits on the caller's review (GitHub's review-requested:@me): open changes asking the person (an agent token: its agent) about their current head, newest request first, 100 at most, only in repos the caller reads; nobody else waits on anything ([])
GET   /v1/code/changes/{id}/review-requests → [{reviewer: Reviewer, head, current: bool /* for the change's head */, required,
      requested_at, done_at: number | null}]
POST  /v1/code/changes/{id}/review-requests {reviewer: "@name" | "agent:name" | "app:name" | "roll", required?} → 201 (the list)
      writers; a required request adds a review_pending blocker until that reviewer reviews the current head.
      `agent:<handle>` naming a bot of the repo's owner (or its id) asks the bot (Bots): in the same write its
      session on the change and a `review` turn; 403 `cannot_summon` when the caller may not summon it or it
      can't reach the repo. A bot reviews as `{kind: "agent", name: <handle>}` and never approves (403 `bot_approve`).
GET   /v1/code/repos/{owner}/{repo}/review-settings → {settings: Rules /* stored */,
      file: null /* no .roll/review.yaml */ | {path: ".roll/review.yaml",
            rules: null | RulesPatch /* the rule keys the file sets; keys it doesn't set are left out:
                   {required_approvals, require_codeowners, count_ai_approval, block_on_request_changes, dismiss_stale,
                    require_resolved_threads, allow_self_approval, auto_approve} */,
            reviewer: null | object /* the file's `reviewer:` section as written; see GET …/reviewer for what it means */,
            errors: string[]},
      codeowners: {path: string | null /* null: no CODEOWNERS file */, rules: [{pattern, owners: string[], line}], errors: string[]},
      effective: Rules, at: string | null /* the default head it was read at */}
PATCH /v1/code/repos/{owner}/{repo}/review-settings {…Rules fields} → same; writers; 400 unknown or invalid fields
GET   /v1/code/repos/{owner}/{repo}/codeowners/{*path} → {path, owners: string[], rule: null | {pattern, line},
      file: string | null /* where CODEOWNERS was read */, at: string | null /* the default head */}
      who owns a file by CODEOWNERS at the default branch's head: its last matching rule (a rule with no owners
      leaves it unowned), as review rules read it; readers of the repo; 400 for an empty, `.` or `..` part
```

- **Who reviews:** a review app's token reviews as the app. An owner token reviews as the owner,
  or as an agent with `X-Roll-Agent: name` (or when the token is named `agent:name`). The admin token
  (every caller of an open daemon) reviews as `X-Roll-Agent`, else `X-Roll-User`, else `admin`.
- **Rules:** the effective rules are the repo's settings tightened by `.roll/review.yaml` at the
  default branch's head, which can't lower them (auto_approve rules from both apply). CODEOWNERS is read
  from `CODEOWNERS`, `.roll/CODEOWNERS`, `.github/CODEOWNERS` or `docs/CODEOWNERS`. A change's paths are
  everything since its merge base with the default branch.
- **Landing:** on a repo whose rules require reviews, landing straight on the default branch
  (`/land`, `git push` to it or to `refs/land/<default>`) opens a change instead: 422 with a
  `review_required` blocker naming it (git: the push is refused with that message). Admins can
  pass `bypass: true` on `/land` and `/changes/{id}/land` (audited as `review_bypass`). The queue
  checks reviews before queueing and before landing a batch.

### Review apps

```
ReviewApp = {id /* app_… */, owner, name, webhook_url /* scheme and host only, e.g. "https://hooks.example.com" */,
             events: string[], repos: string[] /* full names */,
             all_repos: bool, required: bool, active: bool, created_at, updated_at}
Delivery  = {id /* dl_… */, event, state: "pending" | "delivered" | "failed", attempts, last_status: number | null,
             last_error: string | null, last_response: string | null /* the start of the last attempt's
             response body, 2 KB at most, cut at a character */, created_at, delivered_at: number | null,
             next_at: number | null, payload}

GET    /v1/code/owners/{owner}/review-apps → ReviewApp[]                 the owner (or admin)
POST   /v1/code/owners/{owner}/review-apps {name, webhook_url, events?, repos?, required?}
       → 201 {app: ReviewApp, token /* rla_…, shown once */, secret /* rls_…, shown once */}   409 name taken;
       400 without ROLL_SECRET_KEY on the server (also for PATCH and rotate)
GET    /v1/code/review-apps/{id} → ReviewApp · PATCH {name?, webhook_url?, events?, repos?, required?, active?} → ReviewApp
DELETE /v1/code/review-apps/{id} → 204
POST   /v1/code/review-apps/{id}/rotate → {token, secret}               the old ones stop working
GET    /v1/code/review-apps/{id}/deliveries → Delivery[]                newest first, 100 at most
POST   /v1/code/review-apps/{id}/deliveries/{did}/redeliver → Delivery
```

`repos` lists the repos an app is installed on; leaving it out (or `[]`) installs it on every repo of
the owner, now and later: `all_repos: true` and `repos: []`.

**Renamed files:** a thread on the old side (`side: "old"`) uses the old path (`FileDiff.old_path`
of a renamed file) and one on the new side uses the new path; the other combinations are 400.

Events: `change.opened`, `change.revised`, `thread.comment` (default: those three) and
`review.requested` (always sent to required apps). A delivery is a POST of
`{event, delivery, app, repo, change, thread?, comment?, required?, urls: {repo, change, compare, diff, blob,
reviews, threads, web}}` with headers `X-Roll-Event`, `X-Roll-Delivery`, `X-Roll-Timestamp` and
`X-Roll-Signature-256: sha256=<hex HMAC-SHA256(secret, "{timestamp}.{body}")>`. Non-2xx answers
are retried with backoff (8 attempts), then the delivery is `failed`. `urls.diff` is
`GET …/compare/{base}...{head}?format=diff` (text/plain unified diffs).

Review apps' and repo webhooks' URLs and signing secrets are credentials (a Slack or Discord
incoming-webhook URL is enough to post), so they're kept only sealed with `ROLL_SECRET_KEY`, each
bound to its app or webhook. Without the key on the server, making, changing or rotating one is a
400 naming `ROLL_SECRET_KEY` (deleting one, its deliveries and redeliveries still work). The secret is
shown once, when made or rotated; answers, pings, audit rows and delivery errors show a URL's scheme
and host only (`"(sealed)"` on a server that can't open it). URLs and secrets an older server kept in
the clear are sealed when a server with the key starts, and the URLs it wrote whole into
`webhook_create` audit rows, pings and delivery errors are cut to their scheme and host, in one write
that erases what it overwrote: on SQLite nothing of the old values is left in `control.db` or its
`-wal` (`secure_delete`, then the WAL checkpointed and truncated). On Postgres the old row versions
stay as dead tuples until autovacuum reuses their pages, and backups and WAL archives taken before
still hold the clear values: rotate those URLs and secrets at their receivers if that matters. Once
sealed, a server started without the key (or with another one) can't send: its deliveries fail with
that error until the key is back.

## roll's reviewer

The design is in [reviews.md](reviews.md#rolls-reviewer-code-review-crate). Its reviews are
ordinary `Review`s by `{kind: "roll", name: "roll"}` with an `ai` record; its findings are threads.

```
ReviewAi = {mode: "standard" | "deep" | "max", chosen_by: "auto-heuristic" | "auto-model" | "settings" | "command",
            reasons: string[], speed: "fast" | "balanced" | "thorough", incremental: bool /* only what changed since its last review */,
            provider: "anthropic" | "openai_compatible", model, key: "hosted" | "byok",
            tokens: {input, output, cache_write, cache_read}, price_usd /* charged */, list_price_usd,
            skipped_files: [{path, reason}],
            details: {model, effort, requests, files_reviewed, findings,
                      dropped: {invalid, duplicates, unverified, low_confidence}, skipped_files},
            preview: null | {head /* the changeset's hex, as the preview's */, explained: [{page, why}],
                             unexplained: [{page, why}], unjudged: string[]} /* advice: which of its preview's changed pages the diff explains */,
            preview_read?: {provider, model, key, tokens: {input, output, cache_write, cache_read}, price_usd, list_price_usd,
                            unanswered: string | null /* why the model gave no answer */, left_out: [{path, reason}]}
                           /* set when `preview` was read after the review, from the diff's file list and hunk headers:
                              how, what it cost, and what of the diff it wasn't shown */}
ReviewerSettings = {enabled, mode: "auto" | "standard" | "deep" | "max",
                    auto: {deep_paths: string[], max_paths: string[], standard_below_lines, classifier: "heuristic" | "model"},
                    speed, auto_review, drafts, required, profile: "chill" | "assertive", ignore: string[],
                    instructions: [{path, text}], rules: string[], prompt: string | null, prompt_file: string | null,
                    model: string | null, secondary_model: string | null,
                    effort: null | "low" | "medium" | "high" | "xhigh" | "max", diagram, max_files}
Job      = {id /* aij_… */, repo_id, change_id, kind: "review" | "command" | "preview_read" /* a late read of the preview's results */,
            mode: string | null, full,
            state: "queued" | "running" | "done" | "failed" | "skipped", attempts, error: string | null,
            review_id: string | null, requested_by: string | null, created_at, updated_at,
            stage: "queued" | "indexing" | "chunking" | "reviewing" | "verifying" | "posting" | "done" | "failed",
            progress: null | {groups_done, groups_total} /* set once the diff is split into groups */}
Learning = {id /* lrn_… */, repo_id, path: string | null /* a glob */, text,
            source: "command" | "resolved" | "dismissed" | "api", created_by, thread: string | null, created_at}
UsageRow = {id, owner_id, repo_id, change_id, review_id, kind: "review" | "chat" | "explain" | "preview_read", mode, chosen_by, reasons, speed, provider,
            model, key_source, files_reviewed, input_tokens, output_tokens, cache_write_tokens, cache_read_tokens,
            provider_cost_usd: number | null /* unknown model rates */, list_usd, price_usd, free, capped,
            human_author, author, public, month /* YYYY-MM */, created_at}

GET   /v1/code/repos/{owner}/{repo}/reviewer → {effective: ReviewerSettings, settings: object /* stored */,
      file: object | null /* .roll/review.yaml's reviewer: section */, errors: string[],
      provider: null | {source: "hosted" | "byok", provider, model},
      jobs: {queued, running, last: Job | null}, index: null | {head: string | null, stats: {files, symbols, refs, trigrams}}}
PATCH /v1/code/repos/{owner}/{repo}/reviewer {…ReviewerSettings fields} → same      writers; 400 names the bad field
POST  /v1/code/changes/{id}/ai-review {mode?: "auto" | "standard" | "deep" | "max", full?: bool} → 202 {job: Job}
      writers; 409 landed/closed. Without `full`, only what changed since roll's last review is reviewed.
GET   /v1/code/changes/{id}/ai-jobs → Job[]                                          oldest first
GET   /v1/code/repos/{owner}/{repo}/learnings → Learning[]
POST  /v1/code/repos/{owner}/{repo}/learnings {text, path?} → 201 Learning          writers
DELETE /v1/code/repos/{owner}/{repo}/learnings/{id} → 204                           writers; 404 unknown
GET   /v1/code/repos/{owner}/{repo}/search?q=&regex=&case=&path=&limit=&rev=&context=&after= →
      {matches: [{path, line, text, before?: string[], after?: string[] /* with context=1-3: the lines around it */}], files_scanned,
       long_lines /* lines in those files that are too long for the `regex`, and weren't matched with it */,
       truncated /* it stopped before it had looked at every file: there may be more */, next: string | null /* then: where it goes on */,
       head: string | null /* the indexed head (default branch) */,
       rev: string | null /* the changeset searched (cs_…): link results here */,
       overlay: null | {base /* the indexed head */, files /* files of `rev` that differ, searched directly */}}
      literal and case-insensitive by default; `path` is a glob; `limit` 1-500 (default 100); 400 bad regex;
      `rev` (a branch, change head, changeset or commit; 404 unknown) searches that revision: files that differ
      from the default head are searched at `rev` (deleted ones drop out), the index answers for the rest.
      Matches are sorted by path, then line. A search answers after about two seconds with what it has: with
      `truncated: true`, no matches doesn't mean there are none. `after` (an answer's `next`, with the same other
      parameters) goes on from there; 400 for one that isn't. Files over 1 MB aren't searched. A `regex` isn't matched
      with lines over 4 KB, and one that takes more than 256 KB compiled not with lines over 1 KB. One over 1 MB is a 400,
      as is a bad one (`\w` and `\d` are all of Unicode's: `[A-Za-z0-9_]` and `[0-9]` take far less). 429 `busy` without a
      place ("Places").
GET   /v1/code/repos/{owner}/{repo}/symbols/{name} →
      {name, head: string | null /* the indexed head (default branch) */, definitions: [{name, path, line, kind}],
       references: [{path, count, lines: number[] /* its first few */}], definitions_truncated, references_truncated}
      where `name` is defined (50 at most, by path) and the files that use it (100 at most, most uses first), from
      the index of the default branch (as code search); 400 for an empty name, one with spaces or over 200
      characters; 422 without the index; 503 with `indexing: true`, after a second at most, while it's built.
GET   /v1/code/pricing → {currency, hosted: {standard: {per_file, min_per_review}, deep: {multiplier}, max: {multiplier}, chat},
      byok: {standard, deep, max, chat}, public_repos: {free_standard_reviews_per_month},
      human_monthly_cap: {standard, note}, spending_caps: {on_cap: string[]}, competitors: [...]}      public
GET   /v1/code/owners/{owner}/review-provider → {owner, provider, base_url, model, secondary_model, key_last4, key_ref, updated_at}
      every field but `owner` is null without one (hosted); 404 to anyone but the owner or admin (the key itself is never returned).
      `key_last4` for a pasted key, `key_ref` (the reference) for one in roll secrets
PUT   /v1/code/owners/{owner}/review-provider {provider?: "anthropic" | "openai_compatible", api_key, base_url?, model?,
      secondary_model?} → same      422 without ROLL_SECRET_KEY on the server; 400 openai_compatible without base_url + model
      `api_key` may be a roll secrets reference, `roll://ENV[/folder]/KEY` (or `roll://PROJECT@ENV/…`), exactly as
      `roll_secrets::Reference::parse` reads it (a malformed one, or ` roll://…`, is a 400). It's bound to the caller
      (a session, the operator token or a roll token that may reveal it; 403 otherwise, and for a roll code owner token),
      through the project whose canvas holds one of the owner's repositories and stands for it, and read as them on
      every review (`code:review:<owner>` in roll secrets' audit log and reach). Once they can't reveal it, the
      review says so instead of running. Nothing of it is stored here but the reference and who set it
      `base_url` can't carry credentials, and with an admin token it can't be a loopback, private,
      link-local or metadata address (400). Names resolving to one are refused on every connection;
      redirects aren't followed; answers over 16 MiB are refused. `ROLL_CODE_PROVIDER_ALLOW_PRIVATE=1`
      allows private endpoints (a self-hosted model on the operator's network).
GET   /v1/code/repos/{owner}/{repo}/reviewer → for readers who can't write, a custom `prompt` set
      through the API shows as "(hidden)"
DELETE /v1/code/owners/{owner}/review-provider → 204
      Auth for review-provider, billing and usage: the owner's own token (`rlc_…` of that owner) or the
      admin token (on an open local daemon everyone is the admin). Reads by anyone else answer 404 (so
      they don't learn what's configured); writes answer 401 without a token and 403 with another
      owner's or an app's token.
GET   /v1/code/owners/{owner}/billing → {owner, monthly_cap_usd: number | null, on_cap: "pause" | "byok_fallback" | "standard_only",
      month, spent_usd, remaining_usd: number | null, updated_at: number | null}
PUT   /v1/code/owners/{owner}/billing {monthly_cap_usd?: number | null, on_cap?} → same
GET   /v1/code/owners/{owner}/usage?month=YYYY-MM → {owner, month,
      totals: {reviews, chats, price_usd, list_usd, provider_cost_usd, free_reviews, capped_reviews,
               tokens: {input, output, cache_write, cache_read}},
      by_repo: [{repo, repo_id, count /* reviews and chat replies */, price_usd}], by_mode: {standard?: {reviews, price_usd}, deep?: …, max?: …},
      by_key: {hosted?: {count, price_usd}, byok?: …},
      cap: {monthly_cap_usd, on_cap, remaining_usd}, recent: UsageRow[] /* newest first, 25 */}
```

- **Commands** in a thread comment (`@roll review [mode]`, `@roll full review`, `@roll pause`,
  `@roll resume`, `@roll resolve`, `@roll explain`, `@roll fix`, `@roll don't flag …`, any other
  question) run for writers only; roll answers in the thread. `explain`, `fix` and questions are
  jobs (`kind: "command"`) metered as `chat`.
- **Other products' questions** run on the same provider choice, cap and prices as a chat reply
  (`Code::ask_model`): roll apps' "Why did it fail?" asks the model of the owner of the service's
  repo and is metered as `kind: "explain"` (counted in `totals.chats`).
- **A preview's results that come after roll reviewed the head** are read by a job of their own
  (`Job.kind: "preview_read"`, `requested_by: "roll previews"`, `review_id` the review it wrote
  onto): it sets that review's `ai.preview` and `ai.preview_read` and adds its lines under the
  body's header, and the `review` event goes out again with them. No new review, thread or
  verdict. It's metered as `kind: "preview_read"` (counted in `totals.chats`) at what its tokens
  cost, a chat reply's price at most (reviews.md, "Preview results").
- **On GitHub** (connected repos), the same commands work in a pull request's conversation and in
  inline review comments, for people GitHub reports as `admin`, `maintain` or `write` on the repo
  (anyone it can't vouch for is a reader and is ignored). Conversation commands are answered with a
  pull request comment; `explain`, `fix` and questions need a line, so there they get a pointer to
  inline comments instead. Inline commands are answered in the thread (posted as a GitHub reply).
- **Findings as data:** a comment roll wrote for a finding carries
  `finding: {severity: "bug" | "security" | "perf" | "style" | "nit", title, confidence: number | null /* 0–1, deep and max */}`
  next to its text (`**severity** · title`, then the explanation); other comments have `finding: null`.
- **Skipped files** (`ai.skipped_files`, `ai.details.skipped_files`) are `[{path, reason}]`: ignored by
  settings, binary, too large, no textual changes, declined by the model.
- **Human authors** (`UsageRow.human_author`, the monthly standard-review cap for people): a change's
  author is an agent — not a person — when the author name starts with `agent:`, ends in `[bot]`
  (GitHub Apps) or is `roll`, or when the change does a work item that an agent claimed. Everyone
  else is a person.
- **Events:** roll's reviews and threads go out as `review` and `thread` events like anyone's (a
  review's event repeats once its `ai` record is attached).

## Work items

```
WorkItem = {id, repo_id, repo, number /* shares the per-repo counter with changes */, title, body, labels: string[],
            priority /* 0 = P0 … 3 */, state: "open" | "claimed" | "review" | "done" | "closed",
            source: "native" | "github#123" | "gitlab#12" /* <host>#<number>: an issue on the repo's host */ | "linear#<Linear's issue id>" /* a preview note's issue roll made there */,
            github_url: string | null /* the issue's URL on any host (named from when GitHub was the only one) */,
            origin: null | {host: "github" | "gitlab" | …, number, url: string | null} /* the host's issue it came from */,
            outside: bool /* a GitHub issue whose author can't push (anyone could open it); MCP's lockdown withholds its text */,
            claimed_by: string | null, lease_until: number | null,
            assignee: WorkPerson | null /* the person who answers for it */, delegate: WorkPerson | null /* the bot doing it */,
            author: WorkPerson | null /* the person who opened it through the API; null for an import, a bot's or a token's */,
            duplicate_of: number | null /* the issue of the repo it was closed as a duplicate of */,
            milestone?: {number, title} /* the repo's milestone it's in (Milestones) */,
            blocked: number /* how many issues it waits on (…/blockers) aren't done or closed */,
            changes: string[], linked: {id, number, title, state}[] /* the same changes, named: those of its own repo that do
            it, and those whose description says they close it (GitHub's closing keywords: close, closes, closed, fix,
            fixes, fixed, resolve, resolves, resolved, then `#12` or `owner/repo#12`, outside code and HTML comments; 20 at
            most a change). Another repo's change never shows here. Landing such a change closes the issue as done: one in
            another repo only while both whoever wrote those words and whoever landed it (else who opened it) can write
            that repo then */,
            parent_id: string | null /* the goal it's part of */, acceptance: Acceptance[] /* [] when none */,
            created_at, updated_at}
WorkPerson = {kind: "person" | "bot", id /* own_… or bot_… */, name /* a person's name; a bot's handle, owner/handle from another owner */, display_name}

GET   /v1/code/repos/{owner}/{repo}/work?state=&label=&author=&assignee=&milestone=&sort=&direction=&page=&before=&q=&limit= → WorkItem[]    state: one or several, comma-separated; sort, direction, page: as the changes list's (no sort: the board's order below); milestone: in that one (its number; `none`: in none; `*`: in any); label: with it, any case; author: opened by that person, assignee: assigned to them (names, any case; `@me` is the caller, 400 for one that's no person or bot; assignee `none`: to nobody); label, author and assignee at most 100 bytes; before: numbered below it (the next page); q: the title holds each of its words, any case (at most 200 bytes, the first 10 words); limit 1–500 (500); finished items only (done, closed) come newest first, anything else in the board's order (claimed, open, review; then priority, number); 400 for another state or limit
POST  /v1/code/repos/{owner}/{repo}/work {title, body?, labels?, priority?, parent_id?, acceptance?} → WorkItem
      parent_id: the goal it's part of (its id or number, same repo); acceptance: Acceptance[] (Goals).
POST  /v1/code/repos/{owner}/{repo}/work/claim {agent, labels?, lease_s?} → WorkItem | 204
GET   /v1/code/repos/{owner}/{repo}/work/{number} → WorkItem
GET   /v1/code/work/{id} → WorkItem · PATCH {title?, body?, labels?, priority?, state?, assignee?, delegate?, parent_id?, acceptance?,
      duplicate_of?: number | null, milestone?: number | null} → WorkItem    `duplicate_of`: another issue of the repo (closes this one unless `state` is given;
      reopening drops it). `milestone`: one of the repo's milestones (its number, open or closed; 400 for none), or null.
      assignee: a person's name who can read the repo, or null (400 otherwise). delegate: a bot (its id,
      handle or owner/handle; 400 `not_a_bot`), or null. Delegating asks the bot as the caller (Bots): in the
      same write its session on the issue and a `delegate` turn, and the caller answers for it when nobody
      does; 403 `cannot_summon` when the caller may not summon it, it can't reach the repo, or the caller is a
      bot that isn't the goal's lead (Goals). Changing or clearing the delegate stops the previous bot's session there.
      A lead's turn delegating a top-level issue to itself takes it as a goal for the person waiting on the turn,
      who answers for it (403 `beyond_your_rights` unattended, 403 `cannot_summon` when they don't write the
      repo, 409 `taken` when another bot has it).
POST  /v1/code/work/{id}/heartbeat | /release | /complete {agent?} → WorkItem
```

## Bots

Named AI teammates (docs/code/bots.md is the design; these are its slices 1 to 10). A bot belongs to
an owner: an org's bot, or a person's own (`personal`). The dashboard's types are `lib/bots-api.ts`,
field for field. Errors from these routes also carry `code` (`{error, code}`), and a bot someone may
not see is a 404, never a 403. People are named by their owner name. "Member" is `Code::manages` or
a member of the owner (an org's people; the person for a personal bot); "admin" is `Code::manages`,
never a bot. A bot's own token (`agent:<handle>`) reads as a member and manages nothing (403), but
for one exception: in a turn whose person manages the owner and waits on it, it changes bots as
that person could (docs/code/bots.md §4.4: "a bot's turn" below).

```
Home        = {kind: "machine", id, label /* the machine's name */} | {kind: "sandbox", id /* machine id, even asleep, or null until provisioned or once removed */, size /* one of the server's sandbox sizes (GET …/sandboxes) */, label}
            | {kind: "role", role, id /* the machine with it now, or null */, label /* "The Management machine (ada-mbp)" */}
HomeInput   = {kind: "machine", id /* one of the owner's machines */} | {kind: "sandbox", size? /* one of the server's sandbox sizes; none: its first */}
            | {kind: "role", role /* a machine role (docs/code/agents.md, "Roles"): each turn runs on the machine with it then */}
            A bot made with no home gets {kind: "role", role: "management"} when one of the owner's machines has that role;
            GET …/bots/options lists that home first.
BotAccess   = {repo /* "owner/name" */, level: "read" | "write"}
BotAccessInput = {mode: "full"} | BotAccess[] /* up to 200 selected repos. [] grants none. */
BotAccessSettings = {mode: "full" | "selected", manage: boolean, repos: BotAccess[], selection_limit: number,
                     available: BotAccess[] /* options for an admin editing a selection. Otherwise empty. */}
BotBudget   = {monthly_usd: number | null /* on a key, null is $50 a month */, session_usd: number | null, turn_minutes /* 60: a turn past it is interrupted */,
               goal_children /* a lead's cap on one goal's issues (and a plan's), 1 to 200; 30 */}
DisplayState = "thinking" | "working" | "needs_you" | "blocked" | "done" | "failed" | "stopped" /* its last turn was stopped */
  /* with no active turn, a last turn `refused` reads "blocked" when a person can fix its reason (asker_no_plan, no_access,
     no_endpoint, no_pool, no_home, estop, cap), "stopped" when a person decided (declined, bot_stopped, personal_bots_off),
     else "failed" (docs/code/bots.md §2.3) */
Avatar      = {kind: "generated", seed: string | null /* which face: up to 64 of a-z, A-Z, 0-9, - and _ */,
               color: "blue" | "sky" | "teal" | "green" | "lime" | "yellow" | "red" | "pink" | "violet" | "slate" | null /* null: drawn from its name */}
Bot = {id /* bot_… */, owner, handle, display_name, role, avatar: Avatar,
       visibility: "public" | "members", state: "active" | "paused" | "stopped", estop /* its own emergency stop */,
       can_lead, personal, owner_user: string | null /* a personal bot's person */, access_mode: "full" | "selected",
       provider, model: string | null, effort: string | null, credential, endpoint_id: string | null,
       teammates, home: Home, home_online, allow: string[], fix_checks, budget: BotBudget,
       instructions_rev, busy /* open sessions with a turn not yet ended */, display: DisplayState /* its most urgent open session's */,
       created_by, created_at, updated_at, as_of /* ms: when the server read this record; of two, the later read is the newer */,
       usd_month /* this month's turns' usage.usd (keys only) */, last_activity: number | null,
       waiting: {reason, text, resume_at: number | null /* s; the dashboard words it */} | null /* its oldest held turn's */,
       chat?: ChatSummary | null /* the caller's own chat with it: null before they wrote to it (and for a caller who
                                   can't chat: an org's token); absent in a `bot` event that isn't the caller's own */,
       reports_to: string | null /* the lead it reports to (a handle; bots.md §5.11) */, team: string[] /* the bots that report to it, by handle */,
       platform: BotPlatform}
BotPlatform = {enabled, products: string[] | null /* null: every one in available */, projects: string[] | null /* prj_…, at most 20;
                 null: every project its person reaches (and new ones) */, available: string[] /* what this deployment runs that a bot
                 may reach */, reaches: string[] /* what its turns reach now: empty when off or no platform here */}
               /* a bot's reach into roll's platform (bots.md §5.14): its turns' `platform` MCP server, a grant within the turn's person */
ChatSummary = {id /* bss_…: the chat */, active: boolean /* has an unfinished turn, even while waiting */,
               display: DisplayState, updated_at, as_of /* as Bot.as_of */,
               last: {text /* the first line, plain, ≤ 200 characters */, at, from: "bot" | "me" | "roll" | "asked" | "answered",
                      by: string | null /* the other bot whose words the line is (a handle): set for "asked" and "answered" only */} | null
                     /* the newest turn's: the bot's answer once it reported ("bot"); else roll's words for an end without one (a
                        failure, a refusal); else what was asked: "me" for the person's own words, "roll" for a schedule's
                        or a carry-on's, "asked" for another bot's message to this one (origin `exchange`: `by` sent it),
                        "answered" for the answers coming back to what this one sent (origin `bot`: the first answer's words,
                        never roll's label around them, and `by` the bot that gave it). A stopped turn's last word is what was asked. */,
               unread /* the bot's finished replies (done, failed, refused) and the requests it raised since the person
                         last read the chat (`…/chat/read`, or writing to it) */}
BotCreate = {handle, display_name? /* left out or empty: the handle in words, capitalised ("doc-writer" → "Doc writer") */, avatar?: Avatar /* null: a generated face with no seed */, role?, visibility? /* "public" */, can_lead?, provider, model?, effort?, credential?,
             endpoint_id?, teammates?, home: HomeInput, instructions /* at most 64 KiB */, access?: BotAccessInput, budget?,
             reports_to?: string | null /* a lead of the owner; a lead's turn making a bot: that lead unless said */}
BotPatch  = any of BotCreate's fields but instructions and access, plus allow?: string[] /* bots that may summon it: ids or "owner/handle" */, fix_checks?,
            platform?: {enabled?, products?: string[] | null, projects?: string[] | null}
            /* platform: an admin's or the person's (a bot's turn: 403 not_yours_to_change); 400 bad_product outside its list (never
               access, agents, code, mcp or packages) */
            /* reports_to: 400 when it names no lead of the owner, 400 `cycle` when that lead reports (through its leads) to this
               bot, 400 `too_deep` past 8 leads up; a bot that stops leading, or is deleted, leaves its team with none */
BotAction = {id /* bac_… */, kind: "bot.created" | "self.updated" | "bot.updated" | "bot.paused" | "bot.resumed" | "routine.created"
             | "routine.updated" | "routine.removed" | "resource.created", target /* bot_…, bsc_…, or <product>:<id> for what it made on
             roll's platform */, text /* roll's one line: "Made @ivy" */, at, undone_at: number | null, undoable,
             link: string | null /* resource.created: its card on its project's canvas */}
Exchange  = {id /* bex_… */, bot /* the receiver's handle */, owner, from /* the sender's handle */, mode: "ask" | "work" | "tell", message,
             state: "sent" | "running" | "answered" | "stopped" | "stalled" | "failed", reply: string | null /* the receiving turn's report's
             first lines, at most 4,000 characters; roll's words for a stall or a failure */, turn: string | null /* the receiving turn */,
             at, ended_at: number | null}
Instructions = {rev /* 0: none */, text, edited_by, created_at, revisions: {rev, edited_by, created_at}[] /* newest first, 100 */}
InstructionsRevision = {rev, text, edited_by, created_at}
MemoryEntry = {id /* bmm_… */, repo: string | null, text, private, source: {kind: "turn", turn, session} | {kind: "person", user},
               edited_by: string | null, untrusted /* a turn wrote it while it held untrusted text: loads fenced */,
               confirmed_by: string | null /* the admin who vouched for it */, created_at, updated_at}

GET    /v1/code/agents/{owner}/bots → Bot[]                     member; 404 others (401 anonymous)
POST   /v1/code/agents/{owner}/bots BotCreate → 201 Bot          admin (403 others); a bot's turn (bots.md §4.4): its access at most
       the bot's own within its person's, never `credential`, `endpoint_id`, `teammates`, `allow`, `budget` or `can_lead` (403
       `not_yours_to_change`), unsaid choices defaulted on the server; at most 5 per person's ask (429 `too_many_bots`).
       In an owner that isn't the bot's own → 202 {approval}: its person's placement card (bots.md §4.5), made as them on
       `space:<owner>` (`answer.place.made.bot`); `visibility` is `members` unless it says `public`. 403 `not_your_space`
       (an org its person isn't in), `personal_bots_off`. Every other bots route there is a 403 `not_its_owner`
       400 `bad_handle` (1–39 of a-z, 0-9 and -, not starting or ending in -; not a reserved name,
       the owner's own name or one of an org's people), 409 `handle_taken`, 400 `no_home` (a machine
       that isn't the owner's), 400 `no_model` (a model the home's provider doesn't list), 413 `too_large`,
       403 `beyond_your_rights` (access past the caller's own; an org's bot reaches only the org's repos).
       An owner that's a person makes a personal bot. `settings`, `me`, `seats`, `audit`, `options`, `test`, `estop`,
       `requests`, `pool`, `inbox` and `digest` are routes, never handles.
GET    /v1/code/agents/{owner}/bots/{handle} → Bot              member
PATCH  /v1/code/agents/{owner}/bots/{handle} BotPatch → Bot     admin; a new handle renames its tokens too; a new budget wakes turns held on it.
       A bot's turn: its own display_name, avatar, role, model and effort; another bot's, and its reports_to (403
       `not_yours_to_change` for anything else). `can_lead` alone on another bot → 202 {approval: BotRequest}: its person decides
DELETE /v1/code/agents/{owner}/bots/{handle} → 204              admin: stops its turns and sessions, deletes its tokens, access, instructions, inbox and reservations; keeps its audit.
       A bot's turn → 202 {approval: BotRequest} ("@lead wants to delete @ivy"): done as its person on their yes
POST   /v1/code/agents/{owner}/bots/{handle}/pause → Bot        admin, a bot's turn: `paused`; its new turns hold (`paused`), a running one finishes;
       what its turns sent other bots stops
POST   /v1/code/agents/{owner}/bots/{handle}/resume → Bot       admin, a bot's turn: `active`; its held turns look again at once
POST   /v1/code/agents/{owner}/bots/{handle}/estop {on} → Bot   on: a member (403 a bot), off: an admin (403 a member). On stops every open session
       of the bot in one write (as `…/stop` does) and refuses its turns (`estop`) until it's off. 400 without `on`.
GET    /v1/code/agents/{owner}/bots/{handle}/access → BotAccess[]                     member. An admin sees the configured selection. Other readers see only the intersection with their rights.
       ?view=settings → BotAccessSettings                                            Same permissions. Includes the mode even when no repos are available.
PUT    /v1/code/agents/{owner}/bots/{handle}/access BotAccessInput → BotAccess[]      admin. 403 `beyond_your_rights`. A bot's turn can propose a list only → 202 {approval}
GET    /v1/code/agents/{owner}/bots/{handle}/github/repos?q=&into= → {status: "ok", owner, installations, repos, install_url, truncated}
       | {status: "install_app", reason: "not_installed", owner, text} | {status: "unavailable", reason}
       the bot's own turn only, any turn (docs/code/bots.md §4.6), through the owner's one GitHub connection (`GET
       /v1/code/owners/{owner}/github/repos`' answer, a row's `connected_repo` only when the turn's person reads it): an org
       bot's org, a personal bot's turn space or its person's own (`into` names another the person is in). Nothing bound: a
       status, and the owner's one ask for its admins (`GET …/owners/{owner}/github` `waiting`), never an error; binding an
       installation wakes the bot. 403 `not_a_bot` (any other caller), `not_yours` (another bot's), `not_a_turn`,
       `github_off` (the bot's `github_signin` is off), `no_person` (the operator's turn), `outside_its_org`,
       `beyond_your_rights` (the person isn't in that owner); 404 without roll's GitHub App
POST   /v1/code/agents/{owner}/bots/{handle}/github/import {repo: "owner/name", installation_id?, into?, name?, level?: "write" | "read", visibility?: "private"}
       → 202 {status: "awaiting_approval", request: BotRequest}
       | 200 {status: "install_app" | "not_in_connection" | "already_imported" | "unavailable", …}
       the same callers. The owner it goes into is the one `installation_id` is bound to (else `into`, else the turn's
       space); an installation bound to an owner the person isn't in, or nobody, and a repository its token doesn't reach,
       are the same `not_in_connection` (nothing probes across tenants). Then the person's rights (write on that owner,
       docs/code/bots.md §4.5's `place::decide`), then one card showing the visibility it gets (private when asked, else as
       on GitHub; `"public"` is 400 `bad_visibility`): into the turn's own space an `approval` card ("Import acme/app as
       acme/app (private) and give @rev write"); anywhere else, or from a turn holding outside text, the placement card
       (`place`, options `space:<owner>`). Nothing is imported before the person's yes, and everything is checked again at
       it. 403 `beyond_your_rights`, `outside_its_org`, `not_your_space`, `personal_bots_off`, `personal_work_off`; 409
       `name_taken`
POST   /v1/code/agents/{owner}/bots/{handle}/orgs {display_name, name?}
       → 202 {status: "awaiting_approval", request: BotRequest /* its `org`: {name, display_name} */}
       a personal bot's own turn in its person's own chat (docs/code/bots.md §4.7): offer to make an org for them. The handle is
       `name` or the name's, else the first free one like it. Nothing is made before the person answers the card `create`
       (`{option: "create", name?}`: another handle, 400 `bad_name`, 409 `name_taken` with the card still open) in their signed-in
       session; it's made as them (their own `POST /v1/orgs`), and `answer.org` is `{name, display_name}` or `{error, code}`.
       403 `not_a_bot`, `not_yours`, `not_a_turn`, `not_your_chat`; 400 `bad_name`; 409 `name_taken`
GET    /v1/code/agents/{owner}/bots/{handle}/instructions → Instructions              member
GET    /v1/code/agents/{owner}/bots/{handle}/instructions/{rev} → InstructionsRevision member; 404 no such revision
PUT    /v1/code/agents/{owner}/bots/{handle}/instructions {text, base_rev} → Instructions
       admin, a bot's turn: a new revision when `base_rev` is the latest (409 `stale_rev` otherwise; the same text adds none). 413 `too_large` (64 KiB).
GET    /v1/code/agents/{owner}/bots/{handle}/memory?repo= → MemoryEntry[]             member; newest first (500 at most); `repo` ("owner/name"): that repo's only
POST   /v1/code/agents/{owner}/bots/{handle}/memory {text, repo: string | null} → 201 MemoryEntry
       the bot itself with a turn's token (its source is that turn), or an admin (its source is them). An admin's `repo` is
       one the bot has access to (400 otherwise), null for everywhere; a turn's is always its turn's repo (null or that repo;
       400 any other), and `untrusted` when the turn held anything untrusted (bots.md §7.8). An admin's from a token (a
       scoped or OAuth grant, the operator's too, or an owner token) is `untrusted` and must name `repo` (400 for null:
       confirming it with `owner_wide` makes it owner-wide); only an admin's session (or the operator's own token) adds a
       trusted or owner-wide one. Private when it names a private repo, or the bot learned it in one (its turn's subject)
       or in a chat of a members-only bot. 413 `too_large` (2 KiB), 429 `memory_full` (500). The audit row (`memory.add`)
       says whether it's `untrusted`, and names a token's grant or owner token (`by`).
PATCH  /v1/code/agents/{owner}/bots/{handle}/memory/{id} {text} → MemoryEntry         admin; `edited_by` is them
POST   /v1/code/agents/{owner}/bots/{handle}/memory/{id}/confirm {owner_wide?: boolean} → MemoryEntry
       admin: no longer `untrusted` (`confirmed_by` is them), and with `owner_wide` for every repo (`repo: null`). 400 a
       non-boolean `owner_wide`, 404.
DELETE /v1/code/agents/{owner}/bots/{handle}/memory/{id} → 204                        admin
POST   /v1/code/agents/{owner}/bots/{handle}/copy {to, handle?} → 201 Bot             who manages both owners, in their
       session (403 `needs_session` for any token): a new bot of `to` (bots.md §2.4); the original stays. 400 for its own
       owner, 404 for an owner they aren't in, 409 `handle_taken` (give another `handle`).
GET    /v1/code/agents/{owner}/bots/{handle}/schedules → ScheduledAsk[]               member; oldest first
POST   /v1/code/agents/{owner}/bots/{handle}/schedules ScheduledAskInput → 201 ScheduledAsk
       admin, as a person (403 an org's token and the operator: each run acts within its maker's rights); a bot's turn makes
       one for its person, who's its maker (bots.md §5.12). 400 a bad cron (five fields) or timezone, 400 `too_often` (two
       firings under 15 minutes apart), 400 an `at` less than a minute ahead, 400 an unknown `only_if`, 409 `too_many` (20 a
       bot, 5 of them one person's), 413 `too_large` (16 KiB).
PATCH  /v1/code/agents/{owner}/bots/{handle}/schedules/{id} Partial<ScheduledAskInput> → ScheduledAsk
       admin, as a person: the editor becomes its maker; turning it on clears `note`. A bot's turn: only its person's own (404 others).
       `rev` (the one it was read at): 409 `stale` when it changed since. A paused routine (`untrusted`) whose person saves
       words of their own with it, in their session, is confirmed by that (bots.md §5.12).
DELETE /v1/code/agents/{owner}/bots/{handle}/schedules/{id} → 204                     admin, a bot's turn (its person's own); a run under way stops
POST   /v1/code/agents/{owner}/bots/{handle}/schedules/{id}/run {key} → 201 Turn      admin: runs it now (200 and the same turn for the same `key`).
       409 `schedule_off` when its maker can no longer manage the bot: it turns off, and `note` says why.
       Each run (a firing or this) is one unattended turn in its maker's chat with the bot (`origin: "schedule"`,
       `asked_by: null`, `principal`: its maker), after the turns before it, paid by the owner's unattended setting,
       never anyone's plan, and counted against pacing, budgets and caps like any turn. `last.session` is that chat.
       Run now skips `only_if`. A firing whose `only_if` fails asks nothing: `note` says why ("Skipped: …"). A `once`
       routine turns itself off after its run ("Ran once.").
GET    /v1/code/agents/{owner}/bots/{handle}/exchanges → Exchange[]
POST   /v1/code/agents/{owner}/bots/{handle}/exchanges {to /* a handle, or owner/handle */, mode? /* "ask" */, message} → 201 Exchange
       the bot's own turn under way only (403 `not_a_turn` for anyone else; 409 `turn_ended`): a message to another bot,
       run as a turn in the root person's chat with it (origin `exchange`, `relayed_by` the sender), within the least of
       its rights and that person's (bots.md §5.10). 200 and the first exchange for the same message to the same bot in
       one person's ask. 403 `cannot_summon` (the person couldn't ask it themselves), 409 `ancestor` (itself, or a bot on
       the way here), 409 `too_deep` (3 bots), 429 `too_many_messages` (12 for one ask), 413 `too_large`. A receiving turn
       with no progress for 4 hours ends `stalled`. Once the sending turn has ended and every ask and work it sent has,
       one turn in its session (origin `bot`) carries every answer, labelled. GET: what this ask's turns of the bot sent;
       answers read here aren't brought back.
POST   /v1/code/agents/{owner}/bots/{handle}/actions/{id}/undo → BotAction
       the person the turn worked for, or an admin (404 others; 403 a bot): undoes it exactly. 409 `undone`, `in_use` (a
       bot it made has worked since), `not_undoable`. A receipt on the person's own profile (`profile.saved`,
       `profile.forgotten`) is the person's alone: 404 for the owner's admins too.
GET    /v1/code/agents/{owner}/bots/{handle}/profile → BotProfileRead
       the bot's own turn only, for the person it works for (403 `not_a_turn` for anyone else: its admins, another bot, the
       person's own token; 404 a turn for no person). In their own signed-in chat with it (`in_chat`): their confirmed
       `preferences` and `notes` (both empty, `preferences_off` and `notes_off` true, when they keep them from bots that
       aren't theirs, or it's another person's own bot); elsewhere nothing (`preferences: []`, `notes: null`). `facts` (what
       their own bot learned about their setup) only to their own bot's turn for them whose run is theirs alone (their chat, or a
       bot that isn't public) and that holds nothing untrusted; otherwise `[]` and `facts_off`. bots.md §7.9
POST   /v1/code/agents/{owner}/bots/{handle}/profile {kind: "preference" | "note", text} → 201 {status: "waiting_on_person", entry: ProfileEntry (pending), action, approval: BotRequest}
       the entry loads nowhere until the person answers its card (`profile_confirm`) `confirm`, or confirms it on their page.
       {kind: "secret", name} → 202 {status: "waiting_on_person", approval: BotRequest}: a card (`profile_secret: {name, project,
       environment, command}`) naming the person's own profile project (made on first use, kept by id); its `saved` answer is a
       409 `not_saved` until the key is there. A body with `text` or `value`, or a name past 64, is a 400. Only in the person's
       own chat (403 `not_your_chat`), from a turn that holds nothing untrusted, by its row or its token's live flow-guard mark
       (403 `untrusted_turn`; the flow guard holds it too: `flow_guard`; a note goes to its card all the same, which says the
       conversation holds words from outside). After the turn read private data (its token's
       live `private` mark) the card says it may carry an org's code out, and an org's bot's note is a 403 `org_private`. 409 `no_secrets` (no roll secrets), `profile_project`
       (their project has another member). 413 `too_large` (2 KiB), 429 `too_many_pending` (20 of a bot's waiting for the
       person; their own entries keep their 200, `profile_full`), 429 `too_many_cards` (10 profile cards open). A receipt
       with Undo, and no row in the owner's audit log unless it was refused.
       {kind: "connection", service} or {kind: "connection", url, name?} → 202 {status: "waiting_on_person", approval: BotRequest}:
       a card (`profile_connect: {service, url, name, shown}`, options `connected` and `decline`) for the person to sign in to
       their own Linear (or any MCP server's https URL) themselves, through `POST /v1/mcp/me/connections` (docs/mcp.md, "A
       person's own connections"); `connected` is a 409 `not_connected` until they are. Only their own bot (403 `not_personal`),
       as above otherwise; 409 `no_platform` without roll's platform. bots.md §7.9
       {kind: "fact", text} → 201 {status: "learned", entry: ProfileEntry} (200 when the same words were kept already: learned
       again): one line about the person's setup, kept at once with no card and no receipt. Only their own bot working for
       them (403 `not_personal`), in any of its turns for them, from a turn that holds nothing untrusted (403 `untrusted_turn`).
       400 `looks_secret` (a credential's shape), 413 `too_large` (280 bytes). Past 40 facts the one learned longest ago goes.
DELETE /v1/code/agents/{owner}/bots/{handle}/profile/{id} → {status: "forgotten", action}
       as POST: forgotten, undoable for 7 days. 404 not the person's. A fact: as a fact's POST, `{status: "forgotten"}`, no
       receipt (it's in `Profile.forgotten` a week).
GET    /v1/code/me/profile → Profile (`facts`: what their own bots learned, newest learned first)   the person (any credential of theirs that isn't a bot's or an
       agent's; the operator: 404, it isn't a person; an org's token: 403)
POST   /v1/code/me/profile {kind: "preference" | "note", text} → 201 ProfileEntry   the person, in their session (403 `needs_session`)
DELETE /v1/code/me/profile?kind=fact → 204                           the person, in their session: every fact their bots learned, gone
       for good at once ("Forget everything"); 400 without `kind=fact`
PATCH  /v1/code/me/profile/{id} {text} → ProfileEntry                the person, in their session; the source becomes them
DELETE /v1/code/me/profile/{id} → 204                                 the person (any credential of theirs); kept 7 days in
       `Profile.forgotten` (each with `forgotten_at`), then deleted
POST   /v1/code/me/profile/{id}/restore → ProfileEntry                the person, in their session: an entry forgotten in the last
       7 days (by them or a bot) back as it was (a pending one still waits for their yes); 404 otherwise
PUT    /v1/code/me/profile/settings {other_bots: boolean} → Profile   the person, in their session
POST   /v1/code/me/profile/{id}/confirm → ProfileEntry                the person, in their session: a bot's pending write kept (it loads
       from now on), its card withdrawn
GET    /v1/code/agents/{owner}/bots/{handle}/audit?before= → AuditEntry[]             admin; newest first, 50 a page
GET    /v1/code/agents/{owner}/bots/{handle}/usage?month=2026-12 → BotUsage            member; the month's turns that ran (this month by default; 400 a bad month)
GET    /v1/code/agents/{owner}/bots/usage → BotsDays                                   member; each bot's last 30 days, today the last
GET    /v1/code/agents/{owner}/bots/{handle}/chat?before=&limit= → Chat
       the caller's own chat with the bot (a person; the operator's is the bot's maker's; a bot's, when the bot's
       allow list names it: 403 `cannot_summon` otherwise). One per (bot, person), never closed; nobody else reads it,
       an admin neither. A page of turns, the newest `limit` (30; at most 100) before the turn `before` (its `seq`), oldest
       first in the page; `older` is the next `before` (null at the start). An empty chat (`id: null`) before their first message.
POST   /v1/code/agents/{owner}/bots/{handle}/chat {message, key, model?} → 201 Turn
       a message to the bot in the caller's chat (made at the first): a steer when their own turn's run is under
       way (running or waiting; 200, the turn steered: its `steers`), else a turn queued after the ones before it (201). The same `key` again
       answers the same turn (200). Writing to the chat reads it (`unread` 0). Turns run one at a time, in order,
       in the repo the bot may write first (then by name) of those it may act in within the caller's rights, or
       in none (no checkout: it still answers). 403 `cannot_summon` (a bot the allow list doesn't name), 413 `too_large`.
       409 `answer_required` if a question opened before the steer. Keep the draft, refresh the chat and let
       the person answer the question by request id.
POST   /v1/code/agents/{owner}/bots/{handle}/chat/stop → Chat
       the caller's turn under way is interrupted (as `…/sessions/{id}/stop` does) and what's queued behind it stops;
       the chat stays, reads `stopped`, and the next message is a new turn.
POST   /v1/code/agents/{owner}/bots/{handle}/chat/fresh → Chat
       the next turn begins a new conversation with the bot, told nothing said before: a `fresh` marker after the
       newest turn that started (none before any did; again with nothing run since, the same one). Nothing is deleted.
POST   /v1/code/agents/{owner}/bots/{handle}/chat/read → 204
       the caller has read their chat up to now (`unread` 0). Idempotent; one write; no event.
GET    /v1/code/agents/{owner}/bots/{handle}/sessions?open=1&before= → SessionSummary[]   member; newest first, 50 a page;
       work only (change and issue sessions): a chat is never here
GET    /v1/code/agents/{owner}/bots/{handle}/sessions/{id} → Session   member; anyone else who sees the bot and reads the subject's repo; 404 otherwise
       (and for a chat: it's `…/chat`'s)
POST   /v1/code/agents/{owner}/bots/{handle}/sessions {subject: {kind: "change" | "work", id /* a change's or issue's id */}, message, key, model?}
       → 201 Session (200 and the same session for the same `key` from the same person)
       a writer of the subject's repo the bot may act in. 400 any other subject (a chat is `…/chat`), 403 `cannot_summon`,
       409 `session_open` (it has an open session on that subject: message it; the message names it), 413 `too_large`.
POST   /v1/code/agents/{owner}/bots/{handle}/sessions/{id}/messages {message, key, model?} → Turn
       a steer when the same person's turn's run is under way (running or waiting; sent on its next step: the
       turn's `steers`), else a new queued turn after the ones before it; its repo's writers'. 409 `session_closed`
       or `answer_required` (answer the open question by request id).
POST   /v1/code/agents/{owner}/bots/{handle}/sessions/{id}/stop → Session
       a writer of its subject's repo, one of the owner's members, or someone who asked it (403 others):
       queued turns stop at once and the session closes; a running turn is interrupted on its home, `stopping`
       until the mirror shows the run ended (or 10 minutes, for a home that stays offline), then `stopped`.
POST   /v1/code/agents/{owner}/bots/{handle}/sessions/{id}/report Report → 204
       the turn's own token only (403 any other caller; 409 `not_your_turn` for another turn's token or a turn
       that has ended): the bot's terminal call. The turn ends when its run does.
```

```
ScheduledAskInput = {message, cron /* five fields */ | at /* s: once, at that minute (UTC), at least a minute ahead */, timezone? /* IANA, "UTC" */,
                     enabled? /* true */, only_if?: "default_branch_moved" | "open_changes" | null /* checked before the model runs */}
ScheduledAsk = {id /* bsc_… */, bot, message, cron, timezone, enabled, once, only_if: string | null, next_run_at: number | null /* s; null when off */,
                last: {at, session, display: DisplayState} | null, note: string | null /* why it turned itself off */,
                created_by /* its maker: the last to set it up or edit it */, created_at, updated_at}
Mentionable = {kind: "person" | "bot", id /* a person's owner name; a bot's id */, name /* what follows the @: `owner/handle` for another owner's bot */,
               owner: string | null /* bots: whose */, display_name, role: string | null, avatar: Avatar | null,
               busy: number | null /* bots: as Bot.busy */, hold: string | null /* bots: why a turn would wait now */}

GET    /v1/code/repos/{owner}/{repo}/mentionable?q= → Mentionable[]
       reader (404 others); at most 20, `q` narrowing by name. Bots only where the caller's mention would start
       their work (the same rule as a comment's: a writer, a bot the bot allows), the repo's owner's then the
       caller's own; then the repo's owner (a person) or the org's members the caller may see.
```

A bot's token is an owner token named `agent:<handle>` (Auth, below). Its rights on a repo are the
least of the bot's own access, the rights now of whoever asked (a turn's principal) and, for a
personal bot, its person's: worked out on every request, never cached.

An admin creating a bot gets **Full access** by default. It includes the owner's current and
future repositories. Personal bots also follow their person's organization memberships in
organizations that allow personal bots. The highest level is write. A bot creating a teammate
can grant at most its current effective selection and cannot enable Full access. Passing an
array replaces the selection and disables Full access. Older bots retain their selections.

```
Subject        = {kind: "change" | "work" | "chat", id /* a chat's: null */, repo: string | null, number: number | null,
                  title /* a chat's: "Chat"; "" for a change or issue that's gone */}
SessionSummary = {id /* bss_… */, bot, handle, owner, subject: Subject, open, ended: "done" | "stopped" | "failed" | "closed" | null,
                  display: DisplayState /* needs_you while a request is open */, waiting_for: string | null /* the person an open request waits for */,
                  held: {reason, text, resume_at: number | null} | null /* its oldest held turn's, as Bot.waiting */,
                  halted: {state: "refused" | "failed" | "stopped", reason: string | null, text} | null
                          /* with no turn under way, its newest turn's end when that was refused, failed or stopped (`text` its reason_text) */,
                  branch: string | null, change_id: string | null,
                  turn_count, started_by, created_at, updated_at /* s: when it last moved: a message, a turn's end (not a step) */,
                  as_of /* ms: when the server read it (an event or an answer); the client keeps the later read, never the
                           later updated_at, which a step or a report doesn't move */}
Session = SessionSummary & {tracking: string | null /* its tracking comment */, thread_id: string | null, turns: Turn[], requests: BotRequest[] /* oldest first */,
           live: SessionLive | null /* the turn under way; null when none */,
           logs: WorkLog[] /* each of its latest 10 turns that ran, newest first, its own plan and steps; members only ([] for others) */}
Chat    = Session & {older: number | null /* the `before` of the page before this one */,
           fresh: {at, after /* the seq of the newest turn before it */}[] /* where the person started fresh, oldest first; the latest 50 */,
           read_at: number | null, summary: ChatSummary | null}
          /* turns: one page (see `…/chat`); requests: the page's turns' and every open one */
Turn    = {id /* btn_… */, session, seq, origin: "mention" | "chat" | "schedule" /* a scheduled ask, in its maker's chat */ | "carry_on" /* the continuation after a plan's limit */
           | "exchange" /* another bot's message (relayed_by) */ | "bot" /* the answers to what it sent */ | "progress" /* a goal's line from its
           lead, written by roll with no model: done at once, its message and report's summary the line */ | …, asked_by: string | null, principal, attended, message,
           relayed_by: string | null /* the bot that sent it (a handle) */, root_turn: string | null /* the person's turn its chain started from */,
           exchanges: Exchange[] /* what it sent other bots; [] outside a chat */, actions: BotAction[] /* what it changed of bots and routines */,
           agents: {thread, title, state}[] /* the agents its run started (bots.md §5.13), as the mirror had them when it ended (one
                                               still going then is "stopped"; at most 16); [] while it runs (`live.agents` has them)
                                               and for a turn that started none. As private as the turn */,
           model: string | null, state: "queued" | "dispatching" | "running" | "waiting" | "held" | "stopping" | "done" | "failed" | "stopped" | "refused",
           reason: string | null /* no_report, needs_input, stopped, turn_minutes, home_refused, clone_failed, agent_no_checkout; and the credential's and the limits' (Settings, below) */,
           reason_text: string | null /* the words its end or hold showed (a chat has no tracking comment); null for a plain done
                                        (its time is ended_at − started_at); never "below": "It needs an answer to go on.",
                                        "It reported that it couldn't finish." */,
           resume_at: number | null /* a held turn's: when it looks again (`plan_paced`, `plan_limit`, `pool_limited`: the reset, seconds) */, credential: TurnCredential | null, home: Home | null,
           thread_id: string | null, run_id: string | null,
           loaded: {instructions_rev, memory: string[] /* bmm_… */, repo_files: {path, blob}[], skipped: {what /* a path or bmm_… */, why: "size" | "private"}[]},
           usage: {tokens /* input and output, as the CLI reports them */, minutes, usd: number | null /* on a key only: what the provider reported */,
                   input, output, cache_read /* the tokens apart; 0 until known */} /* kept as the run goes; every field always present */,
           report: Report | null, reply: string | null /* its report's summary; while it runs, what it has written so far (64 KiB at most) */,
           steers: {text, by, at}[], created_at, started_at: number | null, ended_at: number | null}
TurnCredential = {mode: "owner_plan" | "asker_plan" | "endpoint" | "pool" | null /* null: nothing set for unattended work */,
                  decided_by: "owner.unattended" | "bot.teammates" | "bot.credential" | "owner.default_credential" | "request:<brq_…>",
                  label, provider, endpoint_id: string | null, plan_of: string | null /* whose plan */, pool_account: null}
                 /* recorded on the turn whatever it decided, held and refused turns too */
Report  = {status: "done" | "failed" | "needs_input", summary /* at most 64 KiB */, changed: {branch, commits, pushed} | null, left: string[] /* at most 50 */}
          /* a stopped turn that didn't report gets one: status "failed", the stop's words, and what it kept (pushed work; its commits are the bot's among the branch's latest 100) */
LiveStep = {id, kind: "read" | "search" | "edit" | "command" | "test" | "push" | "comment" | "review" | "web" | "roll" | "other" | "think" | "said", arg, count: number | null,
            /* "roll": one of roll's own MCP tools, `arg` the tool and what it was about ("get_change #12", "ask_bot @rev", "list_changes in acme/web"),
               worded by the dashboard; loading deferred tools (Claude Code's ToolSearch) and the `report` call are never steps.
               "think" and "said" are a work log's notes, never `SessionLive.step`: the first line of what it thought (a reasoning summary)
               and of what it said between steps (a message that isn't its newest, which is the turn's `reply`), at most 200 characters */
            result: string | null /* "exit 1" */, status: "running" | "done" | "failed", started_at, ended_at: number | null,
            output: string | null /* a command's output, its last 16 KiB; members only */, lines: {added, removed} | null /* an edit with diffs */}
SessionLive = {step: LiveStep | null /* the step it's running; null while it thinks or writes */, plan: {text, status}[],
               agents: {thread /* thr_… */, title, state: "running" | "waiting" | "done" | "failed" | "stopped"}[] /* the agents its turn started (bots.md §5.13) */}
WorkLog  = {turn, plan: {text, status}[], steps: LiveStep[] /* its last 80, notes too, oldest first */, activity_at: number | null}
           /* while a turn runs, its session's `bot_session` event comes again as it writes and works (its `reply` and work log), at most every second */
```

A turn runs on the bot's home (docs/code/bots.md §5.2): the owner's agents node takes the bot's
inbox, dispatches one turn a session at a time as a run of the bot's hidden automation (never
listed), clones the repo on the home with the bot's own grant the first time, and starts the
thread (`bot.start`) on `bot/<handle>/<session>` (or the change's branch), with roll code's MCP
server and a token of the turn's own. `live` and the tracking comment follow the home's mirror;
the turn ends with its `report` when its run does, or fails visibly (`no_report`) when the run
ends without one. The session is pushed whole on the owner's agents stream (`bot_session`, below)
as it moves. `live` and `log` come from the home's mirror and are gone when it forgets the run.

What a bot may not do (§4.2), whatever its access: push anywhere but `bot/<handle>/…` or the
branch of the change its turn is on (git refuses the whole push, `bot_ref: …`), delete a branch,
land, enqueue, set a lane or bypass (403 `bot_land`), approve a change or a fork's run (403
`bot_approve`), or resolve a thread it didn't start (403 `bot_resolve`). A change a bot
opened or gave its head, or with a changeset a bot brought, holds with the blocker `bot_authored`
until a person with write access approves it at its current revision.

### Settings, plans and requests

Which credential a turn runs on is decided on every turn from these settings, read fresh
(docs/code/bots.md §3.4): stops (`estop` on the bot's owner, the repo's owner or the bot: refused
`estop`; a stopped bot `bot_stopped`; a paused one held `paused`), a person's answer to a
`credential` request (`request:…`), the owner's `unattended` for a turn no one waits for, a personal
bot's `teammates` when someone else asks it, the bot's `credential`, and the owner's
`default_credential` (`auto`: each asker's own plan in an org, the person's own plan for a person;
the pool once orgs have one). `asker_plan` runs on the asker's own home (`MemberSetup`), never
another member's: none is `asker_no_plan` (refused, with the org's `asker_fallback` offered as a
`credential` request when it set one). Unattended work never runs on an asker's plan: `auto` is the
owner's `default_endpoint`, else the bot's own `owner_plan` or key, else held `no_unattended`. A
member's own bot in an org whose `personal_bots` is off isn't acknowledged and is refused
(`personal_bots_off`). A pool turn with no pool is held `no_pool` (a member's own bot whose person
left the org is refused `no_pool`); the pool's own holds are below. Each new credential and
each refusal is in the audit log (`turn.credential`, `turn.refused`).

Then the limits (§5.8, §7.4, §7.5), in this order: one plan account (`owner_plan`, `asker_plan`:
whose plan and the provider) runs two sessions at once, the next held `plan_busy` until one ends;
a turn no one waits for on a plan whose window on the home is at 80% or more is held `plan_paced`
with `resume_at` the window's reset ("Waiting until 14:20: …"), and an attended one runs; a turn no
one waits for past 50 in its session today is refused `cap`; on a key, the turn's estimate (the
bot's last 10 turns' median cost, at least $0.50) is reserved in the write that checks the
session's `session_usd`, the bot's month (`monthly_usd`, $50 when null) and the owner's
`monthly_cap_usd` (Billing), counting what's spent and reserved; past one it's held `budget`. The
reservation is renewed while the turn runs, released when it ends (its `usage.usd` stays), and
lapses if roll stops following it. A turn past `turn_minutes` is interrupted and stopped
(`turn_minutes`: "Stopped after 60 minutes. Say 'continue' to go on."). A run on a plan (or the
org's pool) that the CLI stops on the plan's limit (the run's `limit`, agents.md) ends its turn
`failed` with reason `plan_limit` (`pool_limited` on the pool): "Stopped: I hit @ana's Claude plan's
limit. I'll carry on when it resets."; in the same write the same ask is queued again (`origin`
`carry_on`, on the ended turn's asker, rights and plan; its message, roll's own words, telling the agent to carry on), held with the same reason and `resume_at` the
limit's reset (the CLI's, else the home's last report of the provider's full windows, else an hour
on: "…and it didn't say when it resets"). A held turn waits at most 8 days.

```
OwnerBotSettings = {default_credential: "auto" | "owner_plan" | "asker_plan" | "endpoint" | "pool", default_endpoint: string | null,
                    unattended: "auto" | "pool" | "endpoint", unattended_endpoint: string | null, asker_fallback: string | null,
                    personal_bots, second_person /* a bot's change needs a writer other than its asker */, estop, estop_by: string | null,
                    estop_at: number | null, digest_hour, tz, effective_default /* read-only: what auto means now */,
                    agents_per_turn /* agents a worker's turn may run at once, 0 to 4 (2); 0: none (bots.md §5.13) */,
                    updated_by: string | null, updated_at: number | null}
MemberSetup = {home: Home | null, providers: string[], home_online, auth: {provider, auth: "ready" | "missing" | "unknown"}[]}
Seat        = {member, turns_asked, turns_own_plan, turns_pool, minutes, tokens, bots: string[], pool_accounts: {id, state: PoolAccountState}[]}
AuditEntry  = {id, bot /* "@handle" the row is about; null for the owner's own */, actor /* a person's name, "@handle" for a bot, "roll" */, action, detail /* ids and setting names only; an `access` row's repos by name */, at}
Digest      = {date /* YYYY-MM-DD */, goals: {owner, work: WorkRef /* with repo */, done, total, blocked: WorkRef[] /* not done, waiting on another */,
                                    needs: {user, count}[] /* open requests by the person they're for; one for anyone isn't listed */, usd}[],
               sessions: SessionSummary[]}
BotOptions  = {homes: {home: HomeInput, label, online, providers: {id, name, auth, models: {id, name, default, efforts: string[]}[]}[]}[]
                 /* a sandbox home lists the CLIs its image carries (claude, codex), auth "missing" and no models
                    until its daemon says hello */,
               endpoints: {id, name, kind, keys_only}[], repos: {repo, level: "read" | "write"}[], manage}
BotRequest  = {id /* brq_… */, session, turn: string | null, kind: "question" | "approval" | "credential" | "blocked" | …, for_user: string | null,
               thread_request: string | null /* the provider's own request on the bot's thread (req_…) this one is: answering it answers the thread */,
               sandbox: "create" | "start" | "stop" | "update" | "delete" | null /* sandbox approval below */,
               platform: {approval /* apr_… */, tool, product, action, resource, outside: boolean /* the turn holds outside
                         text: the flow guard asked, or it read an outsider's words */,
                         creates: boolean /* the call makes something */, name: string | null /* what it makes: the body's
                         name, at most 64 characters; never a field that holds a value */, project: string | null /* the
                         project it goes in, by name */, environment: string | null,
                         partial: boolean /* the card shows less than the call does: `options` holds no yes, and it's answered on
                         the approvals page */, call: {does: string | null /* what it does, in its tool's words */, method, route,
                         path /* the route when the path holds more than names */, args /* what it sends, secrets hidden; null
                         when that's nothing or too long for a card */, size /* of args, in characters */, covers: string |
                         null /* all one yes covers, when that's more than the thing named */, because: string | null /* why a
                         guard asks */, carries: {says: string, value?: "…"}[] | null /* the headers that change what
                         it does (docs/permissions.md, "Approvals") */} | null, into: string | null /* the space it goes into, when that isn't the turn's
                         own */} | null /* a call on roll's platform that asked its
                         person (bots.md §5.14): approve or decline decides the approval in roll-access as them; an approve is
                         409 `see_it_in_roll` once the approval shows less than the request does */,
               manage: {action: "delete" | "access" | "can_lead", bot: string | null /* the bot it would change: its handle (the one it
                        was asked with, once that bot is gone) */, by: string | null /* the bot that asks */,
                        lead: boolean | null /* can_lead: true to lead goals, false to stop; null otherwise */} | null
                       /* a bot's change to bots that waits for the person's yes (bots.md §4.4); null for every other request.
                          Never the asked body (an access list): the request's readers need only what and whom. Answering
                          one starts no turn: a yes makes the change as the person who answered, a no changes nothing */,
               title, body, options: {id, label, primary}[] /* none: the answer is words */,
               state: "open" | "answered" | "expired" /* an open one past its deadline too */ | "withdrawn" /* its session ended */,
               answer: {option: string | null, text: string | null, turn?: string | null /* the follow-up to a report question */,
                        sandbox?: {id?, status?, image_pending?, error?: string | null} | null /* the observed result of a sandbox approval */} | null, answered_by: string | null,
               deadline: number | null, on_deadline: string | null, created_at, answered_at: number | null}
InboxItem   = {owner, bot: PublicBot, request: BotRequest, subject: Subject}
BotUsage    = {month /* "2026-12" */, turns, minutes, usd /* keys only */, tokens: {input, output, cache_read},
               by_credential: {mode, turns, minutes, usd}[] /* by the turns' recorded mode */}
BotsDays    = {start /* unix day, UTC, of the first of the 30 */, bots: {handle, turns: number[], minutes: number[],
               tokens: number[] /* in, out and cached */}[] /* only bots with a turn that ran */}

GET  /v1/code/agents/{owner}/bots/settings → OwnerBotSettings                  member; the defaults without a row
PUT  /v1/code/agents/{owner}/bots/settings Partial<OwnerBotSettings> → OwnerBotSettings
     admin; the fields given (`estop` has its own route; read-only ones are ignored). 400 `no_endpoint` (not one of
     the owner's endpoints, or `endpoint` without one), 400 `no_pool`, 400 `asker_plan`/`pool` for a person. Held turns look again.
GET  /v1/code/agents/{owner}/bots/me → MemberSetup                              member: the caller's own plan for bots here (none for a bot, an org's token or the operator)
PUT  /v1/code/agents/{owner}/bots/me {home: HomeInput | null, providers: string[]} → MemberSetup
     the person themselves (403 others): one of their own machines (400 `not_your_home` otherwise, a sandbox too:
     not built yet), with at least one provider it has; `home: null` takes the plan away.
GET  /v1/code/agents/{owner}/bots/seats?month=2026-12 → Seat[]                 admin; one row per member (the org's people, and whoever asked), this month by default
GET  /v1/code/agents/{owner}/bots/audit?before= → AuditEntry[]                 admin; every bot's and the owner's, newest first, 50 a page
GET  /v1/code/agents/{owner}/bots/options → BotOptions                          member: the owner's machines (and a sandbox when this server runs them), its endpoints by name, the repos the caller may grant
POST /v1/code/agents/{owner}/bots/requests/{id}/answer {option?, text?} → BotRequest
     the person it's for, or a writer of the session's repo when it names no one (404 others; 403 a bot). `{owner}` is the
     bot's owner or the session repo's. 400 `bad_option` (not one of its options; neither an option nor words; words alone to a `credential` request: whose plan
     pays is always one of its options), 409 `answered`,
     410 `expired`. In one write: a `credential` request's choice goes on its waiting turn (`mine`: the person's plan,
     `asker`: the asker's, `decline`: refused `declined`), an offer runs the refused ask again on the org's key, and a
     question's (or a blocked bot's) words are the session's next turn, asked by whoever answered.
     A sandbox change takes an explicit `approve` or `decline` option. Only the addressed person in a signed-in
     session may answer. Approval checks current management rights and claims the action once. The result or
     failure stays in `answer.sandbox` and no new model turn starts. An expired request returns 410.
     A thread's request (`thread_request` set: the provider's own approval or question) is answered on the thread
     instead: `request.respond` goes to the bot's home as the person who answered (an approval's option is its decision,
     the words a note back; a question's option or words; several questions' words answer each), and the request is
     `answered` once the daemon took it. 503 `home_offline` (nothing sent, it stays open), 503 `not_sent` (the home
     didn't answer in time: the same answer again is the same command, run once), 400 `bad_option` (an approval needs one
     of its options), 409 `answered` (it was answered on the thread already), 409 `home_gone`.
     A bot's GitHub import card (`github` set; docs/code/bots.md §4.6) is answered only by the person the bot asked (403
     `not_your_card`, an admin too). An import's `approve` imports the repository through the owner's GitHub connection
     (everything read again), gives the bot `bot_access` at the least of the asked
     level and theirs, records `repo.imported` on the turn and in the audit, and queues the bot's next turn in the new repo;
     what happened is `answer.github` (`{repo, level}` or `{error}`); `decline` is the bot's next turn.
GET  /v1/code/bots/inbox → InboxItem[]                                          signed in: the open requests the caller may answer, across owners, newest first (200)
GET  /v1/code/bots/digest?date=YYYY-MM-DD → Digest                              a signed-in person: their day (UTC; today when no date) across their own owner and their
                                                                                orgs: each running goal they can read, and the bots' sessions that moved that day
                                                                                (newest first, 100); anyone else gets an empty one. 400 a bad date
POST /v1/code/agents/{owner}/bots/estop {on} → OwnerBotSettings
     on: a member (403 a bot), off: an admin (403 a member). On sets `estop`, `estop_by`, `estop_at` and stops every
     open session of the owner's bots and of any bot in its repos in one write; turns are refused `estop` until it's off.
     400 without `on`. Both stops and pausing are in the audit log (`estop.on`, `estop.off`, `paused`, `resumed`).
```

A report with `needs_input` opens a `question` for whoever asked (else the session's starter).
The answer and its follow-up turn are saved together, even in a chat without a repo.
`answer.turn` is the follow-up's id, or null for a past answer saved without a follow-up.
A provider question resumes the same run and omits this field. If the typed answer matches
a choice, the provider can confirm it as `answer.option` with that choice's id. A single
reply to several questions appears once in `answer.text`.

A teammate's ask of a member's own bot opens a `credential` request for the member with a 4-hour
deadline; past it the turn is refused as declined.

A request the provider itself opens on the bot's thread while its turn runs (an approval, a
question: the turn reads `waiting`) is a request of the session too, opened the first time roll
sees it pending: `kind` `approval` (its options the decisions the provider accepts: `accept`
"Approve", `accept_for_session`, `decline` "Deny", `cancel` "Deny and stop") or `question` (one
question's choices as options `o0`, `o1`…, words allowed; several questions listed in the body,
answered in words), `thread_request` the thread's request id, for the turn's asker when a person
asked, else any writer of the repo; with `bot_request` events and in Needs you like any other.
Answered anywhere (here, the agents canvas, the session screen, a chat card), it closes as
`answered` with who answered; cancelled on the thread, or the turn ending, it's `withdrawn`.

### The org's pool

An org can pool its members' provider subscriptions for its bots (docs/code/bots.md §6.3). The
pool is a proxy (CLIProxyAPI) on one of the org's machines, whose `config.toml` names it (`[pool]
proxy = …`), or on one of its sandboxes, whose image carries a pinned release (the sandbox's
daemon says so in `hello`: `MachineInfo.pool`); roll sets it up and manages it only through the
daemon's fixed `pool.*` commands. A sandbox's pool listens on loopback only (sandboxes share no
network): the org's other machines reach it through a port the relay forwards (bots.md §6.3, "the
relay-forwarded port"), which roll opens on a bot's home for a pool turn and on a machine an admin
puts on the pool (`…/pool/machines`, once `pool_for` is `bots_and_members`). Sign-ins live only inside that proxy on that host: never in roll's database, the relay or a
reply. A member adds their own account: the dashboard (or `roll code bot pool add`) opens the
provider's sign-in, and the address the provider sends them to is sealed in their browser to the
host's `seal_key` (`roll-pool-signin:<signin id>` as the context) and passed on unopened. Nothing
here answers a credential.

A turn on the pool (`mode: "pool"`) asks the host for its status first (an account of someone who
left the org is deleted then, before anything else uses the pool), then: the host away or the
pool not running is held `pool_unreachable`; no account in good standing is held `pool_limited`
until the soonest reset, or runs on `fallback_endpoint` when `when_limited` is `fallback`
(`decided_by: "pool.when_limited"`, its month capped by `monthly_usd`, past it held `budget`);
`max_live` turns (two per account in good standing without one) already on it is held `pool_busy`.
Otherwise the host hands out a client key sealed to the turn's home and the turn runs through the
pool's address (`local_url` on the host itself, its `url` elsewhere). Which account served a turn
isn't known to roll (`pool_account: null`).

```
PoolAccountState = "ready" | "limited" | "capped" /* past its member's cap */ | "signed_out" | "off" | "unknown" /* no quota signals yet */
PoolAccount = {id /* pac_… */, member: string | null /* null: the org's own */, added_by, provider: "claude" | "codex" | "antigravity",
               label, enabled, priority, weight, cap_percent /* 1–100: the share of each window the member lends */,
               health: {state: PoolAccountState, windows: {id, used_percent, resets_at: number | null}[],
                        recovery_stage: string | null, checked_at: number | null},
               requests_today: null, created_at}
Pool        = {state: "creating" | "ready" | "unreachable" | "removing", host: {kind: "machine" | "sandbox", id /* its machine */, label}, proxy_version,
               pool_for: "bots" | "bots_and_members" /* also the machines an admin puts on it */, join_policy: "own_choice" | "org_accounts", strategy: "round_robin" | "fill_first" | "weighted",
               when_limited: "hold" | "fallback", fallback_endpoint: string | null, max_live: number | null, monthly_usd: number | null,
               live, live_limit, seal_key /* the host's: seal a sign-in's address to it */, error: string | null,
               accounts: PoolAccount[] /* an admin sees all; a member their own */,
               machines: PoolMachine[] /* an admin's only; [] to others */, created_by, created_at, updated_at}
PoolMachine = {machine /* mch_… */, name, providers: string[] /* the ones the endpoint serves */, joined_at,
               error: string | null /* the last join or leave that failed, and why */}
PoolSignin  = {id /* psi_… */, provider, url /* the provider's sign-in page */, state: "wait" | "ok" | "error", error: string | null,
               account: PoolAccount | null /* once ok */, expires_at /* 5 minutes after it started */}

GET    /v1/code/agents/{owner}/bots/pool → Pool                              member (403 a bot); 404 `no_pool`. Reads the host's status when it's online
                                                                              (an asleep sandbox host is woken only while the pool isn't ready)
POST   /v1/code/agents/{owner}/bots/pool {host: {kind: "machine" | "sandbox", id}} → 201 Pool
       admin; an org (400 `not_an_org`); one of its machines (400 `not_your_machine`) or sandboxes, by `sbx_…` or its
       machine's id (400 `not_your_sandbox`); a sandbox only once its daemon said it can run the proxy (400 `pool_sandbox`:
       it hasn't connected yet, or its image has none); 409 `pool_exists`. Set up on the host now when it's online (a
       sandbox is woken), else at the next read or pool turn.
PATCH  /v1/code/agents/{owner}/bots/pool Partial<{pool_for, join_policy, strategy, when_limited, fallback_endpoint, max_live, monthly_usd}> → Pool
       admin; 400 `pool_for` (not one of the two), 409 `machines_on_pool` (back to `bots` while machines are on it), 400 `no_endpoint` (not one of the org's endpoints, or
       `fallback` without one). A new strategy goes to the host first. Held turns look again.
DELETE /v1/code/agents/{owner}/bots/pool → 204                               admin: the host stops the proxy and deletes every sign-in, then the rows go
       A `Notice` (`notice` on the stream, kept for `…/automations/notices`) goes to the org's and to
       each member's own whose account was in it (but the person who deleted it).
POST   /v1/code/agents/{owner}/bots/pool/signins {provider} → 201 PoolSignin
       member: under `own_choice` a person adds their own (403 `join_policy` for an org's token or the operator), under
       `org_accounts` an admin adds the org's (403 `join_policy` others). 400 `provider`.
GET    /v1/code/agents/{owner}/bots/pool/signins/{id} → PoolSignin          whoever started it (404 others): asks the host; once `ok`, files the account
                                                                              (cap 50%, "<name>'s Claude"; signing in again to one's own renews it)
POST   /v1/code/agents/{owner}/bots/pool/signins/{id}/finish {sealed: SealedSecret} → PoolSignin
       whoever started it; 400 `bad_box` (not a box, or the host couldn't open it or the address isn't this sign-in's),
       410 `expired`, 409 `finished`.
DELETE /v1/code/agents/{owner}/bots/pool/signins/{id} → 204                  whoever started it
PATCH  /v1/code/agents/{owner}/bots/pool/accounts/{id} Partial<{enabled, label, cap_percent, priority, weight}> → PoolAccount
       its member sets `label` and `cap_percent`, an admin `priority` and `weight` (403 the other's fields), either `enabled`;
       404 anyone else. Goes to the host first. Turned on: held turns look again.
DELETE /v1/code/agents/{owner}/bots/pool/accounts/{id} → 204                 its member or an admin (404 others): the host deletes its sign-in
POST   /v1/code/agents/{owner}/bots/pool/machines {machine, providers?: string[]} → Pool
       admin; puts one of the org's machines on the pool: a forwarded port on it (`forward.listen`), its own client key
       (`machine:<id>`) sealed by the host straight to it as the endpoint's key (`pool.client` with `endpoint`), and the
       endpoint `roll-pool` (kind `cliproxy`, `http://127.0.0.1:<port>`, `providers` or its Claude Code and Codex). 409
       `pool_for` (the pool serves bots only), 404 (no pool; not the org's machine: a member's own machines are another
       owner's), 400 `pool_host`, 409 (it seals no keys yet; neither provider), 503 `pool_unreachable`. Again: the same
       port, a new key. A step that fails undoes the ones before it and is kept in `error`.
DELETE /v1/code/agents/{owner}/bots/pool/machines/{machine} → Pool          admin: the key revoked on the host (that must
       work), the endpoint and port removed from the machine (if it's online), its streams closed. 404 not on the pool.
```

A host that's away is 503 `pool_unreachable`; a host that lost its pool (its `[pool]` taken out, its
home wiped) is 409 `pool_not_set_up` until the next read sets it up again.

### Comments

A change's or an issue's conversation, for people and bots. Comments are a person's (signed in, or
their own token) or a bot's (its token, in a repo it may read): the admin's token, an org's token and
review apps answer 403 `not_a_person`, anonymous writes 401. Through rolld, a token with no person behind it
(one the operator made) gets that 403 from the gate, before roll's policy could ask anyone to approve it; so do
stars, follows, reactions and release watches.

```
Comment = {id /* cmt_… */, subject: {kind: "change" | "work", id, repo /* "owner/name" */},
           author: {kind: "person", user, name} | {kind: "bot", bot, handle, owner}
                   | {kind: "bot", bot: "", handle: "", owner: "", via} /* a person's own bot outside their own space (docs/code/bots.md §4.7) */,
           body /* "" once deleted */, tracking /* a bot's tracking comment: one a session */,
           acks: {bot, handle, session, turn, at, via?}[] /* the bots this comment started, with the session and turn it started; a
                   person's own bot outside their own space: `via`, its person, with no bot, handle, session or turn (§4.7) */,
           created_at, edited_at: number | null,
           outside /* reads, a post's answer and `comment` events: its author couldn't push to the repo when they wrote it (kept with it) or can't
                      now (a person or a bot without write, or gone); MCP's lockdown withholds its body */}

GET    /v1/code/changes/{id}/comments?after=&limit= → Comment[]     reader; oldest first, at most `limit` (1 to 1,000, the
       default); `after` a comment's id, the last of the page before (400 one that isn't the subject's); deleted ones left out
POST   /v1/code/changes/{id}/comments {body, key?} → 201 Comment
       reader, signed in; a bot. 413 `too_large` (64 KiB). The same `key` from the same author → 200 and that comment.
       429 `too_many_comments`: an author's 11th on the subject within a minute (tracking comments don't count).
PATCH  /v1/code/changes/{id}/comments/{cid} {body} → Comment     its author (403 others); mentions aren't read again
DELETE /v1/code/changes/{id}/comments/{cid} → 204                its author, or the repo's admins (people)
GET|POST|PATCH|DELETE /v1/code/work/{id}/comments[/{cid}]        the same, on an issue
GET    /v1/code/changes/{id}/bot-sessions → Session[]          reader: every bot's sessions on it, whole (turns and the tracking comment's id), newest first, 50
GET    /v1/code/work/{id}/bot-sessions → Session[]
```

Mentions are `@handle` (the subject's owner's bot) or `@owner/handle`, outside code spans and
blocks. A mention acknowledges in the same request (the comment's `acks`) only when the author
may summon the bot (docs/code/bots.md §7.2): a person with write access to the repo now, or a bot
that the target's `allow` names, and the bot may act there. In the same write it opens the bot's
session on the subject (or uses its open one), adds its tracking comment ("Queued.") once a
session, queues a turn (keyed by the comment and bot, so a re-run adds nothing) and a `bot_inbox`
row. Any other mention starts nothing and says nothing. Each new, edited or deleted comment is a
`comment` event (Webhooks).

### Goals

A goal is an issue delegated to a bot with `can_lead` (docs/code/bots.md §5.7): the delegation opens
the goal in `planning`. The lead writes the plan, a person who writes the repo approves it (or asks
for changes, through the plan request), and the lead makes the goal's issues (`create_work` with
`parent_id`), sets their order (`blockers`) and hands each one out (`PATCH /work/{id}` `delegate`).
A manager working directly in a person's signed-in chat has the same repo grants as a worker.
When leading a goal, in other turns and with a standing token it has no checkout. Changes, file
writes, git grants, clones and publishes then answer 403 `lead_no_code`. The person who answers for a goal (its assignee, else its
plan's approver) gets a line from the lead in their chat with it, with no model turn (a `progress`
turn): when a plan is ready, and when an issue is newly done or stuck (docs/code/bots.md §5.11).

```
Acceptance = {id, text /* ≤ 1,000 bytes */, check: string | null /* a check that proves it */}
PlanChild = {title, bot: string | null /* bot_… */, acceptance: Acceptance[], after: number[] /* 1-based positions of earlier children */}
Plan = {work_id, rev, text, children: PlanChild[], budget_usd: number | null, written_by /* a person's name, a bot's handle */,
        approved_by: string | null, approved_at: number | null, created_at,
        revisions: {rev, written_by, approved_by, created_at}[]}
WorkRef = {id, number, title, state}
Goal = {work: WorkRef & {repo}, lead: PublicBot, state: "planning" | "approved" | "running" | "done" | "stopped",
        plan: Plan | null, request: BotRequest | null /* the open plan request */,
        changes_asked: {by, text: string | null, at} | null /* the last "Ask for changes" on the newest revision */,
        children: GoalChild[], usd /* spent on the goal and its issues */, budget_usd: number | null /* the approved plan's */,
        digest: string | null /* roll's words: "3 of 6 done · 1 blocked · …" */, updated_at}
GoalChild = {work: WorkRef, bot: PublicBot | null, display: DisplayState | null, session: string | null,
             blocked_by: number[] /* open blockers */, after: number[] /* every blocker */,
             change: {number, title, state, checks: "passing" | "failing" | "pending" | null} | null,
             usd, started_at: number | null, ended_at: number | null, quiet_since: number | null /* quiet for 30m */,
             digest: string /* roll's line about it */, done: bool /* landed through the queue, green at the landed head, independently reviewed */}

GET  /v1/code/work/{id}/blockers → {blocked_by: WorkRef[]}           reader; every blocker, done or not
PUT  /v1/code/work/{id}/blockers {blocked_by: (id | number)[]} → the same
     writer; a bot only as the lead of the issue's goal (403 `not_a_lead`, `not_your_goal`). Issues of
     the same repo, at most 30; 400 `cycle` when one already waits for this issue. A turn on an issue with
     an open blocker holds (`blocked_by`).
GET  /v1/code/work/{id}/plan → Plan                                  reader; 404 when there's none
PUT  /v1/code/work/{id}/plan {text, children, budget_usd, base_rev} → Plan
     writer; a bot only as the goal's lead. A new revision on top of `base_rev` (0 for the first; 409
     `stale_rev` otherwise); text ≤ 32 KiB (413), at most 30 children (429 `cap`), `bot` named as in
     `delegate` (400 `not_a_bot`). A revision of an approved plan takes the goal back to `planning`. A
     lead's opens a `plan` request (approve / revise) for the goal's assignee, or whoever delegated it.
POST /v1/code/work/{id}/plan/approve {rev} → Plan
     a person who writes the repo (403 `bot_approve` for a bot: "A goal's plan is approved by a person, in their
     session", with the dashboard's inbox); 409 `stale_rev` unless `rev` is the
     newest. In one write: the plan approved, the goal `approved` with the approver as its principal, the
     plan request answered, the budget set aside for the goal (its turns on keys count against it, and the
     owner's month counts what's left of it), and the lead's next turn queued. Approving again changes nothing.
GET  /v1/code/work/{id}/goal → Goal                                  reader; 404 when the issue isn't a goal
```

Answering the plan request (`POST …/bots/requests/{id}/answer`) with `approve` is the approve above;
with `revise` it records `changes_asked` and queues the lead's turn with the answer's words. A
reader of the repo who isn't a writer gets 403 `not_a_writer`.

A lead makes at most 10 issues an hour and 30 a goal (429 `cap`), only once the plan is approved
(409 `plan_not_approved`). The 4th hand-out of one issue answers 429 `cap` and opens a `blocked`
request for the goal's approver instead. The sweep runs every 5 minutes on the owner's agents node:
it hashes each running goal's issues (states, their changes' heads and checks, open requests, done,
quiet for 30 minutes) and queues the lead an unattended turn only when that differs from what it
was last woken on, and none is coming already.

### Public bots

```
PublicBot = {id, owner, handle, display_name, role, avatar, can_lead, personal, made_by, provider, model: string | null,
             home: {kind: "machine" | "sandbox", label /* words a visitor may see: never a machine's name */},
             display: DisplayState,
             stats: {sessions, done, changes /* sessions that opened a change */, last_at: number | null} /* only in repos the caller reads */,
             created_at}
PublicActivity = {session, subject: Subject, kind: "landed" | "change" | "review" | "comment" /* later slices add more */,
                  verb /* words for it: "is working on", "finished"… */, display: DisplayState, at}

GET /v1/code/owners/{owner}/bots → PublicBot[]                       anyone: public bots; the owner's members see `members` ones too
GET /v1/code/owners/{owner}/bots/{handle} → PublicBot                as above; 404 otherwise
GET /v1/code/owners/{owner}/bots/{handle}/activity?before= → PublicActivity[]   as above; only sessions in repos the caller reads, newest first, 50
```

## Events (SSE)

`GET /v1/code/repos/{owner}/{repo}/events` sends the event types `landed`, `change`, `work`, `check`,
`preview`, `queue`, `review`, `thread`, `push`, `budget`, `masking`, `comment`, `bot`, `bot_request`, `release` and `green`. Repo webhooks get the same events with the same data.
A `bot` event is a bot's session in the repo moving: `{action: "session.opened" | "turn.queued" | "turn.started" | "turn.held" | "turn.finished" | "session.stopped" | "session.ended",
bot: PublicBot, session: SessionSummary, turn: Turn | null}`; a `bot_request` event is one of its requests: `{action: "opened" | "answered" | "expired" | "withdrawn",
bot: PublicBot, session: SessionSummary, request: BotRequest}`. Each is promised in the write that made the change and read once it committed, so it's the
state that change made. A chat is its person's alone, so its events say that it ran and that it asked its person something, and nothing of what was
said, asked or done in it. They fill only these fields: of `bot` its `id`, `owner`, `handle`, `display_name`, `avatar`, `personal`, `display` and
`created_at`; of `turn` its `id`, `session`, `seq`, `origin`, `asked_by`, `principal`, `attended`, `state`, `reason`, `resume_at` and times; of `request` its
`id`, `session`, `turn`, `kind`, `state`, `for_user`, `answered_by`, `deadline`, `on_deadline` and times. The other keys are there with `""`, `[]` or null (also
where the type says otherwise), and so is the `text` of the session's `held` and `halted`. The agents stream (Agents, "Events") has a bot's record and its requests as `bot` and `bot_request` too.
A `comment` event is `{action: "created" | "edited" | "deleted", comment: Comment, subject: Comment["subject"]}` (Bots, "Comments"); a bot's tracking comment is one too.
A `release` event is `{action: "published" | "created" /* a draft saved */ | "edited" | "deleted", release: Release}` (Releases),
promised in the write that made it; a deleted release is as it was, its tag kept. A draft's events
(saved, edited, deleted) go to webhooks and automations and to its writers' streams, never to a
reader's.
A `green` event is `{branch, changeset, git: string | null, was: string | null}`: everything passed on a newer commit of the
default branch (it never goes back). A deploy that should skip a broken `main` waits for this one instead of `landed`.
A `budget` event is `{budget: {project, project_name, percent /* 80, 100 */, spent_usd_month, max_usd_month, action /* "notify" | "sleep": what the project does at 100% */, lifted? /* "raised" | "notify" | "month": a spent budget holds its previews asleep no longer; percent is then the share spent now */},
dashboard_url}`: the repo's workspace project's previews passed that share of their monthly budget
(docs/previews.md). A `masking` event is `{masking: {project, project_name, resources: [{resource,
columns}]}, dashboard_url}`: how many columns of each of the project's parents its previews masked by
default (they look like people's data and the rules don't name them), each column counted once
(docs/previews.md, "Safe by default"); never their names (the repo's readers may not read the
resource's schema): the dashboard names them. A `preview` event is `{change, preview}`, with `preview: null` once it's gone
(a reader's stream has what a reader's `Change` has: never why a preview or its teardown failed); a
preview environment that went with the project's `teardown` failing adds `teardown` (what the job
said: its exit code and its output's tail, the change's code's words), the change has it as
`preview_teardown`, and the pull request's comment says that it failed and links to the change. `became` lists what the update reached that the change's preview wasn't
already at, at that head: `ready` (up; once a push, and again only after it went down, never when
it wakes from sleep or its screenshot or cost changes), `failed` (once a push: its retries stay
failed) and `visual_change` (a visual change waits for a review). It's absent when there's nothing new, so an automation that posts "the preview is
ready" filters on it.

**Stream limits.** Each caller may hold at most 32 event streams open at once
(`--code-max-streams-per-caller`, `ROLL_CODE_MAX_STREAMS_PER_CALLER`), and the server 10,000 in total
(`--code-max-streams`). Past either limit the request answers `429 {error}` with `Retry-After: 5`
instead of a stream; closing a stream frees its slot. MCP's event-stream answers count against the
same slots.
- A caller is a token (the admin token, an owner token by its name, a review app).
- Anonymous callers, and everyone on an open daemon, are counted by client address. Behind a proxy,
  `--code-trust-forwarded-for` counts them by the first `X-Forwarded-For` address instead; never set
  it without a proxy that sets that header. Anonymous callers whose address is unknown share one
  bucket bounded only by the total.
- A refused request (401, 404) takes no slot.

```
landed  = {changeset, git_commit: sha | null, ref, generation, message, author, change: string | null, files: number, at, count}
change  = Change      work = WorkItem      preview = {change, preview: Preview, became?: ("ready" | "failed" | "visual_change" | "regressions")[]}
check   = {change, check: Check}  |  {changeset, status: Status} /* a commit status was posted */
queue   = {state, paused, depth, batch: Queue.batch, trouble: string | null /* Queue.trouble.said */}   a summary: refetch GET …/queue for the entries
review  = Review      thread = Thread
push    = {ref /* refs/heads/… */, before: sha | null /* null: created */, after: sha | null /* null: deleted */,
           pusher: string | null, accepted: bool, reason: string | null /* why it was rejected (or queued) */}
```

## Webhooks and commit statuses

```
Webhook = {id /* wh_… */, url /* scheme and host only, e.g. "https://hooks.example.com" */, events: string[], active,
           created_by, created_at, updated_at}
Status  = {context, state: "pending" | "success" | "failure" | "error", target_url: string | null,
           description: string | null, creator, created_at, updated_at}

GET    /v1/code/repos/{owner}/{repo}/leaks?history= → {head, files, found: [{key, environment, folder, path, line}],
       skipped, truncated, commits, history: [{key, environment, folder, changeset, path}]}
       roll secrets' values in the default branch's head (docs/secrets.md), never the values; with
       history=N (at most 1000) also the first-parent commits that added one; managers (401 anonymous,
       403 others and agent tokens); 400 without roll secrets or a bad history
GET    /v1/code/repos/{owner}/{repo}/webhooks → Webhook[]                       writers (401 anonymous, 403 others)
POST   /v1/code/repos/{owner}/{repo}/webhooks {url, events?, secret?, active?}
       → 201 {webhook: Webhook, ping: delivery id, secret? /* only when roll generated it: shown once */}
       events: any of landed, change, review, thread, check, queue, work, preview, push, budget, masking, comment, release, or ["*"] (default
       ["landed"]); secret: 16-200 characters (default: generated, rlw_…); 400 bad url/events/secret, or
       no ROLL_SECRET_KEY on the server (also for PATCH); at most 20 per repo (422)
GET    /v1/code/repos/{owner}/{repo}/webhooks/{id} → Webhook · PATCH {url?, events?, secret?, active?} → Webhook
DELETE /v1/code/repos/{owner}/{repo}/webhooks/{id} → 204
POST   /v1/code/repos/{owner}/{repo}/webhooks/{id}/ping → 202 Delivery
GET    /v1/code/repos/{owner}/{repo}/webhooks/{id}/deliveries → Delivery[]       newest first, 100 at most
POST   /v1/code/repos/{owner}/{repo}/webhooks/{id}/deliveries/{did}/redeliver → Delivery

POST   /v1/code/repos/{owner}/{repo}/statuses/{rev} {state, context? /* default "default" */, target_url?, description?}
       → 201 {changeset, git_commit: sha | null, status: Status, changes: string[] /* changes it became a check on */}
       writers; `rev` is a git commit (what CI knows), a changeset or a branch; 404 unknown; 400 bad state,
       a target_url that isn't an absolute http(s) URL with a host of at most 2048 characters, context over
       100 characters; a status stored before that rule with another link reads back with `target_url: null`
GET    /v1/code/repos/{owner}/{repo}/statuses/{rev} → {changeset, git_commit, state /* combined */, total_count,
       statuses: Status[]}      readers; combined: failure if any failed or errored, else pending if any is
       pending (or there are none), else success
```

- **Deliveries** are `Delivery`s as for review apps: `POST` to the URL with `X-Roll-Event`,
  `X-Roll-Delivery`, `X-Roll-Timestamp` and `X-Roll-Signature-256: sha256=<hex HMAC-SHA256(secret,
  "{timestamp}.{body}")>`; anything but a 2xx is retried with backoff (8 attempts), then `failed`.
  The body is `{event, delivery, webhook, repo: {id, full_name, default_branch, visibility},
  data /* the event's data, as on /events */}`; `ping` is sent on creation and on request. The
  URL and the secret are kept as review apps' are (sealed with `ROLL_SECRET_KEY`, "Review apps").
- **`landed` never drops one.** Landings are read from the store's land log (written in each
  landing's own transaction) after a cursor kept in the control database, not from the in-memory
  broadcast: a burst larger than the broadcast channel, or a daemon that stopped between a landing
  and its delivery, still delivers every landing, at least once, once per changeset (a stack or a
  merge-queue batch is one `landed` per changeset, `count: 1`). A new webhook only gets landings
  after it was created. Deliveries go out concurrently, so order isn't promised: sort by
  `data.generation`. The land log keeps 7 days.
- **SSRF**: with an admin token configured, deliveries to loopback, private, link-local and metadata
  addresses fail (`last_error: "… private address"`), checked on every connection. This includes
  NAT64/6to4 addresses that wrap one. For local development, `ROLL_CODE_WEBHOOK_ALLOW_PRIVATE=1`
  (`--code-webhook-allow-private`) allows them on a token-mode daemon too, for webhooks and
  review apps. `=0` refuses them even on an open daemon. Never set it on a shared server.
- **A status becomes a check** named after its context on every open change whose head is that
  commit: `pending` → `running`, `success` → `success`, `failure` and `error` → `failure` (an
  error's summary starts with `error:`), `source: "external"`, `url` = `target_url`. That's what
  a queue repo's `required_checks` look at, so external CI gates the merge queue like roll's
  runner.
- **A broken default branch.** A `failure` or `error` on a commit of the default branch (its head
  or a first-parent ancestor) opens a `broken-main` work item (P0) for that context, labelled
  `broken-main` and `status:<context>`, once: further failures of the context don't open another
  while it's open. roll can't re-run external CI, so the culprit comes from the statuses CI
  already reported: when the commit right after the context's last `success` is the first one
  reported failing, it's the culprit, and gets a `Revert: …` change (landed or queued with
  `[main] auto_revert`); otherwise the item names the range (`passed at …, failed at …`). A
  `success` for the context on that commit or a later one closes the item (and roll's unneeded
  revert), unless an agent claimed it. Items from roll's own runner (no `status:` label) are
  separate. Statuses on other commits are only recorded.
- **Wiring CI**: give the CI job an owner token (`roll code token create acme ci`) and, on each
  run, `curl -X POST -H "Authorization: Bearer $ROLL_TOKEN" -d '{"state":"pending","context":"ci/teamcity","target_url":"…"}'
  $ROLL_API/v1/code/repos/acme/api/statuses/$GIT_COMMIT`, then the same with `success` or
  `failure`. TeamCity (`%build.vcs.number%`), Jenkins (`$GIT_COMMIT`), Buildkite
  (`$BUILDKITE_COMMIT`) and GitHub Actions-style runners (`$GITHUB_SHA`) all expose the commit.
  To trigger CI from roll, add a webhook for `push` (branches) and `landed` (main).

## Agents

roll code agents (docs/code/agents.md): machines running `roll agent up` connect out to the relay,
which mirrors their records so the canvas loads a snapshot and streams what changes, and forwards
commands to them. The wire types are `agent_proto` (Rust) and `apps/dashboard/src/lib/agents-api.ts`;
times in these shapes are **milliseconds** (`Millis`), unlike the rest of this API.

```
POST /v1/code/agents/login {name?, hostname?, os? /* what the machine says about itself, one line, ≤ 64 */}
       → DeviceLogin {device_code /* rld_… */, user_code /* "BCDF-GHJK" */,
       verification_uri /* {web}/dashboard/agents/connect?code=… */, interval: 5, expires_in: 900}
       No caller needed. 429 (Retry-After) while 20 logins from the client's address (an IPv6 address's
       /64; `X-Forwarded-For` only with trust_forwarded_for, as for event streams) are waiting; when
       10,000 are waiting in all, the oldest pending login of the address with the most goes to make
       room (never a refusal for everyone). 400 a non-string field.
POST /v1/code/agents/login/poll {device_code /* or an install code, rli_… */, name? /* an install code's machine name, ≤ 64; default "machine" */} → LoginPoll
       {status: "pending"} | {status: "approved", token /* rlm_…, handed out once */, machine /* mch_… */, owner}
       | {status: "denied"} | {status: "expired"} /* also for an unknown code, one past its 15 minutes, and after the token was handed out */
POST /v1/code/agents/{owner}/install-codes → 201 {code /* rli_…, one use */, machine /* mch_…: the machine it becomes */,
       expires_at, expires_in: 900}
       "Connect your computer": a device login approved in advance, for the command the dashboard shows
       (`install.sh … rli_…`, `roll agent login --code`). One `login/poll` with the code makes that machine
       and hands out its token; it's looked up on every use and never cached. Past 20 live codes, the
       owner's oldest goes. Code::manages (401 anonymous, 403 agent tokens and other owners).
GET  /v1/code/agents/{owner}/login/{user_code} → PendingLogin {user_code, name, hostname?, os?, created_at, expires_at}
       which machine asks, shown before approving ("Approve ada-mbp (macOS)?")
POST /v1/code/agents/{owner}/login/approve {user_code /* any case, dash optional */, name?} → 204
POST /v1/code/agents/{owner}/login/deny {user_code} → 204
       All three need Code::manages (the owner or admin, not agent tokens); 404 when no pending login has the code.

GET    /v1/code/agents/{owner}/machines → [Machine]   oldest first; owner's tokens (agents too), else 404
POST   /v1/code/agents/{owner}/machines {name?} → 201 {machine: Machine, token /* rlm_…, shown once */}
       ("Add machine", sandboxes); 422 past 200 machines
PATCH  /v1/code/agents/{owner}/machines/{machine} {name?, color?, kind?, role?, tags?, temporary?} → Machine
       renames it, changes how it shows (Machine.appearance) or marks it (docs/code/agents.md, "Roles"):
       at least one key, each one there changes that field; `color` is a MachineColor (blue | sky |
       teal | green | lime | yellow | red | pink | violet | slate; the old cyan, rose and purple read
       as sky, red and violet), `kind` a MachineKind (laptop | desktop | server | cloud | container),
       `role` management | gateway | development | checks | temporary or 1 to 32 characters of the
       owner's own on one line, `tags` up to 16 of up to 32 characters (trimmed, each once in any
       case), `temporary` a MachineLifetime ({idle_minutes: 1…1440}, a sandbox only (400 for another machine): deleted
       instead of going to sleep | {idle_hours: 1…8784} | {at: ms in the future}); `null`
       clears any (the dashboard then makes a colour from the id, a kind from the OS; `temporary:
       null` is Keep). None of them, an empty name or an unknown colour, kind, role, tag or lifetime
       → 400; changing the lifetime of a machine that already expired → 409
DELETE /v1/code/agents/{owner}/machines/{machine} → 204: the token stops working, the live link closes now
       (close code 4401), the machine's mirrored records are dropped, and streams get machine_removed.
       POST, PATCH and DELETE need Code::manages: 401 anonymous, 403 agent tokens and other owners.

Machine = {id, name, online: bool /* its link is up */, info?: MachineInfo /* from its last hello */,
           sandbox?: SandboxInfo, appearance: {color?, kind?, role?, tags?},
           temporary?: {lifetime: MachineLifetime, expires_at /* ms */, waiting? /* why it hasn't gone: "it hosts
           the model gateway", "a thread is running on it", "it has work that isn't pushed: web (1 commit)" */}, created_at, last_seen?}
           A name is trimmed, one line, 1–64 characters.

GET /v1/code/agents/{owner}/state?threads=thr_a,thr_b → State {cursor, machines: [Machine], entities: [Mirrored]}
       Mirrored = {cursor, machine, entity: Entity}. The shell (projects, threads, runs, requests,
       terminals) always; detail (nodes, checkpoints) only for the listed threads (at most 200).
       Tombstones aren't in the snapshot. Owner's tokens (agents too), else 404.
GET /v1/code/agents/{owner}/events?threads=…&after=<cursor> → SSE, events named by their `type`:
       event: entity           id: <cursor>   data: {type: "entity", cursor, machine, entity}
       event: machine          id: <cursor>   data: {type: "machine", cursor, machine: Machine}
       event: machine_removed  id: <cursor>   data: {type: "machine_removed", cursor, machine: mch_…}
       event: delta            (no id)        data: {type: "delta", machine, delta: Delta}
       event: usage            (no id)        data: {type: "usage", machine, usage: {cpu, memory?, disk?, cleared? /* {at, bytes}: what its daemon last cleared by itself, as the disk was almost full */, ports? /* a sandbox's: [{port, name?}], what listens there and may be a page */}}
                                              (what the machine is using now: `cpu` percent of all its
                                              CPUs, `memory` and `disk` {used, total} in bytes; every few
                                              seconds while it's connected, the newest wins)
       event: canvas           id: <cursor>   data: {type: "canvas", cursor, revision, updated_at}
       event: settings         id: <cursor>   data: {type: "settings", cursor, revision, updated_at}
       event: bot_session      (no id)        data: {type: "bot_session", session: Session /* whole, as an admin sees it (Bots) */}
                                              the newest `updated_at` wins; `GET …/bots/{handle}/sessions/{id}` reads it again after a reconnect.
                                              A chat's goes only to its person's own stream (`/v1/code/agents/<their name>/events`),
                                              never the bot's owner's: its `summary` is their ChatSummary, and `GET …/bots/{handle}/chat`
                                              reads it again
       event: bot              (no id)        data: {type: "bot", bot: Bot}   the bot's record as its list reads it (busy, display, waiting), when a session of it moves.
                                              On the owner's stream without `chat` (keep yours); when a chat moved, its person's
                                              own stream gets it with their `chat` too
       event: bot_request      (no id)        data: {type: "bot_request", item: InboxItem}   each request of that session, as Needs you shows it
                                              neither replays: `GET …/bots` and `GET /v1/code/bots/inbox` read them again after a reconnect
       event: profile          (no id)        data: {type: "profile", profile: Profile}   the person's own profile, whole, after any change
                                              (theirs, a bot's save, confirm or forget, an undo): only on their own stream, and only to them in
                                              their own signed-in session (never a token that reads it for them); `GET /v1/code/me/profile`
                                              reads it again after a reconnect. A bot's placement card and its receipts ride the chat's
                                              `bot_session` and `bot_request` as any request and receipt do
       Load /state, then open /events?after=<state.cursor>: a snapshot plus everything with a newer
       cursor is complete. A reconnect with Last-Event-ID (EventSource sends it) first gets what
       changed since, from the mirror (each record once, at its newest), then goes on live; cursors
       only ascend. Without either, only what happens from now on. `entity` events include tombstones
       ({kind: "removed", entity, id, thread?}). Text and output deltas only for the listed threads;
       terminal deltas always. Live text goes to whoever reads the record it's written in: nothing of a thread
       private to someone else (nor a terminal opened in it), and a `bot_session`, `bot_request` or `chat` only
       to who reads that session; a `bot_routine` of another owner's bot only to who reads that bot. An open
       stream asks again who its reader is every 10 seconds, and carries nothing more once they no longer read
       the owner's agents, or the roll code token (or bot's) they opened it with is gone. Within about a minute
       it ends (404 or 401 on the next try), and so it does after a sign-out, for a scoped token that was
       revoked or rotated, and for somebody who isn't roll's admin any more (docs/permissions.md, "What's open
       asks again"). Deltas are never replayed. Stream limits as for repo events (429).
       With both `?after=` and Last-Event-ID (the canvas sends both on a reconnect) the stream resumes
       after the newer; a Last-Event-ID that isn't a number is ignored, an `after` that isn't is a 400.

GET /v1/code/agents/{owner}/canvas → SavedCanvas {canvas: object | null, revision, updated_at: Millis | null}
       The canvas as the owner arranged it (the dashboard's document; opaque to roll), so every device
       shows the same. Before the first save: {canvas: null, revision: 0, updated_at: null}. Owner's
       tokens (agents too), else 404.
PUT /v1/code/agents/{owner}/canvas {canvas: object, revision?: int} → SavedCanvas
       Saves it (revision + 1). With `revision`, only over that revision (0: none saved yet), else 409
       SavedCanvas + {error}: what is there now, unchanged; without it the last writer wins. `canvas`
       is at most 64 KiB as compact JSON and the body is read no further than a little past that: 413
       (also for a Content-Length past it). 400 bad JSON, a body that isn't an object, a `canvas` that
       isn't an object, a `revision` that isn't a whole number. Code::manages: 401 anonymous, 403 agent
       tokens and other owners; machine tokens are 401. Each save goes out on /events as `canvas` with
       its cursor (the owner's, so the snapshot's cursor counts it), and a stream catching up gets the
       canvas's last save if it's newer: a device showing an older revision loads it again.

GET /v1/code/agents/{owner}/settings → SavedSettings {settings: object | null, revision, updated_at: Millis | null}
PUT /v1/code/agents/{owner}/settings {settings: object, revision?: int} → SavedSettings
       The owner's agents settings (docs/code/agents.md, "Owner settings"): a document of its own
       beside the canvas, exactly as …/canvas (revisions, 409 with what is there, the same readers and
       writers, 400/401/403/404), at most 32 KiB of compact JSON (413), announced on /events as
       `settings`. The dashboard's schema (lib/owner-settings.ts); roll keeps nothing secret there.

GET /v1/code/agents/{owner}/endpoints → [EndpointProfile]
PUT /v1/code/agents/{owner}/endpoints/{id} EndpointProfile → EndpointProfile
DELETE /v1/code/agents/{owner}/endpoints/{id} → 204
       The owner's endpoint profiles (docs/code/agents.md, "Endpoints"): {name, kind: anthropic |
       openai | cliproxy | custom, base_url, providers?, url_env?, key_env?, key_ref?, sandbox_default?,
       updated_at}, oldest first. Never a key: one sent with a profile is dropped, not stored. The
       path names it (`[a-z0-9_-]`, at most 64); 400 for a spec `EndpointSpec::check` refuses (a URL
       that isn't http(s) or holds credentials, a custom endpoint naming no variable, …) and past 32
       per owner. `sandbox_default` on one takes it off the others. GET: the owner's tokens, agents
       too (404 others); PUT and DELETE: Code::manages (401 anonymous, 403 agent tokens and other
       owners; 404 deleting one that isn't there). Applying a profile to a machine is `endpoint.set`
       through …/commands, with the key sealed to that machine in the browser.

GET /v1/code/agents/{owner}/gateway → GatewayPlan | null
PUT /v1/code/agents/{owner}/gateway GatewayPlan → GatewayPlan
DELETE /v1/code/agents/{owner}/gateway → 204
       The owner's model gateway (docs/code/gateway.md): {host: MachineId, urls?: [{label, url}],
       members?: [GatewayMember], new_sandboxes?, fallback?, acknowledged_at, updated_at,
       member_limits?: KeyLimits}. No key, ever.
       PUT: the host is one of the owner's machines (404 otherwise), `acknowledged_at` is when the owner
       read the notice (0: 400), URLs are http(s) without credentials (400); members sent with it are
       ignored (only joining and leaving change them), and another host while machines use the gateway is
       a 409 ("remove the machines first"). `member_limits` (docs/code/gateway.md, "Members' limits"):
       what every key of someone who doesn't manage the gateway may do (400 limits that don't check;
       `per_person` sent is ignored); a PUT without the field keeps what's there, and a change is sent
       to every member's key as `gateway.client.limits` (now, and at the host's next `hello`).
       DELETE is a 409 while machines use it. The host's gateway
       itself is set up and removed with `gateway.*` commands. With none set up, GET answers `null`
       (200: no gateway is a state, not an error), and DELETE and the member routes are 404s.
POST /v1/code/agents/{owner}/gateway/members GatewayJoin {machine, url?, providers?} → GatewayPlan
       Joins a machine: the relay sends `gateway.client.issue {name, machine, seal_key}` to the host
       (the member's seal key from its last `hello`), then `endpoint.set` to the member with
       {id: "roll-gateway", name: "roll gateway on <host>", kind: gateway, base_url: url, providers,
       fallback: the plan's} and the host's sealed box as `key` unchanged, and records the member's
       client id. `url` is one of the plan's (the first when unset); the host may join itself on a
       loopback URL. A hosted sandbox, any machine of a gateway on a sandbox, and a join with no `url`
       to a plan with none join through roll instead: `forward.listen {forward: "roll-gateway",
       target: "gateway", endpoint: "roll-gateway"}` to the member first, its port as `base_url`, and
       the member recorded with `relay: true` (GatewayMember; a `url` sent is then ignored); leaving
       closes that forward. `providers` unset: every provider the member reports. 400 a URL that isn't the
       plan's; 404 no plan, or not one of the owner's live machines; 409 a member that never said a
       seal key or has no providers, or a host that's gone. A failure of either daemon is recorded on
       the member (`error`) and answered with its status (400 invalid, 409 not found or conflict, 503
       offline or no answer, 422 otherwise); a member that refused the endpoint has its new key revoked
       again. A sandbox joins on its own on its first `hello` while `new_sandboxes` is set.
DELETE /v1/code/agents/{owner}/gateway/members/{machine} → GatewayPlan
       `endpoint.remove {endpoint: "roll-gateway"}` to the member (best effort: it may be gone or
       offline) and `gateway.client.revoke` to the host, then the plan without it. A host that doesn't
       revoke keeps the member, with `error`, and answers its status. 404 not a member.
POST /v1/code/agents/{owner}/gateway/move GatewayMove {to, org?} → GatewayMoved {plan, left?: [{what, why}], wiped}
       Moves the gateway to `to` (docs/code/gateway.md, "Moving it"): `gateway.export {move_id,
       seal_key}` to the host with `to`'s seal key from its last `hello`, `gateway.import {move_id,
       settings, sealed}` to `to` with the host's box unchanged and the host's settings without its
       listen addresses, then the plan names `to` with no URLs and every member joins again (as
       POST …/members with no `url`), and the old host gets `gateway.remove` (`wiped: false`: it
       forgets the gateway at its next `hello`). `left`: what `to` couldn't take, by name. Until the
       plan changes, a failure leaves it as it was and `to` drops what it took in. 400 `to` is the
       host already; 404 no plan, or `to` isn't one of the owner's live machines; 409 the host is
       gone or doesn't report its gateway, `to` never said a seal key, or the gateway moved
       meanwhile; a daemon's failure is answered as for members (400, 409, 503, 422). The commands
       route refuses `gateway.export` and `gateway.import` (403): only this route sends them. A host
       too old to export (it answers `gateway.export` with `UNKNOWN_COMMAND`) still moves: `to` gets
       `gateway.configure` with the settings and nothing sealed, and `left` names each sealed key
       (`why`: `MOVE_OLD_KEY`), each account (`MOVE_OLD_SIGNIN`) and the public address's keys.
       With `org`, a person's gateway becomes that organization's (docs/code/gateway.md, "To an
       organization") and `plan` is the organization's: `to` is one of its machines. 400 `{owner}`
       is an organization; 403 the person doesn't run `org`; 404 `to` isn't `org`'s; 409 `org` has
       a gateway of its own.
PUT /v1/code/agents/{owner}/gateway/public GatewayPublicSet {on} → GatewayPlan
       The public address on or off (docs/code/gateway.md, "The public address"). The first time, the
       plan gets `public: {slug, on, url}`, `slug` `<owner>-<four letters>` and kept from then on; off,
       every request to it is refused at once and its keys kept. 404 no plan; 409 this roll serves no
       public addresses (`ROLL_CODE_GATEWAY_URL` empty).
POST /v1/code/agents/{owner}/gateway/keys GatewayKeyNew {name, seal_key, limits?} → GatewayKeyMade {client, sealed, url}
       A key for the public address (made if it isn't yet): `gateway.client.issue {name, machine:
       null, seal_key, public: true, limits, by}` to the host, its box (sealed to `seal_key` with
       `roll-gateway-public-key`) answered unchanged; the relay keeps the key's hash only. `limits`:
       `{models?: [pattern], expires_at?, daily_tokens?, per_person?}`, a manager's to choose; a key of
       someone who doesn't manage the gateway gets the plan's `member_limits` with `per_person` (their
       daily tokens counted across all their keys), and limits they send are a 403. 400 a name (1 to 64 bytes, one line), a seal
       key or limits; 404 no plan; 409 no public addresses here, the host is gone, or it's too old to
       answer the key's hash (the key revoked again); a daemon's failure as for members. The commands
       route refuses `gateway.client.issue` with `public` (403). Only this route and a guest claim send it.
DELETE /v1/code/agents/{owner}/gateway/keys/{client} → 204
       Revokes a public key: refused at the address at once, and `gateway.client.revoke` to the host
       now or at its next `hello`. A key that isn't there is revoked already (204). 404 no plan.
       Every gateway route above is Code::manages (401 anonymous, 403 agent tokens, review apps and
       other owners; machine tokens are 401), except POST and DELETE …/keys, which the owner's
       people (below) use too, for keys of their own: someone who doesn't manage the gateway makes
       at most 16 live ones (409; keys being made count, held in the write that counts them) and
       revokes only one they made (403 another's). At the public address a key works only while its
       maker is the owner or in its org, asked on every request (else it's answered as an unknown key).

Guest access (docs/code/gateway.md, "Guest links"). Only managers create, list or revoke links
(401 anonymous, 403 agents, review apps, members and other owners). A link is a bearer credential
for one claim. No invitation, membership or roll session is created. Both claiming a link and
using the resulting key require its creator to still manage this gateway.

POST /v1/code/agents/{owner}/gateway/links {name, limits?, enable_public?} → 201 {link: {id, name, expires_at}, token}
       The `rgl_` token is returned once (`no-store`). The deadline in Unix milliseconds is 24 hours
       from creation or the key's earlier end date. Limits default to the plan's current member limits
       and apply to this key alone. `enable_public: true` explicitly turns on the public address
       in the same transaction. 400 invalid name, limits or past expiry, 404 no plan, 409 public
       address off or too many pending links.
GET /v1/code/agents/{owner}/gateway/links → [{id, name, expires_at, client_id?}]
       Unexpired pending links and claimed keys. `expires_at` is the claim deadline. A `client_id`
       identifies the resulting key in `gateway.status`. No token or key is returned.
DELETE /v1/code/agents/{owner}/gateway/links/{id} → 204
       Cancel a pending link or revoke the key it issued, including a claim racing this request.
       404 unknown link.
POST /v1/code/agents/{owner}/gateway/links/claim {token, seal_key} → {sealed, url, limits}
       Anonymous. The host seals a new public key to the recipient's one-time browser key with
       `roll-gateway-public-key`. The response is `no-store`. The link is spent atomically with
       activation. 400 invalid body or seal key, 404 missing, expired, used or revoked link or maker
       no longer a manager, 409 public address off or a competing claim, 503 host unavailable.

"Your model access" (docs/code/gateway.md): the owner's people (the owner, its org's admins and
members, signed in; 401 anonymous, 403 agent tokens, bots, review apps and anyone else). A person's
accounts and keys are the ones they added or made (`added_by`, `created_by`, set by the relay to the
person asking); whoever manages the gateway acts on anyone's. 404 no plan; 409 the host is gone; a
daemon's failure as for members.

A person's gateway in the organizations they run (docs/code/gateway.md, "In an organization"). Whoever
manages `{owner}`: signed in, never an agent token.

GET /v1/code/agents/{owner}/gateway/shares → {shares: [{org: {id, name}, sandboxes, since, active,
       machines: [{id, name, joined, error}], bots}], orgs: [{id, name, uses: {id, name} | null}]}
       The organizations on it, and the others the person runs: `uses` is whose gateway one is on
       already (its own id: its own). `active: false` while it can't stand. `since` in milliseconds.
PUT /v1/code/agents/{owner}/gateway/shares/{org} {sandboxes?: bool = true} → as GET
       That organization's bots, and its sandboxes, run on it. 400 `{owner}` is an organization;
       403 the person doesn't run `{org}`; 404 no plan; 409 it has a gateway of its own or another
       person's, or this roll serves no public addresses.
DELETE /v1/code/agents/{owner}/gateway/shares/{org} → 204
       Its keys are refused at once. 204 too when there was nothing.
GET /v1/code/agents/{owner}/gateway/shared → null | {from: {id, name}, sandboxes, since, machines,
       bots, providers: [{provider, ready}]}
       The organization's side: whose it runs on, and never an account.
DELETE /v1/code/agents/{owner}/gateway/shared → 204

GET /v1/code/agents/{owner}/gateway/me → GatewayMe {owner, person, name, role: owner|admin|member,
       manages, host, seal_key?, signins, live, url?, accounts, others: [{provider, state}], keys,
       keys_seen, usage?: {from, to, tokens, requests, cost_micros, api_key_cost_micros,
       last_week_requests, everyone_tokens, models: [{key, tokens}], accounts: [{key, tokens}],
       accounts_tokens}}
       Their accounts and keys in full (from the host's `gateway.status` and last `hello`), their
       week from `gateway.usage` (by `client` over two weeks, by `account`, and by `model` and
       `account` narrowed to their keys with `clients`; models at most 8); of everyone else only
       totals and each account's provider and state, never an email, key or usage. It never wakes
       a sleeping host nor counts as its activity: `live: false` and no `usage` while the host is
       asleep or away, answered from its last `hello`.
POST /v1/code/agents/{owner}/gateway/signins GatewaySigninNew {provider, flow?} → GatewaySignin
       `gateway.signin.start {provider, flow, added_by: <the person>}` to the host. 409 someone who
       doesn't manage the gateway with 16 accounts already, a sign-in they started counting as one
       until it expires (or is cancelled).
GET /v1/code/agents/{owner}/gateway/signins/{id} → GatewaySigninStatus {id, state, account?, error?, added_by?}
DELETE /v1/code/agents/{owner}/gateway/signins/{id} → 204
POST /v1/code/agents/{owner}/gateway/signins/{id}/finish GatewaySigninPaste {sealed} → GatewaySigninStatus
       A sign-in's status, cancelled, or finished with the pasted address sealed to the host in the
       browser (`roll-gateway-signin:<id>`), passed unchanged in `gateway.signin.finish`. Each asks
       the host's `gateway.signin.status` first: 404 someone else's sign-in (unless they manage the
       gateway). 400 a box's shape.
PATCH /v1/code/agents/{owner}/gateway/accounts/{account} GatewayAccountSet {paused} → GatewayAccount
DELETE /v1/code/agents/{owner}/gateway/accounts/{account} → 204
       `gateway.account.pause {account, paused}` (it rests, still signed in, or is back in the turn)
       or `gateway.account.remove {account}` to the host, after its `gateway.status` says whose it is:
       403 someone else's (unless they manage the gateway), 404 no such account. Someone signed in who
       is out of the org now still acts on an account they connected, and only that: anything else
       is a 404, told from the host's last `hello` before the host is asked.

POST /v1/code/agents/{owner}/machines/{machine}/commands CommandRequest {id, command: Command} → Reply
       Forwarded to the machine's daemon; waits up to 30 s for its reply. `id` (1–128 characters) is
       the idempotency key, per sender: retrying with the same id never runs the command twice (the
       daemon keeps receipts by sender and id), a retry while the first waits shares its reply (another
       sender's command with that id waiting is a 409 conflict), and a link that drops and comes back
       within the wait gets the command again. Owner's tokens, agent tokens too (401 anonymous, 403
       others; 404 an unknown or revoked machine). The daemon is told who sent it: the owner's name,
       `agent:<name>`, or `admin`.
       When `MachineInfo.file_attachments` is true, `thread.create`, `message.send` and `message.edit`
       accept files in `attachments` as `{name, mime, data, text_offset?}` with standard base64 data.
       Optional `text_offset` is the insertion point in the plain prompt counted in UTF-16 code units.
       Send files in prompt order. Adjacent files can share an offset and retain their array order.
       The saved prompt stays plain. The daemon inserts numbered references in the provider's input.
       Limit 32 files, 5 MiB each and 10 MiB decoded per message or across a thread's queue. A file alone can start
       a run. With the flag absent or false, send only images supported by the selected model.
       `endpoint.set {endpoint, key?}` (owner only): 400 before it reaches the machine for a spec
       `EndpointSpec::check` refuses or a `key.sealed` that isn't a roll-seal-v1 box (the relay can't
       open one; it forwards it and keeps nothing). `endpoint.check` answers `endpoint_checked`.
       `gateway.*` (owner only; docs/code/gateway.md): 400 before it reaches the machine for
       `gateway.configure` settings `GatewaySettings::check` refuses (an unspecified listen address,
       an unknown upstream in a route, a key header), a `gateway.key` `key.sealed` that isn't a
       roll-seal-v1 box, or a `gateway.client.issue` `seal_key` that isn't 32 bytes of base64url.
       Replies: `gateway.client.issue` → `gateway_client {client, sealed}` (the key sealed to
       `seal_key` for the `roll-gateway` endpoint), `gateway.test` → `gateway_tested {checks}`,
       `gateway.status` → `gateway_status`, `gateway.usage` → `gateway_usage`, `gateway.log` →
       `gateway_log {entries}`, `gateway.log.body` → `gateway_log_body`; the rest `ok`. A machine
       that hosts no gateway answers 404 for everything but `gateway.configure` and `gateway.remove`.
       Agent tokens drive threads only (403 otherwise, docs/code/agents.md "Machines, login and
       tokens"): `thread.create` in `ask` or `auto_edit` (the default for an agent, while a person defaults to `full_access`),
       `thread.configure` only lowering the thread's modes, `thread.fork`, `thread.archive`,
       `thread.unarchive`, `message.send`, `message.unqueue`, `message.edit`, `message.reorder`,
       `message.promote`, `run.interrupt`, `thread.publish`,
       `diff.get`, `git.status`, and `fs.list`/`fs.read` in a project. The rest (`terminal.*`,
       `fs.write`, `fs.list` without a project, `request.respond`, `project.add`, `project.remove`,
       `project.update`, `project.pull`, `thread.delete`, `checkpoint.rollback`, `provider.refresh`,
       `disk.*`, `machine.configure`, `endpoint.*`, `gateway.*`) needs Code::manages.
       `disk.look` → `disk_found {items: [{path, kind: build|packages|downloads, bytes, in_use}],
       partial}` is what the machine can make again; `disk.clear {paths}` → `disk_cleared {freed, kept,
       more}` clears those of it (`more`: still going when the reply was due).
       `run.interrupt {thread, run?}` stops the active run and its delegated tasks. If `run` is set
       and no longer active on this thread, the daemon returns `ok` and leaves the thread and its tasks alone.
       `machine.configure {settings: MachineSettings}` replaces the machine's settings whole
       (docs/code/agents.md, "Machine settings"); the reply comes after the daemon's `hello` with them
       (Machine.info.settings). Settings that would carry a credential or an address (a variable named
       like a key, token, URL, endpoint, proxy or host), or break MachineSettings::check, are a 400
       here and never reach the machine.
       200 with the Reply, or Reply.Error {type: "error", code, message, error /* = message */} with
       not_found 404, invalid 400, conflict 409, provider 422, internal 502,
       machine_offline 503 (not connected), timeout 504 (no reply in time).
       A sandbox machine that is asleep, stopped by its owner, or on its way down is woken by any
       command (also `project.add` through …/projects and the MCP tools, which call this route): the
       sandbox is set running (Machine.sandbox.status "starting" on the stream) and the request is held
       until its daemon's link is up, at most ROLL_SANDBOX_WAKE_TIMEOUT (180 s), then the command goes
       out once and waits for its reply as usual (so allow for 180 + 30 s; a proxy in front of the API
       must too). A wake that runs out answers machine_offline "the sandbox is still waking up …; send
       the command again with the same id": the sandbox keeps waking, and the same id is safe to send
       again. A sandbox being deleted (or failed) never wakes: machine_offline at once.
       `bot.start` (a bot's turn, Bots) is roll's own: this route answers it 403.
       With `background: true`, a new `project.add` clone replies `created` after storing the
       project. Its mirrored `clone_status` is {status: "cloning", progress: number | null}
       (percent received), {status: "failed"} on failure, and absent once usable. Retry a
       failure by adding the same path with a fresh command id. Without the flag, the
       command waits for the checkout.
       Commands on a roll code repo (docs/code/agents.md, "Agents in roll code"): `project.add` with
       `clone: {owner, repo}` and `thread.publish` in a project that is a roll code repo carry a grant
       for that repo to the daemon. The repo is the machine's owner's, or another owner's the sender
       reaches (a person, a bot's asker, the operator; 400 for an org's own token): 404 when it doesn't
       exist or the caller can't read it; publishing needs write access to it (403); 403 `member_machines`
       when its org keeps its repos to its own machines (docs/code/agents.md, "Agents in roll code"). A
       clone's grant only fetches; a publish's pushes only the thread's worktree branch (400 when that
       is the repo's default branch; a thread without a worktree gets none). New thread and
       bot worktrees, `project.pull` and
       `project.update` with `settings.auto_pull` (it pulls at once), in a roll code project carry a
       fetch-only grant too (docs/code/agents.md, "Project settings"); `project.pull` answers
       {type: "pulled", at, outcome: {status: "pulled", branch, from, to, commits} | {status:
       "up_to_date", branch} | {status: "skipped", reason, message} | {status: "failed", message}}.
       `thread.publish` answers Published {branch, commit, change: number | null /* the branch's open
       change */, url: string | null, landing?: Landing /* with land: true */};
       Landing = {status: "landed" | "queued" | "blocked" | "conflict" | "failed", message, blockers: string[]}:
       the land goes through POST /v1/code/changes/{id}/land with the caller's token (the merge queue on a
       queue repo, the landing rules otherwise), and a blocked or conflicting land is still a 200.

POST /v1/code/agents/{owner}/machines/{machine}/projects {id /* idempotency key */, repo: {name, description?,
       visibility?, default_branch?}, path?, name?, background?} → Reply (200, as for commands)
       Creates the repo (POST /v1/code/repos on the caller's behalf: its 403/422 pass through; a 409, the
       repo already existing, is a retry and goes on), lands a README as the first commit if the repo has
       no history, and clones it onto the machine as a project
       (`project.add` with `clone`). Code::manages (401 anonymous, 403 agent tokens and others,
       404 an unknown machine, 400 without id or repo.name).
POST   /v1/code/agents/{owner}/threads/{thread}/work {work?: "wi_…" | "owner/repo#N", repo?: "owner/name",
       labels?, lease_s?, agent?} → WorkItem | 204
       The thread takes a work item: `work` (read as the caller: 404 if it can't), or the next open one
       claimed from `repo` (POST …/work/claim as `agent`, default the caller's agent or
       `agent:<machine name>`; 204 when none matches). It must be one of the owner's repos (400), and
       becomes the thread's `work`. 400 with neither; 404 an unknown thread. A claim the item has when
       the thread takes it is kept alive (renewed by its lease length once half is left) while the
       thread works: running, or idle under 10 minutes, not archived, its machine connected. Then
       it runs out like any other. A `thread.publish` links the branch's change to the item
       (PATCH /v1/code/changes/{id} {work_item} as the sender), so landing it completes the item.
DELETE /v1/code/agents/{owner}/threads/{thread}/work → 204: the thread lets go of it (the claim stays,
       no longer kept alive).
       Both: owner's tokens, agent tokens too (401 anonymous, 403 others).

Thread.change = {repo /* owner/name */, number, status: "checking" | "failing" | "blocked" | "ready" | "queued"
       | "landed" | "conflict" | "closed", url, detail: string | null} and Thread.work = {id, repo, number,
       title} are filled by the relay from roll code (the daemon never sets them) and follow the change
       as it moves, as new `entity` events on the stream.

Grants (`rlg_…`) only open git, for their one repo: fetch, and push for a publish. Every API route
answers 401 to one, even on an open daemon. They expire after 10 minutes and stop at once when the
machine is revoked.

GET /v1/code/agents/connect    the daemon's WebSocket (Authorization: Bearer rlm_…; only machine tokens,
       looked up on every connect: 401 otherwise). Without an upgrade: 200 MachineLogin {machine: Machine,
       owner}, the machine the token opens (`roll agent login --machine-token`). Text frames of
       DaemonFrame / RelayFrame JSON: hello → welcome {machine, owner, resume_from}, entities → ack,
       delta, command → reply, ping/pong (every 20 s; 60 s of silence closes). Frames up to 16 MiB.
       Close codes: 4400 protocol error (wrong version, no hello), 4401 revoked (stop, don't retry),
       4409 replaced by a newer link of the same machine, 1012 reconnect (the owner moved nodes).
DELETE /v1/code/agents/connect → 204   a machine revokes itself with its own token (`roll agent logout`):
       the same as DELETE …/machines/{machine}; 401 for any other token.
```

**Shares** are read-only copies of a thread behind a public link, `{web}/agents/s/<id>`
(docs/code/agents.md, "Shares").

```
POST   /v1/code/agents/{owner}/threads/{thread}/shares {subtree?: bool} → 201 ShareSummary
       Freezes the thread's records from the mirror (with `subtree`, the subagent threads it delegated to,
       recursively, at most 64 threads; forks are separate threads and stay out). Terminals, attachments'
       bytes and queued messages are left out; the machine's home directory and any /home/<user>,
       /Users/<user> or /root starting a path become `~` in every string. Over 4 MiB, tool outputs and
       diffs are cut to their ends (`trimmed: true`); still over is a 422, as is a 501st share.
       Code::manages; 404 when the mirror has no such thread.
GET    /v1/code/agents/{owner}/shares → [ShareSummary]   newest first; owner's tokens (agents too), else 404
DELETE /v1/code/agents/{owner}/shares/{id} → 204          Code::manages; the link stops working at once
GET    /v1/code/agents/shares/{id} → Share               no caller needed; `Cache-Control: no-store`; 404 unknown

ShareSummary = {id /* shr_ + 24 hex */, title, thread, subtree, url /* {web}/agents/s/<id> */, threads, runs,
                bytes, created_at, created_by}
Share = {id, owner, title, thread, subtree, machine: {name, os?}, created_at, trimmed,
         entities: [Entity] /* project, threads, then runs, requests, checkpoints and nodes as they happened */}
```

A share is a copy: later work on the thread, revoking its machine or deleting the thread leave it as
it was. `shares` (like `login`) is a reserved owner name, so `/v1/code/agents/shares/…` never names an
owner, and it isn't routed by owner in a cluster.

In a cluster every `/v1/code/agents/{owner}/…` request and every machine link of the owner run on the
node holding the lease `agents:<owner id>` (docs/code/cluster.md).

### Sandboxes

Machines roll hosts for an owner (docs/code/agents.md, "Sandboxes"): each is a container running
`roll agent up` with a machine of its own, so it also appears in `/machines`, `/state` and `/events`
with `Machine.sandbox` set. The owner or an admin manages them (401 anonymous, 403 other owners and ordinary agent tokens).
A live bot turn in the admin's own signed-in chat can also read this owner's list and usage. Its
list omits account, plan limit and secrets metadata. A change from that bot returns HTTP 202
`{approval: BotRequest}` for the person, including on DELETE. A create takes only `name`, `size`,
`temporary` (`{idle_minutes}` or `{idle_hours}`) and `idle_minutes` in that case. The card expires after ten minutes, binds the target, price and image, and applies
once through the usual operations only on approval. The bot never receives a machine token.
Requests record what the owner wants and the owner's reconciler makes the backend match (at
once for start, stop and delete; creates in the background) and every change of what the canvas
shows is a `machine` event. Times are milliseconds.

```
GET    /v1/code/agents/{owner}/sandboxes → {sandboxes: [Sandbox] /* oldest first */, sizes: [Size & {hourly: SandboxPrice}]
       /* the first is the default; hourly: what an hour of it is charged now */,
       max /* per owner; roll's own account (roll billing's `internal`): as many as an owner's machines */,
       unlimited /* true for roll's own: no limit worth showing */,
       asleep_free_gb /* sleeping disk the owner's plan has for free, GB kept all month (docs/billing.md, "Plans"); past it
         hourly.stopped is charged; null where roll billing doesn't charge for sandboxes */,
       enabled /* false: sandboxes are off (creating one is a 503) */,
       local /* they run in this server's own Docker, so they reach its network (a gateway, docs/code/gateway.md) */,
       copies /* a new one can start as a copy of another (copy_of) */}
       Answers name a price only: never where a sandbox runs, what it costs roll, or a markup.
POST   /v1/code/agents/{owner}/sandboxes {name?, size? /* a Size name */,
       copy_of? /* sbx_…: start with that one's disk and env, at its size (docs/code/agents.md, "Copies") */,
       env?: {NAME: "value"},
       secrets?: {project /* id or name */, environment /* "development" or "staging:/api" */},
       project?: string /* a workspace project (prj_…) of the owner's own namespace: its namespace pays */,
       role?, color?, tags?, temporary? /* as PATCH …/machines/{machine}, checked before anything is made */,
       idle_minutes? /* 1 to 1440: asleep after this long with nothing going on; else the server's */}
       → 201 {sandbox: Sandbox /* status "creating" */, machine: Machine}
       env is passed to the sandbox only (e.g. ANTHROPIC_API_KEY, OPENAI_API_KEY): sealed with ROLL_SECRET_KEY
       until the backend has it, then dropped; never returned. At most 32 names (uppercase, digits, _),
       values one line of at most 4096 characters, 32 KiB in all; ROLL_*, HOME, USER, PATH,
       SHELL and IS_SANDBOX are reserved. secrets adds a roll secrets environment's values under env (docs/secrets.md):
       the project must have one of the owner's repos on its canvas, the environment can't be protected, the
       caller must be able to reveal it in roll secrets (a session, a roll token's rules or the operator; never
       a code owner token), and its values follow env's rules. 400 bad name, size, env or secrets; 403 the
       caller can't reveal secrets.environment (nothing is made); 402 {error, code: "spend_cap_reached",
       plan_limit: PlanLimit} the account that would pay (roll's machines) has reached its spend cap (nothing
       is made); 422 at the owner's limit (deleting ones count until gone), without ROLL_SECRET_KEY on the
       server, or a project that isn't of the owner's namespace (an org's owner on the org's projects, a
       person's on their own); 503 sandboxes are off, or project without the workspace.
       With copy_of, env goes over that one's, and its values from roll secrets stay their copier's (read
       again as they may now). 400 with secrets or another size, 404 not one of the owner's, 409 it isn't up
       yet, it failed or it's being deleted, 422 this server's backend can't copy.
POST   /v1/code/agents/{owner}/sandboxes/{id}/start → Sandbox   desired "running" (asleep ones too: a wake now);
       409 while it's being deleted
POST   /v1/code/agents/{owner}/sandboxes/{id}/stop  → Sandbox   desired "stopped" (billed from then at its stopped
       rate, for keeping its disk, if anything; a command to it starts it again)
POST   /v1/code/agents/{owner}/sandboxes/{id}/update → Sandbox   no body. Use the server's current image.
       A running sandbox restarts. An asleep one loses its memory snapshot and stays asleep until it wakes.
       Home, disk volumes and machine id stay. The writable root, /tmp and VM scratch disk are lost.
       Already current is a no-op. 404 unknown, 409 changing state or unsupported,
       503 unavailable. Only an owner or admin can request this (agents:admin for scoped access).
POST   /v1/code/agents/{owner}/sandboxes/{id}/disk {gb?, max_gb? /* one of them at least */} → Sandbox
       gb: its disk's size now, while it runs (nothing on it stops); max_gb: how large it gets by itself as it
       runs low (docs/code/agents.md, "Room on the disk"), at any time. What isn't given stays. 400 neither;
       404 unknown; 409 its disk can't change (disk_max_gb unset), it isn't running or it's changing state;
       422 smaller than it is, or past disk_limit_gb; 503 no room for it now
POST   /v1/code/agents/{owner}/sandboxes/{id}/runs {command /* a shell line, at most 64 KiB */, cwd? /* absolute, or in
       the home (default) */, env?: {NAME: "value"} /* 64 at most, 64 KiB in all; for this command only */,
       timeout_s? /* 1 to 86400, default 3600 */, id? /* srn_ and 16 to 40 letters and digits, yours */}
       → 201 SandboxRun   Runs it on the sandbox, which is woken first, whether or not anyone reads it; the sandbox
       stays up until it ends (docs/code/agents.md, "Running commands"). 200 and the same run when the id has run
       already, so asking again is safe. 400 as given; 404 unknown, or no such folder; 409 the sandbox's roll is
       from before this: update it; 429 16 are running; 503 it can't be reached: ask again. Never a bot's (403).
GET    /v1/code/agents/{owner}/sandboxes/{id}/runs → {runs: [SandboxRun] /* newest first; the last 20 that ended */}
       A sandbox that restarts forgets them; one that slept doesn't.
GET    /v1/code/agents/{owner}/sandboxes/{id}/runs/{run}?after=&tail=&max=&wait_s=&until=&base64=
       → {run: SandboxRun, output: [{stream: "stdout" | "stderr", text? /* or, with base64=true, data */}],
          next /* the next read's after */, skipped? /* bytes before output it doesn't hold */, more? /* read on now */}
       after: go on from an earlier next; else tail: the newest this many bytes; else all that's kept (2 MiB while it
       runs, 512 KiB once it ended). max: at most this many bytes. wait_s: up to 45 s for something new, or with
       until=end for its end. Reading with after slows a command that writes faster instead of losing output.
POST   /v1/code/agents/{owner}/sandboxes/{id}/runs/{run}/stop → SandboxRun   it and what it started end (asked, then
       killed after 5 s)
PUT    /v1/code/agents/{owner}/sandboxes/{id}/files?path= (a gzipped tar) → {path, bytes}   unpacked in that folder, made
       if it isn't there; files of the same name are replaced, others stay. Any size, sent as it comes
GET    /v1/code/agents/{owner}/sandboxes/{id}/files?path= → that file or folder as a gzipped tar, under its own name
SandboxRun = {id /* srn_… */, command, cwd, status: "running" | "exited" | "timed_out" | "stopped", exit_code? /* 124 at
       its time limit, 143 stopped, 128 and the signal when one ended it (137: most often out of memory) */,
       timeout_s, started_at, ended_at?}
PUT    /v1/code/agents/{owner}/sandboxes/{id}/ports/{port} {public: boolean} → Sandbox
       Whether anyone with its address may open what runs on the port, or only the owner's people (as every port
       starts; docs/code/agents.md, "Previews"). A person's: 403 for a bot. 400 port 0; 404 unknown; 409 at 32
       shared ports; 503 without previews.
POST   /v1/code/sandboxes/visit {to /* the page's URL */, state /* what the preview sent the browser here with */} → {url}
       A one-use ticket to a page of a sandbox's preview, as the person signed in: url opens it, in the browser it
       began in, within a minute. 400 not a preview's page; 401; 403 for a token; 404 no such sandbox, or one of an
       owner they don't manage; 503 without previews.
DELETE /v1/code/agents/{owner}/sandboxes/{id} → 204 the backend deleted it and its data, and its machine is
       revoked (machine_removed); 202 Sandbox ("deleting") while the backend is still at it (retried).
       Removing a sandbox's machine (DELETE …/machines/{machine}, or `roll agent logout` in it) deletes the
       sandbox the same way. 404 for an unknown or deleted sandbox.
GET    /v1/code/agents/{owner}/sandboxes/usage?month=YYYY-MM (default: this UTC month)
       → {owner, month, sandboxes: [{sandbox, name, size, ...Charges}], totals: Charges}
       Charges = {running_ms, running_hours, stopped_ms, stopped_hours /* asleep too */,
                  price_usd /* what it's charged */}
       Time as the reconciler saw it (it looks every 30 s), deleted sandboxes included, each look's time at the
       rate of that look (docs/code/agents.md, "Metering"). Amounts are summed exactly and rounded to the
       micro-dollar (0.000001). 400 for a malformed month.

Sandbox = {id /* sbx_… */, name, machine /* mch_… */, size: Size, hourly?: SandboxPrice /* as of the last look */,
           status: "creating" | "starting" | "running" | "stopped" | "failed" | "deleting" /* = Machine.sandbox.status */,
           update_available: boolean /* the last reported image differs from the configured one */,
           image_pending: boolean /* the host has yet to boot the requested image */,
           image_failed: boolean /* the host fell back to the previous image. Update retries */,
           desired: "running" | "stopped" | "asleep" | "deleted" /* asleep: the reconciler stopped it while idle */,
           stopped_reason?: "idle" | "owner" /* while stopped: asleep, or the owner's stop */,
           error?: string /* what went wrong last, in roll's words (the host's own go to the server's log) */,
           created_at, updated_at, last_active_at? /* its machine last did something; it sleeps a window after */,
           secrets_by? /* who copied secrets into its env: roll secrets' maker (usr_…, token:…, operator; an admin's session is the person) */,
           secrets_dropped? /* why the copied secrets were taken out: secrets_by may no longer reveal them */,
           secrets_unset? /* the copied variables it last started without, as they don't resolve for secrets_by, and why (names only) */,
           project? /* the workspace project it was made for */,
           account? /* roll's machines: the billing account its machine is in (org_…, usr_…, roll), as last made or moved */,
           copy_of? /* the sandbox (sbx_…) it was made as a copy of */,
           disk_max_gb? /* how large its disk (size.disk_gb: what it is now) gets by itself; unset where it can't change */,
           disk_limit_gb? /* the largest its memory and plan allow */,
           preview? /* where its ports open in a browser, with "{port}" for the port; unset without previews */,
           public_ports: number[] /* those anyone with the address may open */,
           idle_minutes: number | null /* asleep after this long with nothing going on; null: never by itself */,
           expires_at: number | null /* when a temporary one is deleted, unless it's used again; null: kept */,
           plan_limit?: PlanLimit /* the plan limit behind error, when it was one */}
PlanLimit = {code: "limit_reached" | "rate_limited" /* 429s: tried again, no sooner than retry_after */
                   | "size_not_allowed" | "account_suspended" /* 403s */ | "spend_cap_reached" /* 402 */,
             limit?: "awake" | "machines" | "vm_memory_gb" | "creates_per_minute" | "creates_per_day" | "tiers"
                     | "max_shared" | "max_vm" | "max_disk_gb" | "spend_cap",
             account? /* whose plan: org_… or usr_… */, retry_after? /* seconds */}
SandboxInfo = {local? /* true: in this server's own Docker, as SandboxList.local */, size /* a Size name */, tier /* as Size.tier */, status /* as Sandbox.status */, hourly?: SandboxPrice,
               stopped_reason? /* as Sandbox.stopped_reason */,
               disk?: {gb, max_gb} /* its size and what it grows to by itself, where that can change */,
               preview?, public_ports? /* as Sandbox's */}   (Machine.sandbox)
Size = {name /* "standard" */, cpu, memory_gb, disk_gb, tier: "shared" | "vm" /* vm: a microVM with its own kernel (Docker
        runs natively), on the machines backend only; "shared" when a client reads one from before tiers */}
SandboxPrice = {running: {price_usd /* an hour running */},
                stopped: {price_usd} /* an hour stopped or asleep: keeping its disk, or 0 */}
               /* dollars to the micro-dollar; unset for one look after an upgrade from roll's own prices */
```

A stopped sandbox automatically takes the current image before its next cold start, including a start
triggered by a command. An ordinary wake keeps its checkpoint and image. Only an explicit update
discards saved memory to change images, except on the sandbox that hosts its owner's model gateway:
it takes the current image while it's asleep, unless a thread or terminal is open there. The update route returns 200 when accepted. A pending
image can wait for the next start or for a host upgrade. A failed pull leaves the sandbox on its
old image with `image_failed` and `update_available` true. Image names and digests stay on the server.

A `failed` sandbox stays until it's deleted (a refused create isn't tried again). One that stopped on
its own while it should run is started again. A running one goes to sleep (desired "asleep", status
"stopped", stopped_reason "idle") once its machine has done nothing for ROLL_SANDBOX_IDLE_STOP (30 min;
`0` keeps sandboxes up), or its own `idle_minutes`: no command running on it from outside, no thread on it starting or running (a thread waiting on its user is idle),
no command for it and no terminal output. "starting" is a stopped sandbox on its way up again (a wake,
or start); its machine comes online once its daemon connects. Asleep, it's billed only its stopped rate.

Copied secrets go to its code only while `secrets_by` may reveal them. Only where they came from
(project, environment and which variables) is kept, never the values: they're read again from roll
secrets as `secrets_by` may now at its create and at each start (a wake too), so a value rotated
since reaches it at its next start (the variables it was made with; one deleted from the
environment since is unset). Once the copier can't reach the project or reveal the environment
(removed, demoted, a token revoked), the sandbox starts without those variables, its home and the
rest of its env kept (`secrets_dropped` says why, and they stay out). Only the copied variables
count: a key of the environment it didn't copy never holds it up, and a copied one that doesn't
resolve for `secrets_by` (a reference to a protected environment) is left unset and named in
`secrets_unset`. While its source environment is deleted but recoverable, its create and starts
wait (`error` says why); once purged, the copied values are taken out. Every backend changes what it
starts with in place of what it made: docker a new container on the same home volume (or the same
one when nothing changed), fargate what it keeps for its next task, machines a change of the machine's env sent with its
start (`set` and `unset`), its disk kept. A sandbox made
before the source was kept doesn't say which variables they are: it keeps what it was made with
while its copier can still act, isn't started once they can't (its `error` says so), and gets
fresh reads once it's deleted and made again.

### Automations

Triggers, filters and steps that run the owner's agents and talk to the world (docs/code/automations.md).
The wire types are `agent_proto::automation` (Rust) and `apps/dashboard/src/lib/automations-api.ts`;
times are milliseconds. Reading (lists, runs, the catalog, dry runs) is the owner's tokens', agents
included (404 to everyone else); changing automations, their secrets, cancelling and retrying runs is
Code::manages (401 anonymous, 403 agent tokens); running one by hand is Code::manages, or an agent token
when the automation has `allow_agents`. Every change of an automation or a run is an `automation`,
`automation_removed` or `automation_run` event on the owner's stream (`GET …/events`, with a cursor, so a
reconnect catches up), and a `notify` step's notice is a `notice` event (no cursor), kept for later too.

```
GET    /v1/code/agents/{owner}/automations → [Automation] /* oldest first, deleted ones left out */
POST   /v1/code/agents/{owner}/automations AutomationSpec → 201 AutomationSaved
       400 a bad spec (the message says where: "steps.2.config.prompt: unclosed {{"), an unknown trigger
       source or step kind, a config its kind refuses, secrets used outside a webhook's header values;
       422 at 200 automations, or a webhook trigger without ROLL_SECRET_KEY on the server.
       A webhook trigger gets its URL and a secret (AutomationSaved.webhook_secret, `rlh_…`, shown once).
GET    /v1/code/agents/{owner}/automations/catalog → Catalog /* every trigger source and step kind, with
       JSON Schemas; integrations' too (needs_setup: not connected yet). Each field of a config's
       properties has "x-order": n, the order to show it in (JSON objects arrive sorted) */
POST   /v1/code/agents/{owner}/automations/test TestRequest → TestResult
       what the automation would do with the event: the trigger's and each filter's verdict, each step's
       config with its templates filled in. Runs nothing; secrets are never filled in.
GET    /v1/code/agents/{owner}/automations/runs?automation=&status=&before=&limit= → [AutomationRun]
       newest first, 50 by default, at most 200; `before` a run id (the next page)
GET    /v1/code/agents/{owner}/automations/runs/{run} → RunDetail {run, event}
       (a run for an issue someone who can't push opened, on a trigger that takes `anyone`'s,
       `trusted_author: false` in its data: `event.data` and `run.event` carry `outside: true`, and
       so does each such run's `event` in the runs lists, for MCP's lockdown). The owner's bot that can't
       write to the event's repo reads a preview in it as on the change: that it failed, not why
GET    /v1/code/agents/{owner}/automations/notices?before=&limit= → [Notice]
       the notify steps' notices, newest first (the newest 200 per owner are kept), 50 by default, at most
       200; `before` a notice's `at` (the next page). For a dashboard that wasn't open when they came.
POST   /v1/code/agents/{owner}/automations/runs/{run}/cancel → AutomationRun /* "cancelled"; what its steps
       made only for the run (a sandbox) is cleaned up; a final run is answered as it is */
POST   /v1/code/agents/{owner}/automations/runs/{run}/retry → AutomationRun /* a failed or cancelled run goes on
       from the step that stopped it (its attempts start over); 409 for a run that isn't. The run gets
       `retried_at` (its time counts from there); each step that goes again keeps its error and a
       "Retried after the run failed: …" line in its log */
GET    /v1/code/agents/{owner}/automations/{id} → Automation
       Automation.flow_marks {untrusted, private, why} is there while it keeps its maker's flow marks (a
       token that had read outside text or private data saved it; docs/mcp.md, "Hand-offs carry the
       marks"): each run starts with them. A save in a person's signed-in session clears them.
PUT    /v1/code/agents/{owner}/automations/{id} AutomationSpec & {revision?} → AutomationSaved
       replaces the definition; with `revision`, 409 {error, current: Automation} when it isn't the current one.
       Runs going on keep the definition they started with.
DELETE /v1/code/agents/{owner}/automations/{id} → 204 /* its runs going on are cancelled; its secrets dropped */
POST   /v1/code/agents/{owner}/automations/{id}/enable  → Automation
POST   /v1/code/agents/{owner}/automations/{id}/disable → Automation /* new events start nothing; runs going on go on */
POST   /v1/code/agents/{owner}/automations/{id}/run RunNow {input?, data?, key?} → 202 AutomationRun
       an event of source `manual`, kind `run`, data {…data, by, input}; the same `key` is the same run (200 then).
       Any trigger can be run by hand (its filters still apply: a run they refuse is "skipped"). `data` is
       the event's data as the automation's trigger sends it (an object, at most 256 KiB; 400 otherwise),
       so a code or integration automation's steps read `event.data.title` and the like; `by` and `input`
       are roll's, whatever `data` says. The dashboard starts it from the trigger's sample.
GET    /v1/code/agents/{owner}/automations/{id}/runs?status=&before=&limit= → [AutomationRun]
PUT    /v1/code/agents/{owner}/automations/{id}/secrets/{name} {value} → 204
       name: [A-Z0-9_], 1 to 64; value at most 8 KiB, sealed with ROLL_SECRET_KEY (422 without it) and never
       returned or logged; at most 20 per automation. Automation.secrets lists the names.
DELETE /v1/code/agents/{owner}/automations/{id}/secrets/{name} → 204
POST   /v1/code/agents/{owner}/automations/{id}/webhook/secret → AutomationSaved /* a new inbound secret, shown
       once; the old one stops working */
POST   /v1/code/agents/{owner}/automations/{id}/webhook  (no token: the signature is the credential)
       → 202 {event: "aev_…", duplicate: bool}
       Either `X-Roll-Signature-256: sha256=<hex HMAC-SHA256(secret, "{timestamp}.{body}")>` with
       `X-Roll-Timestamp: <unix seconds>` within 5 minutes (roll's own webhook signature), idempotent by
       `X-Roll-Delivery` (else the signature); or GitHub's `X-Hub-Signature-256` over the body with
       `X-GitHub-Delivery` as the key; or Jira Cloud's `X-Hub-Signature: sha256=<hex>` over the body with
       `X-Atlassian-Webhook-Identifier` as the key (docs/code/automations.md, "Jira"). The body (JSON, else text; at most 256 KiB) is `event.data.body`,
       the headers `event.data.headers` (signatures left out). 401 a bad or old signature, 404 no such
       automation or not a webhook trigger, 409 disabled, 413 too big.
```

### Linear

The owner's Linear workspace (docs/code/automations.md, "Linear"): connected by installing roll's
OAuth app as an agent (`actor=app`; needs `ROLL_LINEAR_CLIENT_ID`/`ROLL_LINEAR_CLIENT_SECRET` on the
server) or with a personal API key, and `ROLL_SECRET_KEY` either way (tokens are sealed, never
returned). The owner routes are Code::manages (401 anonymous, 403 agent tokens and other owners, 404 no
such owner). Times are milliseconds.

```
GET    /v1/code/agents/{owner}/linear → LinearStatus
       {connected, app: {oauth, webhook, webhook_url, redirect_uri, secret_key},
        connection: null | {kind: "oauth"|"api_key", workspace: {id, name, url_key, url}, user: {id, name},
          agent /* roll can be assigned and mentioned */, scopes, status: "ok"|"reauth", error, expires_at,
          created_at, created_by, settings: {repos: {TEAM: repo}, default_repo?},
          webhook: {mode: "app"|"workspace"|"manual", url, status: "ok"|"waiting"|"failing"|"needs_secret",
                    secret_hint, last_delivery_at, rejected_at, rejected_why}},
        deliveries: [{id, at, delivery, type, action, summary, result: "recorded"|"duplicate"|"ignored", events}]
          /* newest first, 20 (50 are kept) */}
DELETE /v1/code/agents/{owner}/linear → 204 /* revokes roll's OAuth token, or removes the webhook roll made
       for an API key (best effort), and forgets the connection; 404 not connected */
POST   /v1/code/agents/{owner}/linear/oauth {return_to?} → {url}
       Linear's authorize URL (scopes read,write,issues:create,comments:create,app:assignable,app:mentionable,
       actor=app, PKCE S256, a state good for 15 minutes and once). `return_to`: a dashboard path (default
       /dashboard/agents/settings/owner). 400 not a path; 422 no OAuth app on the server, or no ROLL_SECRET_KEY.
GET    /v1/code/linear/oauth/callback?code&state[&error]  (no token: the state is the credential)
       → 303 to {web_url}{return_to}?linear=connected, or ?linear=error&reason=… (a used or expired state,
       Linear refused, the workspace is another owner's). Installs the "Linear agent" automation once.
PUT    /v1/code/agents/{owner}/linear/key {key} → LinearStatus
       Checks the key with Linear, then makes a webhook for Issues and Comments with a fresh signing secret
       (webhook.mode "workspace"); a key that may not (not an admin's) leaves mode "manual": make one in
       Linear to webhook.url and send its signing secret to …/webhook/secret. 400 a malformed key or one
       Linear refuses; 409 the workspace is another owner's; 422 no ROLL_SECRET_KEY.
PUT    /v1/code/agents/{owner}/linear/settings {repos?: {TEAM: "repo" | "owner/repo"}, default_repo?} → LinearStatus
       Which roll code repo a team's issues are in (events carry it as event.data.repo); replaces the
       settings whole (what's left out is cleared). 400 bad names; 404 not connected.
PUT    /v1/code/agents/{owner}/linear/webhook/secret {secret} → LinearStatus
       A hand-made webhook's signing secret (sealed; only its last four characters show). 400 malformed;
       404 not connected; 409 an OAuth connection (the app's secret is the server's).
GET    /v1/code/agents/{owner}/linear/teams → {teams: [{id, key, name}]} /* from Linear; 404 not connected,
       422 the connection needs connecting again, 503 Linear is unreachable or rate limiting */
POST   /v1/code/linear/webhook          (no token: the signature is the credential) roll's app's deliveries
POST   /v1/code/linear/webhook/{hook}   a connection's own webhook (API keys)
       → 200 {recorded, duplicates, ignored} — `Linear-Signature` is hex HMAC-SHA256 of the body under the
       signing secret; the body's webhookTimestamp must be within 60 s. 401 a bad or old signature (noted
       on the connection: webhook.status "failing"); 404 no such hook or no app webhook secret on the
       server; 400 not JSON or over 1 MiB. A workspace no owner has is 200 with `ignored`.
```

### Lookups

What a picker shows for an integration's things, so nobody types an id
(`crates/code-control/src/agents/lookup/`, `apps/dashboard/src/lib/lookup-api.ts`). The server
calls the integration with the owner's stored token; only ids, names, colours and https pictures
come back. `Code::manages` (the owner or an admin; agents and review apps get 403), routed like the
rest of `/v1/code/agents/{owner}`.

```
GET    /v1/code/agents/{owner}/lookup/{source}/{kind}?q=&parent=&cursor=&ids=&limit=
       → {items: [Item], next?: cursor, problem?: Problem}
       Item {id, label, key?, hint?, group?, avatar? (https), color? (#rrggbb), icon?}
         id is what a field stores; key another value naming the same thing (a team's key, a
         label's name), so values saved before pickers still show their row. icon names a kind
         (user, agent, channel, private, group, team, role, a Linear state's type).
       Problem {code: "not_connected" | "reconnect", message} | {code: "rate_limited", retry_after}
             | {code: "unavailable", message}  — a 200: the picker says it and takes a typed value.
       q ≤ 100 chars (filtered on the platform's side, or here for a whole list); parent: the
       rows' owner (a team for its states, a Slack workspace or Discord server); ids: up to 50
       stored values to resolve instead of listing; limit 1–100 (50).
       Cached per owner for 30 s; a rate limit holds the source off for the owner until its retry
       time (the cached page is still served with the problem). 400 a bad query or a kind that
       needs `parent`; 404 an unknown source or kind.
         code:   repos (the owner's; id = name, key = owner/name), agents (its agent tokens' names;
                 key = agent:<name>). Read from control.db, never cached.
         linear: teams, states (parent: team id or key; none: every team's, grouped), users,
                 labels (parent: the team's and the workspace's; groups aren't rows), projects,
                 cycles (parent required; not past), issues (q: a title, or an identifier ENG-12;
                 ids: ids or identifiers)
         slack:  through the install's sealed bot token. parent: a workspace's team id or install
                 id (one the owner installed, else 404); none: the owner's only workspace, or every
                 workspace's rows grouped by its name. Slack can't search, so a workspace's whole
                 list (≤ 2000 rows, 200 a call with Slack's cursor) is read once per 30 s and
                 searched, paged (cursor: an offset) and resolved here. A row's key is its name or
                 handle (`#general`, `@ada` resolve).
                 workspaces (the owner's installs: id the team id, key the install id),
                 channels (public, and private ones the bot is in; not archived; hint the member
                 count or "not a member"; icon channel/private), users (hint @handle, avatar
                 image_48; bots and deactivated people only resolve stored ids), usergroups (hint
                 @handle), targets (channels then people, grouped "Channels"/"People": a field
                 that takes either). A grant without channels:read, groups:read, users:read or
                 usergroups:read (installed before roll asked for them) is `reconnect`.
         discord: as roll's bot, only in servers the owner installed it in. parent: a guild id or
                 install id (else 404); none: the owner's only server, or every server's rows
                 grouped by its name. guilds (the owner's installs), channels (text, announcement,
                 forum; group: the category; read whole and searched here), roles (colour from
                 the role's; @everyone isn't one; a bot's own role only resolves), members (q: a
                 username or nickname prefix, searched at Discord; none: by user id, cursor the
                 last id; ids looked up one by one; bots left out; avatar from Discord's CDN;
                 needs the Server Members Intent, else `unavailable`).
         github: only the owner's GitHub-connected repos, with their installation's token (an
                 installation spans tenants). parent: a repo as the GitHub steps take it (app,
                 acme/app) or its GitHub name; another owner's or an unknown repo is a 404; none:
                 the first page of each connected repo (up to 5), grouped by repo. The cursor is
                 GitHub's page number; q and ids read up to 5 pages of 100 and keep what matches.
                 repos (roll's name, GitHub's as hint; no GitHub call), branches, labels (#colour,
                 description as hint), users (assignees), reviewers (People: collaborators, then
                 Teams), teams (org/slug; a user's repo has none), milestones (id: number),
                 workflows (id: the file name, key: GitHub's id), environments, issues (open
                 issues and pull requests; q or ids "#12" look the number up). No App or no
                 connected repo: not_connected; 401/403: reconnect, naming the permission;
                 403/429 with x-ratelimit-remaining 0 or retry-after: rate_limited (never waited out).
POST   /v1/code/agents/{owner}/lookup/{source}/{kind} {name, parent?, color?} → Item
       Make one where roll can (linear/labels: a team's when parent names one, else the workspace's;
       github/labels: on parent, or the owner's only connected repo; 409 GitHub has it already).
       The owner's cached pages of the source are dropped (connecting, updating or removing a
       Slack or Discord install drops that platform's too). 400 no name (≤ 80 chars); 422 not
       connected or a kind roll doesn't make (nothing of Slack's or Discord's).
```

## Chat ops

Slack, Discord and GitHub for the agents (docs/code/chatops.md). The owner's integrations are under
`/v1/code/agents/{owner}`, routed like the rest of it; the owner manages them and its agent tokens
get 403.

```
GET    /v1/code/agents/{owner}/integrations → {
         slack:   {configured, installs: [Install]},
         discord: {configured, installs: [Install]},
         github:  {configured, app_slug, install_url, repos: [{repo, github, url, connected, mirror}]},
         sealing: bool}                                 # ROLL_SECRET_KEY set (Slack needs it)
       Install = {id, team_id, team_name, bot_user_id, installer, members: [user id], anyone, created_at}
POST   /v1/code/agents/{owner}/integrations/{slack|discord}/install → {url}
       The platform's install URL with a one-time state (10 minutes). 422 when the platform (or, for
       Slack, ROLL_SECRET_KEY) isn't configured; 404 an unknown platform.
PATCH  /v1/code/agents/{owner}/integrations/{platform}/{id}  {members?: [user id], anyone?} → Install
       Who may drive roll from it besides the installer. 400 more than 200 ids or one that isn't
       letters and digits.
DELETE /v1/code/agents/{owner}/integrations/{platform}/{id} → 204
```

The platforms' endpoints, which any node answers (`cluster::classify`: global). Each one is 404 while
its platform isn't configured, and 401 on a missing, wrong or stale signature (more than five
minutes off).

```
GET  /v1/code/chat/slack/oauth?code&state      → 303 to {web}/dashboard/agents/settings/owner?owner=…&integration=slack&connected=<team>
                                                  (or &error=expired | <why>, e.g. the workspace belongs to another owner)
GET  /v1/code/chat/discord/oauth?code&state     → the same for Discord (the guild from the token exchange, not the query)
POST /v1/code/chat/slack/events                 Events API: {challenge} for url_verification; else 200, recorded once per event_id
POST /v1/code/chat/slack/commands               /roll: 200 {response_type: "ephemeral", text}
POST /v1/code/chat/slack/interactions           buttons, selects, modals: 200 (empty)
POST /v1/code/chat/discord/interactions         200 with the interaction's answer: {type: 1} a ping, 4 an ephemeral
                                                line, 6 a deferred update, 9 a modal
```

A person's chat identities (docs/code/chatops.md, "Other products' cards"): a chat user of an
install linked to their roll account, so a button they press on another product's card acts as
them. Their session only: 403 for a token (a person's own included) and for nobody.

```
GET    /v1/code/chat/link-codes/{code}   → {platform, team, user, user_name, linked}: what the link roll gave a member
                                           in chat would tie to the account (shown before they confirm); `linked`:
                                           another chat user there the account has already (null: none); 404 once
                                           used, or after 15 minutes
POST   /v1/code/chat/links {code}        → 201 ChatLink {id, platform, team, user, linked_at}: that chat user is the
                                           signed-in person from now on (whoever it was before isn't); the code works
                                           once. A standing credential, so as a token's: 403 {code: "reauth_required"}
                                           unless the session proved who it is in the last two hours (the code still
                                           works after); 409 while the account has another chat user in that install
                                           (unlink it first); the account is mailed, and the link audited
GET    /v1/code/chat/links               → ChatLink[]: the person's own
DELETE /v1/code/chat/links/{id}          → 204: presses from that chat user do nothing again; 404 for another's
```

## MCP

`/v1/code/mcp` is an MCP server (Streamable HTTP, JSON-RPC 2.0) whose tools call this API on the
caller's behalf. Responses are plain JSON, or server-sent events when the request's `Accept` is
`text/event-stream` without `application/json`. Tools, sessions and client setup are in
[mcp.md](mcp.md).

```
POST   /v1/code/mcp     JSON-RPC: initialize (→ Mcp-Session-Id header), ping, tools/list, tools/call;
                        400 without a session (or a bad MCP-Protocol-Version), 404 unknown/ended session or
                        another token's session, 401 a revoked or invalid token (the session ends),
                        403 a browser Origin other than the web app's or the API's,
                        413 a request over 16 MiB (without a valid token: 401 over 64 KiB), 408 one that took too
                        long to arrive, 503 with Retry-After while the node has no room for it. A batch has at
                        most 100 messages (400).
                        Accept: text/event-stream only → 200 text/event-stream: one `message` event per
                        response, `:` keep-alive comments every 15 s while a call runs (initialize still
                        answers JSON; notifications alone still 202); 429 when the caller already holds
                        its event streams (see "Stream limits" under Events)
GET    /v1/code/mcp     405 (no server-sent stream)
DELETE /v1/code/mcp     ends the session: 204, then 404
```

## Hosts

Repos connected to GitHub (through roll's App, below), GitLab, Bitbucket, Gitea and Forgejo, Azure
DevOps, or any git remote. docs/code/hosts.md says what connecting does.

```
GET    /v1/code/hosts → {hosts: [{kind, name, available /* this server can connect to it */, connect: "app" | "token" | "remote",
                                  default_base_url: string | null, needs_base_url, needs_workspace,
                                  features: {issues, changes, hooks, statuses, listing}}]}   anyone

# An owner's connections to hosts: who manages the owner (Code::manages: its own token or sign-in,
# or the admin); writes are 401 anonymous and 403 to agent tokens, review apps and other owners;
# reads are 404 to them. Tokens are sealed with ROLL_SECRET_KEY (422 without it) and never answered.
Connection = {id /* hc_… */, kind, base_url, scheme: string | null, username: string | null, workspace: string | null,
              label: string | null, created_by: string | null, created_at,
              account: string | null /* who the token acts as on the host, as its records name them (GitLab's and Gitea's
                                        username, Bitbucket's {uuid}, Azure's unique name); null until the host says */,
              product: "gitea" | "forgejo" | null /* which product a gitea-kind host is (Forgejo answers /api/forgejo/v1/version); null when unknown */,
              account_note: string | null /* why the host can't say who the token is, when it can't: until it can,
                                             comments and verdicts on its repos aren't read (no @roll, no host approvals) */,
              refused_at: number | null /* when the host last refused the token (401: revoked, expired), noticed by a
                                           reconcile or the picker; null again once a call with it works or it's replaced */,
              replaced_at: number | null /* when the token was last replaced in place */,
              repos: string[] /* owner/name connected through it (in lists) */}
GET    /v1/code/owners/{owner}/hosts → {connections: Connection[]}
POST   /v1/code/owners/{owner}/hosts {kind, base_url? /* default the host's public one; required for gitea, and for azure
       (https://dev.azure.com/<organization>) */, token,
       scheme? /* how the host takes the token, its own words: gitlab access | oauth, bitbucket access | api, azure pat | entra */,
       username? /* a bitbucket API token's account email; bitbucket-dc: a personal token's username, for git (roll asks the server when it's left out) */, workspace? /* required for bitbucket */, label?} → 201 Connection
       made only once the host takes the token (one page of the repositories it reaches); 422 the host refused it;
       400 github (roll's App) or git (a plain remote's login goes with the repo), or what the host needs is missing
PUT    /v1/code/owners/{owner}/hosts/{id} {token, username?, scheme? /* left out: the connection's own */} → Connection
       the token replaced in place, so its repos stay connected: kept only once the host takes it and it acts as the account the
       connection was made as, by the host's id for the account (Azure DevOps': the identity's id, not its unique name). A
       connection that knows only its account's name (made before roll kept Azure's id, and refused before a look learned it)
       compares the name, and one that never learned its account compares nothing: then the token must also reach each of its
       repos, as the same repository by the host's id. Then refused_at is null and its repos are woken (a look now; mirrors
       retry within their backoff). 409 another account's token (add it as a new connection and reconnect repos through it:
       PUT …/remote); a new GitLab project or group access token is always another account (a new bot), and its 409 says to
       rotate the connection's token on GitLab instead, which keeps the bot. 422 the host refused it or can't say whose it is,
       404 another owner's
DELETE /v1/code/owners/{owner}/hosts/{id} → 204   the token is forgotten; repos connected through it stay, disconnected
       (remote.connected false, the mirror paused) until connected again (PUT …/remote)
GET    /v1/code/owners/{owner}/hosts/{id}/repos?search=&cursor=&limit= → {repos: [{path, id, description, private, archived,
       default_branch, web_url, can_push: bool | null, connected_repo: "owner/name" | null}], next: string | null}
       the picker: what the connection reaches, a page at a time (limit 1-100, default 30)

POST   /v1/code/repos {owner, name, source: {host: {connection, path}}}        a repo on a connection's host
POST   /v1/code/repos {owner, name, source: {git: {url, username?, token?}}}  any git remote over HTTPS (a token is sealed to the repo)
       → 201 Repo with import.state "importing", once the host showed the repository (and a plain remote its refs) with the
       credentials. The host decides the default branch and, unless `visibility` is given, the privacy. 409 already connected.
       URLs are a tenant's: HTTPS only, never a private address (ROLL_CODE_HOSTS_ALLOW_PRIVATE allows both, local development only);
       so are the clone URLs a host answers. The duplicate check (409) is among the owner's own repos: two owners may each connect
       the same repository with credentials of their own.
PUT    /v1/code/repos/{owner}/{repo}/remote {connection?} | {username?, token?} → Repo   connect a repo to its host again: through
       another of the owner's connections to the same host (a rotated token, another account), the one it has ({}: after the host
       gave access back), or, for a plain remote, with a new login. The host must show the repository (by its id) first; then the
       mirror, the hook and the reconcile start again. Who manages the owner; 400 GitHub's App repos or a connection to another
       host, 404 another owner's connection, 422 the host refused
POST   /v1/code/repos/{owner}/{repo}/import → Repo   import a connected repo's history again after `import.state` "error" (GitHub's
       App or another host): it goes on from what the last attempt stored, `import.state` "importing" at once. Who manages the
       repo; 200 with nothing started while one is importing, 400 a repo not imported from a host, 409 one that's disconnected
       or whose import is done
POST   /v1/code/hosts/hooks/{repo id}   a host's webhook for one connected repo, verified with that repo's secret (every header
       goes to the host's check: Azure DevOps signs with HTTP Basic); 401 when it doesn't verify, or the repo has no hook;
       413 and 503 as for GitHub's deliveries;
       200 once handled or already recorded by the host's delivery id (a delivery about another repository is ignored);
       202 when it's recorded and handled after the answer (one that comes during the repo's import waits for it). What's
       recorded keeps only the headers the host's parsing reads, never its secret; one given up on is kept 7 days
```

A change from a host's merge request has `origin: {host, number, url, author?}` (and, as before, the
number and URL in `github_pr` and `github_url`, whatever the host); a work item from a host's issue
has `origin` and the `source` `<host>#<number>`. A change made from a merge request has the
opener's name as its `author` too; `origin.author` is what says it's an account on the host.

## GitHub

```
GET  /v1/code/github → {configured, app_slug: string | null, install_url: string | null,
       user_auth: boolean /* the App's client id and secret are set (ROLL_GITHUB_CLIENT_ID, ROLL_GITHUB_CLIENT_SECRET) */}
GET  /v1/code/github/installations → [{id, account, account_type: "User" | "Organization",
       repos: [{owner, name, full_name, private, default_branch, connected_repo: "owner/name" | null}]}]
POST /v1/code/github/webhook          X-Hub-Signature-256 verified; 401 on a bad signature, 202 when processing outlives GitHub's timeout,
                                 413 over 25 MiB, 503 (`Retry-After`) when it doesn't arrive, or finds no room, within 15 s
GET  /v1/code/github/setup?installation_id&setup_action&state   no caller: the App's setup URL (GitHub's redirect after an install, or an
                                 update with "Redirect on update"). 302 to {web}{return_to} of the trip it ends (POST …/me/install or the
                                 callback's): the one its state names, with this browser's cookie, else this browser's newest (an
                                 installation's own settings page drops the state); single-use. github=installed, or github=requested
                                 (setup_action=request: an organisation's owners approve it). No trip: {web}/dashboard/code?github=installed.
                                 A bind trip (below) back with installation_id goes on to GitHub's authorize page (302, a new state for
                                 the same browser's trip, now naming the installation), whose callback binds it. Nothing is kept here.

# An owner's one GitHub connection: installations of roll's App bound to a roll owner (a person's own
# or an org; github/bindings.rs). Once bound, everything in that owner uses the installation's own
# token: its members list and import, its bots (docs/code/bots.md §4.6), mirrors, sync, webhooks and
# checks. Nobody connects GitHub as themselves. An installation binds to at most one owner.
# Its reach is the owner's (decided, review 17): everyone who can write here can list and import any
# repository the installation reaches, private ones included, even one they can't read on GitHub.
# The connect card and the connection's row say so, and suggest "Only selected repositories" in the
# installation's settings on GitHub to keep it to the repositories meant for roll.
# Reads: anyone in the owner (Code::repo_permission: its members, its managers, the operator), 404
# to anyone else, 401 anonymous. Writes: who manages the owner (Code::manages), 403 otherwise.
GitHubConnection = {installation_id, account /* the GitHub user or organisation */, account_type: "User" | "Organization" | null,
                    repositories: number | null /* what it reaches now; null when GitHub didn't say */, suspended: boolean,
                    manage_url: string /* GitHub's page for the installation */, bound_by: string /* a person's name, "admin" or "migration" */, bound_at}
GET    /v1/code/owners/{owner}/github → {configured /* roll's App */, connect /* people can connect it from roll (the App's client id
                                 and secret, and ROLL_SECRET_KEY) */, can_manage, can_import /* write on the owner's repos, not an agent's token */,
                                 connections: GitHubConnection[], pending: [{installation_id, account, account_type}] /* the caller's own
                                 verified picks (a manager), 10 minutes */, waiting: [{bot, bot_owner, since}] /* bots waiting for the owner's
                                 admins to install roll's App: the owner's one ask */, install_url: string | null}
GET    /v1/code/owners/{owner}/github/repos?q= → {installations: [{id, account, account_type}], repos: [{owner, name, full_name, private,
                                 default_branch, pushed_at: number | null, installation_id, can_import, connected_repo: "owner/name" | null
                                 /* only when the caller reads it */}], install_url, truncated /* over 1,000 rows */}
                                 GitHub's /installation/repositories with each bound installation's own token, newest push first, q a
                                 case-insensitive substring of full_name. Only the owner's own bindings are read: never another owner's
                                 installations. A suspended or uninstalled one is left out; 503 GitHub's rate limit or GitHub down.
POST   /v1/code/owners/{owner}/github/connect {return_to, installation_id?} → {url}   /* GitHub's authorize URL; the roll_github_oauth cookie
                                 as for …/me/authorize */ who manages the owner; 404 without the App's client id and secret or ROLL_SECRET_KEY
                                 (then the operator binds with …/bind). The callback uses the person's user token once, never keeps it, and
                                 revokes it at GitHub; it binds an installation that's in their /user/installations, not suspended, and theirs:
                                 a User account's whose id is theirs, or an Organization they're an active admin of
                                 (/user/memberships/orgs/{org} role admin). Then 302 to return_to with github=connected (bound, or already
                                 bound here), github=pick (several: they're `pending`, bind one), or github=error&reason=not_admin |
                                 bound_elsewhere (bound to another owner they don't manage) | not_installed (the installation named isn't
                                 theirs) | github | state. Installed nowhere they administer (none named): on to GitHub's install page, then
                                 back through the setup URL and authorize again with the new installation.
POST   /v1/code/owners/{owner}/github/bind {installation_id} → the owner's GET answer   the operator binds any installation
                                 of the App (404 one GitHub doesn't know, 409 `suspended` one suspended there) and may move one; a manager binds one of their own `pending` (403
                                 `not_verified` otherwise). 409 `bound_elsewhere`: bound to another owner, unless the caller manages that one
                                 too (it moves). Audited in the owner's audit log (`github.bound`, `github.moved_away`).
DELETE /v1/code/owners/{owner}/github/{installation_id} → 204   the binding goes (audited `github.unbound`), for good (nothing binds
                                 it again on its own); repos connected through it stay connected, and it no longer lists or imports for the
                                 owner. 404 one not bound to this owner.

# The fallback for installations no owner is bound to: a person's own GitHub authorization, per
# roll owner (an owner with a binding needs none of it; bots never use it). The owner's own sign-in
# or token, or the admin (Code::manages); 401 anonymous, 403 agent tokens, review apps and other owners, 404 no
# such owner, 400 no `owner`. Without the App's client id and secret or ROLL_SECRET_KEY, `me`
# answers {connected: false, enabled: false} and the rest are 404.
GET    /v1/code/github/me?owner= → {connected: false, enabled: boolean}
                                 | {connected: true, enabled: true, login, id, avatar_url: string | null,
                                    expires_at: number | null /* unix s: the refresh token's expiry (it lapses unless used); null: never */}
POST   /v1/code/github/me/authorize {owner, return_to} → {url}   /* GitHub's authorize URL (client_id, state, redirect_uri={api}/v1/code/github/callback) */
                                 also sets the cookie roll_github_oauth (HttpOnly, SameSite=Lax, Secure on https, Path=/v1/code/github, 10 min);
                                 send it with credentials. 400 a return_to that isn't a dashboard path (/…, not //… or /\…)
POST   /v1/code/github/me/install {owner, return_to} → {url}   /* GitHub's install page ({web}/apps/{slug}/installations/new?state=…): install the
                                 App, or change what an installation reaches; back through the setup URL to return_to */
                                 the same cookie and trip as authorize; needs only the App (404 without it), not its client id and secret. Same callers.
GET    /v1/code/github/callback?code=&state=   no caller: GitHub's redirect. The state is single-use, lives 10 minutes and must come with the
                                 cookie of the browser that started it. 302 to {web}{return_to} with github=connected, or
                                 github=error&reason=state (unknown, used, expired or another browser's) | denied | github (the code refused) | sealing;
                                 the cookie cleared. When the App is installed nowhere the person's new token reaches, 302 on to GitHub's install
                                 page instead (a new state for the same trip, the cookie kept), which comes back through the setup URL.
                                 With setup_action (the App's "Request user authorization during installation"): github=installed or requested;
                                 the code is kept only with roll's state, and without one this browser's newest trip only says where to go back to.
                                 Never a token in a URL or a log.
GET    /v1/code/github/me/repos?owner=&q= → {installations: [{id, account, account_type: "User" | "Organization"}],
                                 repos: [{owner, name, full_name, private, default_branch, pushed_at: number | null /* unix s */,
                                          installation_id, can_import /* the person can push to it */, connected_repo: "owner/name" | null}],
                                 install_url, truncated}
                                 GitHub's /user/installations and /user/installations/{id}/repositories with the person's token (the App's
                                 installations the person can reach, and what they can reach in each), newest push first, q a case-insensitive
                                 substring of full_name; at most 10 installations × 3 pages of 100 (else truncated). 409 {error, connected: false,
                                 reconnect: false} not connected; 409 {…, reconnect: true} when GitHub refused the token and its refresh: the
                                 stored tokens are gone, connect again. 503 GitHub's rate limit or GitHub down.
DELETE /v1/code/github/me?owner= → 204   forgets the tokens at once and revokes them at GitHub (best effort, in the background)
```

Importing: `POST /v1/code/repos` with `source: {github: {installation_id, owner, repo}}`.
- An installation bound to `owner`: anyone with write on the owner's repos (not an agent's or a
  bot's own token: a bot asks its person, docs/code/bots.md §4.6). The installation's token decides
  what's there: a repository it doesn't reach is 404. GitHub's privacy is kept unless `visibility`
  says otherwise.
- An installation bound to another owner: 403, whoever asks (the operator excepted).
- One bound to nobody: the operator's token, or the fallback below.

The fallback, from someone who manages `owner` (not an agent's token) for an unbound installation,
checks,
with the owner's stored token, that GitHub shows them the repository with push access (`GET
/repos/{o}/{r}`) and that `installation_id` is one of their `/user/installations`, live and on the
repository's own account (by GitHub's ids: an installation they reach on another account, say an
organisation they're an outside collaborator of, isn't how that repository comes in); otherwise 403
saying to connect GitHub. A 401 at GitHub renews the token once with its refresh token (one renewal
at a time per node; a refresh token works once), and a second one forgets it (409 as above). The
rest is the admin's import: the answer is 201 once GitHub confirmed the repository (a few calls to
GitHub, each up to 30 s), with `import.state: "importing"`; the history, open issues and pull
requests come in the background on the repo's owner node, so poll `GET /v1/code/repos/{owner}/{repo}`
until `import.state` is `done` (seconds for a small repo, minutes for a large history).

Tokens are sealed with `ROLL_SECRET_KEY` to the owner (`github_people` in control.db), looked up on
every request and never cached, logged or answered. None of these routes names a repo, so any node
answers them in a cluster. The dashboard must be same-site with the API (`roll.sh` and
`api.roll.sh`; `localhost` on any port) for the browser to keep the `SameSite=Lax` cookie from the
authorize answer.

`Repo.github` also has `remote_head` (GitHub's default branch as last seen), `connected` (it's
`false` once the App loses access) and `private` (whether the GitHub repository is private, as
connecting and each delivery about it last said; absent on links from before it was kept). With `ROLL_CODE_TOKEN` set, listing every
installation (`GET /v1/code/github/installations`) needs the admin token: installations span
tenants. An owner's own are its bindings (above).

Bindings are kept in control.db (`github_bindings`: installation_id → owner_id, account, bound_by,
bound_at). An `installation` webhook with `deleted` drops the binding. When an installation is
bound, the owner's repos of its account that lost their installation (uninstalled, then installed
again under a new id) are connected through that one only. Once (the first start with bindings,
marked in `github_marks`, so an unbind after it stays), an installation that is provably a person's
own is bound to their personal owner (`bound_by: "migration"`): every connected repo of it is in
that owner, and GitHub's id for each repo's owner is the person's GitHub id (their own
authorization's, `github_people`), so it's on their user account. Nothing else is bound by it: an
organisation's installation, one someone imported a repo through as an outside collaborator, one
the operator imported for an owner, and one shared by owners stay unbound until one of the owner's
admins connects it (`…/github/connect`, which checks they administer it). Their repos' mirrors go
on through each repo's own installation meanwhile.

## CORS

The browser calls `/v1/code/*` directly: reads, SSE and raw blob links. rolld answers CORS for
every API at once: the dashboard's origins (`ROLL_DASHBOARD_ORIGIN`, by default any localhost
port on loopback), any requested header (`Authorization`, `Content-Type`), every response header
exposed (`x-roll-changeset`).

## Auth

- The local daemon is open, like the rest of the local API, unless `ROLL_CODE_TOKEN` or
  `ROLL_ADMIN_TOKEN` (rolld's operator token) is set. Both are admin tokens and work side by side;
  `GET /v1/code` says `auth.operator` for the operator's.
- Owner tokens are created with `POST /v1/code/owners/{owner}/tokens {name}` →
  `{token /* rlc_…, shown once */, id /* tok_… */, prefix /* the token's first 8 characters */, name, owner, created_at}`
  (the owner or admin; 401 anonymous, 403 another owner).
  They're sent as `Authorization: Bearer`, or as the git password.
- `GET /v1/code/owners/{owner}/tokens` → `[{id, name, created_at, last_used_at: number | null, prefix: string | null}]`,
  newest first, never the tokens (the owner's own token or admin; anyone else 404). `last_used_at`
  is updated at most once a minute. Tokens from before ids existed get `tok_<hash prefix>` and a
  null `prefix`.
- `DELETE /v1/code/owners/{owner}/tokens/{id}` → 204 (the owner or admin; 401 anonymous, 403
  another owner, 404 unknown here). A revoked token stops working at once: the API, git and MCP
  look the token up on every request, and its MCP sessions end with 401. (With no
  `ROLL_CODE_TOKEN` the daemon is open, and every caller is admin, revoked token or not.)
- **Agent tokens:** a token named `agent:<name>` is that agent, and the agent is a bot (Bots):
  making one names a bot of the owner's (400 `no_bot` otherwise), its rights are the bot's
  (the least of the bot's access and its asker's), and a deleted bot's token answers 401
  `bot_deleted`.
  - It works code: reads, writes, changes, landing, work items, statuses, and reviews as
    `{kind: "agent", name}`.
  - It can't manage its owner. That means tokens (create, list, revoke), the owner profile,
    review apps, billing, usage, the review provider, webhooks, repo settings (rename,
    visibility, land policy, delete), review rules, reviewer settings, queue pause/resume and
    `approve-run`. Those answer 403, and the owner-only reads (tokens, billing, usage,
    provider) answer 404.
  - It can't review as anyone else: `X-Roll-Agent` with another name answers 403.
  - Give each agent its own `agent:` token. An unbound owner token is the owner and may name the
    agent it runs with `X-Roll-Agent`.
- Anonymous requests can read public repos.
- Review app tokens (`rla_…`) are always the app, even on an open daemon: they read the repos the
  app is installed on (private ones too) and review their changes, nothing else.
- Agent machine grants (`rlg_…`, minted by the relay inside a command; see Agents) are always
  scoped too: git for one repo, as `agent:<machine name>`, pushing at most one ref (the thread's
  branch: never the default branch, a tag or a delete). The only API routes that accept
  these grants are that repo's `GET /clone-snapshot` and the pack and index GETs it returns.
- When `auth.required` is true, the dashboard shows a sign-in button. It keeps the token in
  localStorage, sends it as `Bearer`, and opens the prompt on any 401. The event stream uses
  `fetch`, not `EventSource`, so it can send the header too.
