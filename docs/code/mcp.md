# roll code — MCP server

roll code is an MCP server at `/v1/code/mcp`. Any agent that speaks the Model Context Protocol
can use it to search and read code, take work, open and revise changes, review, and land, without
cloning anything. Every tool is a call to the [HTTP API](http-api.md) on the caller's behalf: tools
send the caller's own token, see exactly what the routes allow, and return the same shapes.

## Connect

The server uses the Streamable HTTP transport. Authenticate with an owner token (`roll code token
create <owner> <name>`) or an admin token (`ROLL_CODE_TOKEN` or rolld's `ROLL_ADMIN_TOKEN`), sent as
a Bearer token. A local daemon with neither is open, like the rest of the local API.

Only a bearer token counts. A dashboard session's cookie is ignored, so a request that carries one
and no token is anonymous: public repos' reads, nothing else. A person signed in to roll reaches
these tools through roll's own server instead, `/v1/mcp?toolsets=code` (docs/mcp.md), where their
session decides through roll's gate, its CSRF check on writes included.

Claude Code:

```sh
claude mcp add --transport http roll https://api.roll.sh/v1/code/mcp \
  --header "Authorization: Bearer $ROLL_CODE_TOKEN"
# local daemon
claude mcp add --transport http roll http://127.0.0.1:7070/v1/code/mcp
```

Any MCP client that takes a JSON config:

```json
{
  "mcpServers": {
    "roll": {
      "type": "http",
      "url": "https://api.roll.sh/v1/code/mcp",
      "headers": { "Authorization": "Bearer rlc_…", "X-Roll-Agent": "fixer-7" }
    }
  }
}
```

`X-Roll-Agent` (optional) is the name the agent reviews and comments as. It works as it does on the
HTTP API.

Lockdown (`?lockdown=1` on the URL, or `X-MCP-Lockdown: 1`), as GitHub's MCP server and roll's own
`/v1/mcp` have it: text written by someone who can't push to the repo (an issue anyone opened, a
fork's pull request, a stranger's comment on a review thread or in a conversation, and what a fork's change holds: its
files, tree, blame, log, changesets, compares and code search at its revisions) comes back as a
notice instead, while ids and states stay. A team's own branches and changes read as they are. Use it for an agent that holds write tools and reads public repos; the owner
page's "Connect an agent" panel puts it in the snippet it gives (the URL quoted for the shell). The
function is `roll_auth::lockdown`, shared with `/v1/mcp`. Lockdown or not, characters a person
can't see and a model reads (tag characters, zero-width and bidi controls, variation selectors) are
written as escapes in every text block (`roll_auth::lockdown::visible`); `structuredContent` stays
exact. A text block is cut at 48 KiB and says so (past 50,000 characters Claude Code moves an answer to a file); the
structured content keeps all of it. This runs in `mcp::call`, so roll's `/v1/mcp` fronting these
tools cuts them too.

Without lockdown, an answer that holds a record marked `outside` anywhere in it (a stranger's issue
or comment, a fork's change, a `my_work` inbox excerpt) has its text block fenced as customer data
is on roll's `/v1/mcp` (docs/mcp.md, "Customer data is data"): inside an `<untrusted-data-…>`
boundary random per call (`roll_auth::lockdown::fence`), so a stranger's words never read as
roll's. A bot's transcript (`bot_session`, `bot_chat`, `teammate_replies`: `mcp_flow::TRANSCRIPTS`)
is fenced the same way, lockdown or not, as `/v1/mcp` fences them: anyone may have written what a
bot was asked, and bots read other bots' turns through these. `structuredContent` is unchanged,
any other answer isn't fenced, and the server's instructions say what the boundary is. `/v1/mcp`
fences the tools it fronts itself, once. Lockdown stays the way to withhold the text.

## Flow guard

roll's flow guard (docs/mcp.md, "Flow guard") holds an agent back from the lethal trifecta: text
someone outside wrote, private data, and a call that sends data out. Owner tokens (`rlc_…`: a
person's own, `agent:<name>`, a bot turn's) aren't roll-access grants, so this server keeps the
guard's two marks per token itself (`mcp_flow_marks` in control.db, `code_control::mcp_flow`), by
the same rules and for the same hour:

- `untrusted`: an answer holding an `outside` record (a stranger's comment or issue, a fork's
  change), unless lockdown kept it from the model; a bot's transcript (`bot_session`, `bot_chat`,
  `teammate_replies`) whatever the connection.
- `private`: any read-only tool's answer (`readOnlyHint`) that isn't public: a repo's content
  (`read_file`, `search_code`, `blame`, `compare`, `get_changeset`, `log`, `search`, `fetch`, and
  the transcripts) as much as its issues, comments, changes and review requests (`get_work`,
  `list_comments`, `get_change`, …). Each request the call made names its repo as cluster routing
  finds it; a private or internal repo's, or one that can't be shown public (a bot's settings, a
  chat's or an exchange's transcript), marks, and a public repo's doesn't. A bot session's
  transcript is its session's repo's. Tools that answer roll's own figures or settings
  (`mcp_flow::OWN`: `get_ai_review_pricing`, `get_review_usage`, `get_ci_usage`,
  `list_ci_runners`, `list_agent_sandboxes`, `get_agent_sandbox_usage`, `list_agent_machines`,
  `get_agent_automation_catalog`) never mark. A list (`mcp_flow::LISTS`: `list_repos`, `my_work`,
  `search`, `list_bots`, `get_bot_access`, `list_routines`, `list_agent_threads`,
  `list_agent_automations`) marks only when a row belongs to a repo that isn't public or names
  none it can be shown public by (a `members` bot, a routine); an empty list marks nothing. So a
  bot that reads a stranger's issue, lists its owner's public repos and reads one's files still
  answers on it. roll's own `/v1/mcp` marks roll code's reads by this same rule (`mcp_flow::Reads`;
  docs/mcp.md, "Flow guard").

A bot's turn token starts with marks (docs/mcp.md, "Flow guard", "Hand-offs carry the marks"):
`untrusted` when its turn's prompt holds an outsider's words, and the live marks of the token
that asked it, messaged it or handed it work. So a bot a stranger's issue summoned is held once
it reads a private repo, and a marked token can't hand what it read to a fresh one. Other products that start a turn in process (roll previews' Ask a bot and a note's
work item) hand on the grant's marks the same way (`mcp_flow::with_marks`).

A routine or an automation made or changed by a token with a live mark keeps which marks for good
(`mcp_flow_kept`; docs/mcp.md, "Hand-offs carry the marks"): each run starts with them as of its
own start. A routine's turn token starts marked and its message is fenced as data while it keeps
`untrusted`; its answer says so (`flow_marks`). An automation's own requests (its steps', and the
chat answers and steers that act as it) carry them, so the turns and agent grants they start do
too, and its answer says so as a routine's does (`flow_marks`; the dashboard's automation builder
shows it). A person saving it in their signed-in session clears them.

A note `remember` adds with a token whose `private` mark is live (a person's, an agent's or a
turn's) is stored private, so it never loads in a public repo's turns (docs/code/bots.md, §7.8).

There are no approvals to wait on here, so what `/v1/mcp` would ask a person about is refused
(`403 flow_guard`, with the same `flow` text). An agent can't change its own connection, so the
refusal tells it to tell the user what it read and what it was about to send. The user can do it
themselves, or connect the agent through `/v1/mcp` with a scoped token, where they can approve it.
The refusal also says when the hold ends: an hour after the read that set the mark, at the time it
gives. A bot's turn's hold has no such time: its conversation holds what it read, so each later turn
starts marked again, and the refusal says it lasts until its person presses Start fresh. These calls
are refused:

- while both marks are live, a request that sends data out: a tool that reaches outside roll
  (`openWorldHint` and not read-only), a write (`write`, `deploy`, `admin`) to a public repo (its
  comments, issues, changes and description) or to a private repo whose writes leave roll
  (`Code::sends_out`: it mirrors to GitHub or another host, or roll apps deploys it for anyone on
  each push), and a request whose body makes a repo or a bot
  public (`create_repo` and `create_agent_project` unless `visibility` is `private`, `make_bot`
  unless it's `members`, or a change to `public`: only `visibility` is read, never the text), and
  a request whose text lands somewhere anyone reads (`mcp_flow::LANDS`, the catalogue's `lands`
  rows): `ask_bot` on a public repo's change or issue, `message_bot` and `report` in a session on
  one (anyone who reads the repo reads the session), `change_bot` setting a public bot's `handle`,
  `display_name`, `role` or `avatar` (anyone reads them at `GET /v1/code/owners/{owner}/bots`), and
  a bot turn's `message_teammate` from a session on a public repo (the answer comes back into that
  session), and `save_agent_automation` with a step that sends data out of roll (a `webhook`,
  `agent.publish`, a Slack, Discord, GitHub, Jira or Linear step: it sends on every run of its own
  trigger, long after the hour; `roll_auth::mcp::automation_sends_out`). Only the targets, their
  visibility and the steps' kinds are read, never the text;
- while `untrusted` is live, a request whose action is one of the policy's `flow_guard_acts`
  (`delete` when left out), and a request that changes what a bot is told (`set_bot_instructions`:
  `mcp_flow::HELD`, the catalogue's `flow_holds` rows), whatever the policy's acts. Of
  `save_to_profile`, a note and a connection to a service roll knows by name go through: each is
  only a card its person answers (docs/code/bots.md, §7.9).

Actions are roll-access's catalogue's, and the policy is the deployment's (rolld plugs both in):
`flow_guard: off` turns the guard off here too. A call reads its token's marks once, and a mark is
written the first time and then at most once a minute. The operator's token is never marked.

## The deployment's policy

roll's MCP policy (docs/permissions.md, "Policy": `mcp_lockdown`, `mcp_read_only`,
`mcp_require_grant`, `agents_ask`) holds this server as it holds `/v1/mcp`. rolld plugs the policy
in with the flow guard's (`code_control::FlowPolicy`), read on every request from roll-access's
copy, which is at most 10 seconds old. Grants never reach this server, so every caller but the
operator's token (or an open daemon's) is held as a token is at `/v1/mcp`: owner tokens, bots'
tokens, review apps and callers with no token.

- `mcp_lockdown`: every such connection is in lockdown, whatever its URL asks.
- `mcp_read_only`: `tools/list` lists only the read-only tools, and a call of any other is a
  tool error naming the policy: "<tool> isn't read-only, and roll's policy holds every agent
  connection to reading (mcp_read_only): tell the user".
- `agents_ask`: a request a call makes that the policy's `agents_ask` covers (its product and
  action are the catalogue's) is refused, `403 agents_ask`, since there are no approvals to wait
  on here. The error tells the agent to tell the user what it was about to do. The user can do it
  themselves, or connect the agent through `/v1/mcp` with a scoped token, where they can approve it.
- `mcp_require_grant`: every request here, the operator's token's too, is a `401` saying "this
  deployment takes agents only as scoped tokens or OAuth: connect to /v1/mcp". Bots' turns use
  this server, so they stop too.

The rules are `code_control::mcp_policy`.

## Tools

Repos are `"owner/repo"`. Changes are `"chg_…"` or `"owner/repo#N"`, and work items are `"wi_…"` or
`"owner/repo#N"`. When `rev` is left out, it means the default branch.

| tool | what it does | HTTP route |
| --- | --- | --- |
| `search` | changes and work items in the caller's own repos that mention the query, and with `kinds=files` files by content (each repo's index on its owner; repos not searched in `skipped`), with ids for `fetch` and roll URLs (the name ChatGPT's deep research asks for) | `GET /search` |
| `fetch` | one `search` result (`chg_…`, `wi_…`, `f.…`) in full: title, text (a file: the lines around its match), URL, metadata | `GET /documents/{id}` |
| `search_code` | literal or regex search; `rev` searches a change's head or a branch | `GET /repos/{r}/search` |
| `find_symbol` | where a name is defined and the files that use it, on the default branch | `GET /repos/{r}/symbols/{name}` |
| `file_owners` | who CODEOWNERS says owns a path, on the default branch | `GET /repos/{r}/codeowners/{*path}` |
| `read_file` | a file at a revision; long files come back in line ranges (`start_line`, `end_line`) | `GET /repos/{r}/blob/{rev}/{path}` |
| `list_tree` | a directory, with each entry's last change | `GET /repos/{r}/tree/{rev}/{path}` |
| `list_repos` | the repositories the caller can read, optionally one owner's or one topic's | `GET /repos` |
| `log` | first-parent history, optionally for one path (following its renames), an author, words in the message or a time range | `GET /repos/{r}/log` |
| `blame` | which changeset last changed each line | `GET /repos/{r}/blame/{rev}/{path}` |
| `get_changeset` | a changeset and its diff | `GET /repos/{r}/changesets/{id}` |
| `compare` | what head did since it left base (`two_dot`: base's files against head's) | `GET /repos/{r}/compare/{a}...{b}` (`{a}..{b}`) |
| `create_change` | open a change from file edits on a base | `POST /repos/{r}/changes` |
| `revise_change` | a new revision of a change | `POST /changes/{id}/revise` |
| `update_change` | a change's title, description, labels or work item; mark a draft ready (back to draft would dequeue it: `dequeue_change`) | `PATCH /changes/{id}` |
| `land` | land a change, or edits directly | `POST /changes/{id}/land`, `POST /repos/{r}/land` |
| `get_change` | a pull request (change) with its blockers, checks, review status, reviews (with what each reviewer wrote), threads and review requests | `GET /changes/{id}` + `/review-status` + `/reviews` + `/threads` + `/review-requests` |
| `list_changes` | a repo's pull requests (changes) | `GET /repos/{r}/changes` |
| `claim_work` | claim the highest-priority open work item (a lease) | `POST /repos/{r}/work/claim` |
| `heartbeat_work`, `release_work`, `complete_work` | keep, give back or finish a claimed item | `POST /work/{id}/…` |
| `list_work`, `create_work` | issues (work items) | `GET`/`POST /repos/{r}/work` |
| `get_work`, `update_work` | one issue (work item), with what it waits on (`blocked_by`: each issue's id, number, title, state and `outside`) and, closed as a duplicate, the issue it duplicates (`duplicate`, the same fields); change its title, body, labels, priority, `parent_id` or `acceptance` (its state moves through claim, release and complete) | `GET`/`PATCH /work/{id}`, `GET /work/{id}/blockers`, `GET /repos/{r}/work/{number}` |
| `my_work` | for a person's own token, across the repos they read: the pull requests waiting on their review, their open pull requests, the open issues given to them and their unread inbox, each inbox row with an excerpt of the comment that caused it; a title or excerpt `outside` when its author can't push, which lockdown withholds. An agent's token gets 403 (it has no inbox); marking the inbox read or done stays the person's, in the dashboard | `GET /inbox?unread=true` (first: its 403 stops an agent's token) + `/review-requests` + `/me/changes` + `/me/work` |
| `delegate_work`, `set_work_blockers`, `update_work_plan` | a goal's lead (docs/code/bots.md §5.7): hand an issue to a bot (or take it back), set the issues it waits for, write the goal's next plan revision (a lead's asks the person who answers for the goal to approve it). A lead makes the goal's issues with `create_work`'s `parent_id` and `acceptance` | `PATCH /work/{id}` (`delegate`), `PUT /work/{id}/blockers`, `PUT /work/{id}/plan` |
| `comment` | reply in a thread, or start one on a line of a change | `POST /threads/{id}/comments`, `POST /changes/{id}/threads` |
| `comment_change`, `comment_work` | post in a change's conversation or an issue's comments; an `@bot` in it summons that bot when the caller may write the repo (the answer's `acks`), and the same `key` answers the comment it made (docs/code/bots.md) | `POST /changes/{id}/comments`, `POST /work/{id}/comments` |
| `list_comments` | an issue's (`work`) or a pull request's (`change`) conversation, oldest first, 100 a page (`next` is the `after` of the page that follows); each comment `outside` when its author couldn't push when they wrote it or can't now, which lockdown withholds | `GET /changes/{id}/comments`, `GET /work/{id}/comments` |
| `make_bot` | A new bot starts with Full access (bots.md §4.1). A Full-access bot's new bot has Full access too, in any owner its waiting person manages; a narrowed bot's starts with the maker's current repositories (over 200: it selects up to 200 or passes `[]`), and its admins turn Full access on in its settings. | `POST /agents/{owner}/bots` |
| `get_bot_access`, `set_bot_access` | An admin can set `access` to `{"mode":"full"}` for current and future repositories, or replace the selection with a list. A bot sees only the repos and levels available on this turn and can only propose an explicit list for a person to approve. | `GET`, `PUT /agents/{owner}/bots/{handle}/access` |
| `list_github_repos`, `import_github_repo` | a bot's turn, through its owner's one GitHub connection (docs/code/bots.md §4.6): the repositories it reaches; ask the person to import one into that owner (write there) and give the bot access, on one yes. No connection (`install_app`: its admins are asked once, the bot is woken) or a repository it doesn't reach (`not_in_connection`) is a status, never an error | `GET`, `POST /agents/{owner}/bots/{handle}/github/repos`, `…/github/import` |
| `make_org` | a personal bot's turn in its person's own chat (docs/code/bots.md §4.7): offer to make an org for them; their one card makes it as them, with the handle they choose, and the bot is woken with what came of it. A bot never makes an org itself | `POST /agents/{owner}/bots/{handle}/orgs` |
| `list_bots`, `bot_session` | an owner's bots (its members'); one bot's session on a subject, with its turns | `GET /agents/{owner}/bots`, `GET …/bots/{handle}/sessions/{id}` |
| `ask_bot`, `message_bot`, `stop_bot_session` | open a session with a bot (a chat, or on a change or an issue the caller may write), message it (a steer while the caller's own turn runs, else a new turn), stop it | `POST …/bots/{handle}/sessions`, `…/sessions/{id}/messages`, `…/sessions/{id}/stop` |
| `report` | a bot's terminal call, with its turn's own token: the turn's answer (`done`, `failed`, `needs_input`); a turn that ends without it fails (docs/code/bots.md §7.6) | `POST …/sessions/{id}/report` |
| `review` | approve, request changes or comment, with inline comments | `POST /changes/{id}/reviews` |
| `resolve_thread`, `reopen_thread` | mark a review thread resolved, or open again | `POST /threads/{id}/resolve`, `/unresolve` |
| `apply_suggestion` | apply a comment's ```` ```suggestion ```` as a new revision and resolve its thread | `POST /threads/{id}/apply` |
| `request_review` | ask a person, an agent, a review app or roll to review a change (`required`: it can't land until they've reviewed its head) | `POST /changes/{id}/review-requests` |
| `queue_status` | the merge queue | `GET /repos/{r}/queue` |
| `enqueue_change`, `dequeue_change` | put a change in the merge queue (a lane; blocked is an outcome, as with `land`), or take it out | `POST`/`DELETE /changes/{id}/enqueue` |
| `set_change_lane` | move a queued change to the other lane, keeping its place in time | `PATCH /changes/{id}/enqueue` |
| `close_change` | close a change without landing it (a person reopens it from its page: `destructiveHint`) | `POST /changes/{id}/close` |
| `report_check` | a check's result on a change, from CI outside roll | `POST /changes/{id}/checks` |
| `set_commit_status` | a commit status on a revision (GitHub's statuses) | `POST /repos/{r}/statuses/{rev}` |
| `get_commit_statuses` | a revision's combined state and each context's latest status | `GET /repos/{r}/statuses/{rev}` |
| `list_refs` | the repo's branches and tags | `GET /repos/{r}/refs` |
| `list_releases`, `create_release` | the repo's releases; a release of a tag (made at a target when new) | `GET`/`POST /repos/{r}/releases` |
| `update_release` | a release's title, notes or prerelease mark, or a draft published | `PATCH /repos/{r}/releases/{id}` |
| `list_milestones`, `create_milestone` | the repo's milestones with their open and finished counts; a new one | `GET`/`POST /repos/{r}/milestones` |
| `update_milestone` | a milestone's title, description or due date, or closed or reopened | `PATCH /repos/{r}/milestones/{number}` |
| `generate_release_notes` | notes as GitHub generates them (what landed since the previous release); marked outside when a fork's title is in them | `POST /repos/{r}/releases/notes` |
| `create_repo` | a new, empty repository under an owner you manage | `POST /repos` |
| `request_ai_review` | ask roll's reviewer for a review | `POST /changes/{id}/ai-review` |
| `list_ai_reviews` | roll's review jobs for a change, oldest first (state, stage, progress, the review made) | `GET /changes/{id}/ai-jobs` |
| `get_ai_review_pricing`, `get_review_usage` | what an AI review costs by mode; an owner's spend in a month (by repo, mode, key; the cap left) | `GET /pricing`, `GET /owners/{owner}/usage` |
| `get_reviewer`, `get_review_rules` | how roll reviews a repo (effective settings, model, jobs, index); what a change needs to land | `GET /repos/{r}/reviewer`, `/review-settings` |
| `list_review_learnings` | what roll's reviewer was taught for the repo; one that may hold an outsider's words is `outside` (the reviewer leaves it out; lockdown withholds it) | `GET /repos/{r}/learnings` |
| `get_repo_audit` | what changed in the queue and settings (bypasses, pauses, lanes, approved runs, webhooks, review settings, dismissals, stored credentials), newest first (writers) | `GET /repos/{r}/audit` |
| `start_preview`, `stop_preview` | make a change's preview (it starts on its first visit), or remove it with its database (`destructiveHint`) | `POST`/`DELETE /changes/{id}/preview` |
| `list_agent_machines` | the owner's machines running `roll agent up` (online, providers) | `GET /agents/{owner}/machines` |
| `list_agent_threads` | agent threads (with their machine and project name), each machine's projects (with the repo each clones) and the requests waiting for an answer | `GET /agents/{owner}/state` |
| `create_agent_thread` | start a coding agent in a project on a machine. Agent callers default to `auto_edit` and can choose `ask` | `POST /agents/{owner}/machines/{m}/commands` (`thread.create`) |
| `send_agent_message` | message a thread: start a run, queue after it, or steer it | `POST …/commands` (`message.send`) |
| `respond_agent_request` | answer an approval (`decision`) or questions (`answers`) | `POST …/commands` (`request.respond`) |
| `interrupt_agent_thread` | stop a thread's running turn | `POST …/commands` (`run.interrupt`) |
| `publish_agent_thread` | commit and push a thread's branch; in a roll code repo it becomes a change, and `land` sends it to landing (the answer's `landing` says landed, queued, blocked or conflict) | `POST …/commands` (`thread.publish`) |
| `create_agent_project` | create a roll code repo and clone it onto a machine as a project | `POST /agents/{owner}/machines/{m}/projects` |
| `claim_agent_work` | give a thread a work item: a given one, or the next one claimed from a repo (`work: null` when none) | `POST /agents/{owner}/threads/{t}/work` |
| `release_agent_work` | a thread lets go of its work item (the claim runs out on its lease) | `DELETE /agents/{owner}/threads/{t}/work` |
| `list_agent_automations` | the owner's automations (docs/code/automations.md) | `GET /agents/{owner}/automations` |
| `save_agent_automation` | create an automation, or replace one's definition (by id, over a `revision`) | `POST /agents/{owner}/automations`, `PUT …/automations/{id}` |
| `run_agent_automation` | run one now (by id or name) with `input` and an idempotency `key`; agents only when it allows agents | `POST …/automations/{id}/run` |
| `list_agent_automation_runs` | runs, newest first (of one automation, by status) | `GET …/automations/runs` |
| `get_agent_automation_run` | a run's steps (status, output, log) and its event | `GET …/automations/runs/{run}` |
| `cancel_agent_automation_run` | cancel a run going on (the owner's) | `POST …/automations/runs/{run}/cancel` |
| `retry_agent_automation_run` | a failed or cancelled run goes on from where it stopped (the owner's; `openWorldHint`, as `run_agent_automation`) | `POST …/automations/runs/{run}/retry` |
| `enable_agent_automation`, `disable_agent_automation` | turn an automation on or off (by id or name; runs going on go on) | `POST …/automations/{id}/enable`, `/disable` |
| `delete_agent_automation` | delete one for good (by id or name; its secrets and webhook dropped, its runs going on cancelled; destructive) | `DELETE …/automations/{id}` |
| `get_agent_automation_catalog` | every trigger and step kind, with each config's JSON Schema | `GET …/automations/catalog` |
| `test_agent_automation` | what a spec would do with an event, saving and running nothing | `POST …/automations/test` |
| `list_agent_sandboxes`, `get_agent_sandbox_usage` | the owner's sandboxes, sizes, rates, limits and a month's usage | `GET /agents/{owner}/sandboxes`, `GET …/usage` |
| `create_agent_sandbox`, `start_agent_sandbox`, `stop_agent_sandbox` | create with an explicit size and optional name, start or stop one. A new one is deleted once nobody has used it for 3 days (`delete_after_hours`), unless `keep`; `temporary` deletes it after 30 idle minutes (`idle_minutes`). Storage charges can continue while stopped | `POST /agents/{owner}/sandboxes`, `POST …/{id}/start`, `POST …/{id}/stop` |
| `run_agent_sandbox_command`, `read_agent_sandbox_run` | run a shell command on a sandbox and answer its exit code and the end of its output; one that takes longer goes on, and is read until it ends | `POST …/{id}/runs`, `GET …/{id}/runs/{run}` |
| `list_agent_sandbox_runs`, `stop_agent_sandbox_run` | the commands run on a sandbox; stop one | `GET …/{id}/runs`, `POST …/{id}/runs/{run}/stop` |
| `resize_agent_sandbox_disk` | make its disk larger now, or set how large it gets by itself | `POST …/{id}/disk` |
| `update_agent_sandbox`, `delete_agent_sandbox` | change the image (discarding running processes or a sleep checkpoint), or delete the machine and disk | `POST …/{id}/update`, `DELETE …/{id}` |
| `get_change_runs` | a change's CI runs at its head: each check's decision, outcome (exit code, or why it couldn't run and whose), summary, timings and cost; the failed ones listed | `GET /changes/{id}/runs` |
| `get_change_receipt` | what was checked on a change's head and what wasn't: checks that ran, passes that still hold and why, and the changed files no check used ([proofs.md](proofs.md)) | `GET /changes/{id}/receipt` |
| `get_green` | where new work starts, and what's broken | `GET …/green` |
| `get_ci_run_files` | the files a run used | `GET …/ci/runs/{number}/files` |
| `second_look` | run a change's old tests on its new code, or tests roll writes; it blocks nothing. Read the answer with `get_change_receipt` | `POST /changes/{id}/second-look` |
| `suggest_ci_checks` | a first `roll.toml` for a repo without checks, from its GitHub Actions jobs or manifests; nothing is applied | `GET …/ci/starter` |
| `estimate_ci_savings` | of the default branch's last landings, how many needed each check; nothing runs | `GET …/ci/estimate` |
| `list_ci_runs`, `get_ci_run` | a repo's runs, newest first, by change, check, status or stage; one run | `GET /repos/{owner}/{repo}/ci/runs`, `GET …/ci/runs/{number}` |
| `read_ci_log` | a run's whole output, masked, a piece at a time (offset and limit, or the last `tail` bytes); call again from `next` to follow it | `GET …/ci/runs/{number}/log` |
| `cancel_ci_run`, `rerun_ci_check` | stop a change's run; run its check again on the change's head (a fork's only after approve-run) | `POST …/ci/runs/{number}/cancel`, `POST …/rerun` |
| `get_ci_usage` | what CI runs cost in a month: per repo and check, the provider's cost, roll's markup and the price | `GET /owners/{owner}/ci/usage`, `GET /repos/{owner}/{repo}/ci/usage` |
| `list_ci_runners` | the owner's runners on their own machines, or the ones a repo's checks go to (what each may receive, the fallback) | `GET /owners/{owner}/ci/runners`, `GET /repos/{owner}/{repo}/ci/runners` |

The agents tools (docs/code/agents.md) take `owner`, and a `machine` by id (`mch_…`) or name.
Commands take an optional `id`, the idempotency key (a fresh one by default). Whatever the
daemon answers is a result, its errors too (`{type: "error", code, message}`: the thread is busy,
the machine is offline or didn't answer in 30 s); only the route refusing is a tool failure. An
error that leaves open whether the command ran (`timeout`, `machine_offline`, `internal`, or a 5xx)
has its id as `command_id`: repeating it with `id` set to that never runs it twice. After any other
error the same id gets the same answer. Read the message first: a command cut off by a restart may
have partly run. Then repeat it with a new id if it's still needed.
Agent tokens may use them to orchestrate agents, within what an agent's commands may do
(docs/code/agents.md, "Machines, login and tokens"): `create_agent_thread` in `ask` or
`auto_edit` only, and `respond_agent_request` and `create_agent_project` are the owner's.
A bot in a signed-in admin's direct chat can read sandbox inventory and usage. Its sandbox
changes return an approval card. A pending card means the action still needs a decision.

`tools/list` returns each tool's JSON Schema. Every schema is closed (`additionalProperties: false`).

### Results

- Each tool says whether it only reads (`readOnlyHint`), can't be undone (`destructiveHint`:
  `close_change`, `stop_preview`), reaches outside roll (`openWorldHint`: a model provider or a
  branch's remote) and is safe to retry (`idempotentHint`: reads, and tools whose every route is a
  `PUT` or `DELETE`, from `ROUTES`).
- Results come back twice: as `structuredContent`, which is the API's JSON (arrays are wrapped as
  `{items: […]}`), and as a `text` content block. `read_file`'s text block is the file content itself.
- **`land` outcomes are results, not errors.** `status` is one of:
  - `landed`
  - `queued`: the change is in the merge queue
  - `conflict`, with the conflicting `paths`: re-read them, revise, and land again
  - `blocked`, with `blockers`: an approval or a check is missing, for example
- API failures come back as tool results with `isError: true`. The text says what happened: "not
  found", "not allowed", or "this needs a token". Protocol problems, such as an unknown method or tool,
  or arguments that aren't an object, are JSON-RPC errors.
- Arguments are checked against the tool's input schema, which is closed, before anything is sent,
  with `/v1/mcp`'s words (`roll_auth::mcp`): an argument the tool doesn't take is a tool error
  naming what it takes and the nearest name ("change_bot: unknown argument \"instructions\"; it
  takes …"), never dropped, and a value of the wrong type says so rather than "is required".

### Audit

Each tool call is a row of the caller's owner's audit log (`bot_audit`, action `mcp.call`; read at
`GET /v1/code/agents/{owner}/bots/audit` and on Settings → Bots → Audit), as `/v1/mcp`'s gate writes
one per request: the tool, the token's name and id (`tok_…`), the outcome (`ok`, `error`,
`refused`, or `unknown_tool` for a name the server doesn't have, cut to 64 characters, so an agent
probing for names leaves a trace), the HTTP status of a failure, and a refusal's `code`
(`flow_guard`, `agents_ask`, `credential`, `invalid_arguments`, …) and `why`. A bot's turn's calls
are the bot's rows. Never the arguments or the answer. The operator's token, an open daemon's
callers and callers with no token have no owner and aren't logged here. Rows are kept 90 days
(roll-access's audit log's default).
A call doesn't wait for its row: the node's writer writes what's queued in one transaction, as
roll-access's does (`code_sql::batch`), keeps rows the database refuses until it takes them, and
writes what's left at shutdown. When its queue is full, the row is written on the blocking pool,
and if the database refuses it too, it waits there for room: never on a runtime worker, so a
database outage slows the audit log, not every product. The audit log read on a node first waits
(at most 2 s) for that node's calls so far. On a fleet, a call made through another node a moment
ago may not be in it yet.
The one exception: a bot's turn's `save_to_profile` and `forget_from_profile` aren't the owner's
rows. They write only the turn's own person's profile (docs/code/bots.md §7.9), which is theirs and
never the org's record; `read_my_profile` is logged, by name, as reading the person's preferences.
- `claim_work` returns `{work: null}` when nothing matches.
- Every `/v1/code` route the routers declare is a tool's or has a reason, method by method.
  `ROUTES` in `src/mcp.rs` lists the routes each tool calls; `src/no-tool.txt` lists every other
  route with why it has no tool (a person's, an admin's, a credential, an outside service's
  delivery, a stream, covered by another tool, or `no tool yet` for a gap). A new route fails
  `coverage_map.rs::every_route_has_an_mcp_tool_or_a_reason` until it has one or the other, as
  roll's other products do in `crates/roll-mcp`.

## Protocol

- **Versions:** the server speaks `2026-07-28` (the stateless revision) and the handshake revisions
  `2025-11-25`, `2025-06-18`, `2025-03-26` and `2024-11-05`. It answers `initialize` with the
  version the client asked for when it supports it, and with the newest handshake one otherwise. A
  request whose `MCP-Protocol-Version` names a version it doesn't speak gets `-32022` with the
  list it does (`data.supported`).
- **2026-07-28:** a request whose `params._meta["io.modelcontextprotocol/protocolVersion"]` (or
  `MCP-Protocol-Version` header) is `2026-07-28` is served on its own, with no `initialize` and no
  session: the caller is its token, looked up on every request as on every other. It lists and
  calls the same tools, by the same names and with the same rights as a session; lockdown and the
  `Accept: text/event-stream` answers work the same.
  - `server/discover` says the versions, the capabilities and the instructions `initialize` gives.
  - The request is checked as the revision asks, by the rules roll's `/v1/mcp` uses too
    (`roll_auth::mcp`): its `_meta` names its version and its `clientCapabilities`
    (`-32602` otherwise), and its `MCP-Protocol-Version`, `Mcp-Method` and, for a call, `Mcp-Name`
    headers say what the body says (`-32020`, 400 otherwise). A batch is refused.
  - Every result carries `resultType: "complete"` and `_meta["io.modelcontextprotocol/serverInfo"]`;
    lists carry `ttlMs` and `cacheScope: "private"` (tools follow the caller's rights).
  - `initialize`, `ping` and any other method the revision doesn't have answer 404 with `-32601`.
    Every error carries the request's id, but for a request that isn't read (a token that isn't valid, one that is too long).
- **Sessions** (the handshake revisions): `initialize` returns `Mcp-Session-Id`. Every later request has to send it:
  - without a session id: 400
  - with an unknown or ended session: 404
  - from a different token than the one that started the session: 404

  `DELETE /v1/code/mcp` ends a session. Sessions are kept in control.db, so a session started
  through one node of a cluster works through any other (no sticky load balancing needed) and
  survives restarts. A session unused for 7 days ends (404: initialize again), and past 10,000
  sessions the least recently used go.
- **Messages:**
  - Notifications and responses get `202 Accepted`.
  - JSON-RPC batches of up to 100 messages are accepted, and the reply has one answer per request. A batch runs in its order until
    its answers take 64 MiB together (8 MiB without a valid token). Each request after that is answered with error `-32000`, its
    `data` `{"code": "batch_full", "ran": false}`: it did nothing, so send it again in another batch. Everything before the first
    of those ran.
  - One tool's answer has at most 64 MiB. Without a valid token it's what is left of the request's
    8 MiB. A longer one is the tool's error `answer_too_long`, which says how long the file is: send
    a token, ask for less, or clone the repository.
  - A request has at most 16 MiB (413 past that): push longer files with `git push`, or send them to the
    [API](http-api.md) itself, which takes 64 MiB a request. Without a valid token it's 64 KiB (401 past that).
    Callers without a valid token share a small part of the server's memory, each address and all of them together. When there's no
    room for a call, a request waits five seconds in all, and not at all for what the answers it has already take; then the call
    answers `{"code": "busy", "ran": false}`: send it again in a moment, by itself, or with a token.
    While a node is reading as much as it has room for, a request waits for a moment, then it's a 503 with
    `Retry-After` (docs/cloud/README.md, "What requests take of a node").
  - Responses are plain JSON by default. A request whose `Accept` is `text/event-stream` (without
    `application/json`) gets the answer as server-sent events instead: one `message` event per
    response, with `:` keep-alive comments every 15 seconds while a long call (a `land` waiting on
    a lander, say) runs. `initialize` always answers in JSON, because its session id is a header,
    and notifications alone still get 202. An event-stream answer holds one of the caller's event
    stream slots while it runs, shared with `GET …/events` (32 per caller by default); past that it
    gets `429` with `Retry-After`, and plain JSON answers still work.
  - There's no server-initiated stream, so `GET` answers 405.
- **Revoked tokens:** a request with a token that no longer works (revoked, or never valid) gets
  401 and ends its session, and `initialize` with one gets 401 too. Its body isn't read.
- **Origin:** a request with an `Origin` header (from a browser) must come from the web app's origin
  or the API's own origin, otherwise it gets 403. This stops a web page from driving a local daemon
  through DNS rebinding.

Tests are in `crates/code-control/tests/mcp.rs`. `pnpm test:mcp-conformance` runs the official
MCP conformance suite against this server too, with its own baseline
(`tests/mcp-conformance/code-expected.yml`; docs/mcp.md, "Conformance").
