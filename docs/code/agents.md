# roll code agents — architecture

**Keep the code rolling.** roll code agents is an agent harness on a canvas. You run coding
agents (Codex, Claude Code, ACP agents such as Gemini, Grok or OpenCode) on your own machines
or in roll-hosted sandboxes, and drive all of them from one live canvas in the roll dashboard:
machines, projects, sessions, subagents, approvals and terminals are nodes on it, and everything
that is running pulses.

It works like T3 Code (MIT, github.com/pingdotgg/t3code): the same domain model (threads, runs,
an execution-node tree per run, runtime requests, checkpoints, worktrees, forks, provider
switching), the same providers driven through the same native protocols, and the user's own
provider logins. The differences are that every backend piece is Rust, machines connect *out* to
roll (no tunnel, port or Tailscale), and the UI is a canvas in the roll dashboard instead of a
sidebar app.

## Shape

```
 browser (dashboard /dashboard/agents)          roll agent (daemon, on each machine or sandbox)
   │  REST commands, SSE state stream             │  providers: codex app-server (JSON-RPC),
   │                                              │  claude (stream-json control protocol),
   ▼                                              │  ACP agents (JSON-RPC); worktrees, git
 code-control /v1/code/agents  ◄── WebSocket ─────┘  checkpoints, PTYs, SQLite entity store
   relay: machines, device login, entity mirror,
   owner-wide resumable stream, sandboxes, shares
```

- **`crates/agent-proto`**: the wire types (entities, commands, deltas, frames). No I/O.
  Shared by the daemon and the relay; the dashboard mirrors it in
  `apps/dashboard/src/lib/agents-api.ts`, and both sides test against the JSON fixtures in
  `crates/agent-proto/fixtures/` (regenerate with `ROLL_FIXTURES=write cargo test -p agent-proto`).
- **`crates/agent-host`**: the daemon library. The orchestrator, the SQLite entity store, the
  provider adapters (`provider/{codex,claude,acp,fake}.rs`), git worktrees and checkpoints,
  terminals, and the relay client.
- **`roll agent …`** in `crates/roll-cli`: `login`, `up`, `status`, `logout`.
- **`crates/code-control/src/agents/`**: the relay and the `/v1/code/agents` API, machines and
  machine tokens, device login, sandboxes and shares.
- **`apps/dashboard`**: the agents as a row in the sidebar's nav on every page (how many are live,
  "New agent") and a page at `/dashboard/agents`, with
  public shares at `/agents/s/<id>` (listed, to copy or revoke, in the agents settings' "Shared links") (`src/routes/agents/s/$id`, replayed by `lib/agents-replay.ts`).
- **`apps/desktop`**: the desktop app (Electron): roll in a main window and the canvas in its own
  Agents window, plus this machine's daemon, a tray and notifications (see "Desktop app").

## Why the daemon owns the truth

Like a T3 server, the daemon on each machine is the authority for its own state: it spawns the
providers, owns the files, and keeps an event-sourced SQLite store. The relay mirrors what
daemons send so browsers see the canvas instantly and still see the last known state of an
offline machine, but it never decides anything about a thread. Commands go to the daemon and
fail with `machine_offline` if it isn't connected.

## The domain model

Kept from T3 Code (docs/orchestration-v2 there), trimmed to what the canvas and the providers
need. Every entity is a full record keyed by its id; a change re-sends the whole record (an
**upsert**), never a patch. That makes mirroring, resuming and replay trivial.

```
Machine            a daemon (hostname, os, providers and their auth state, online)
  Project          a directory on that machine, optionally a roll code repo; its settings
                   (auto-pull, new-thread defaults, scripts) and last pull
    Thread         one agent conversation: provider, model, modes, worktree, lineage,
                   its context window
      Run          one user turn (prompt → completion), with its checkpoint, usage and
                   the context window it left
        Node       the execution tree of a run: assistant text, reasoning, plan, todos,
                   tool calls, subagents, approval and question requests
      Request      a pending approval or question, answered from the canvas
      Checkpoint   the worktree's state after a run (a hidden git commit)
  Terminal         a PTY on the machine
```

- **Lineage.** A thread may have a parent: `fork` (user forked at a run) or `subagent` (an agent
  delegated work through roll's orchestrator MCP). Provider-native subagents (Claude's Task tool,
  Codex's collab agents) are `subagent` nodes inside the parent's run tree, with their own child
  nodes. The canvas draws both.
- **Runs and steering.** A message to a running thread is queued (`message.send` with
  `mode: queue`) or steers the active run (`mode: steer`): providers that can steer natively get
  the input; others are interrupted and the run restarts with the new input appended. The run
  keeps each steer's text and when it came (`steers`, `steered_at`), so the transcript shows it
  after the work before it, as T3 does, not under the prompt. The queue
  drains only after a run completes: an interrupt (or a failure) holds it, as T3's Stop does.
  A run that failed because the CLI rejected it on the account's plan limit (Claude Code's
  blocking `rate_limit_event` or a 429 result, Muse's quota error) says so in `limit`
  (`{resets_at?}`, the reset in ms when the CLI said): the adapter's `PlanLimit` event, kept only
  on a failed run. Bots read it (bots.md §5.8).
  Queued messages are edited, reordered and sent now (`message.edit`, `message.reorder`,
  `message.promote`); "Turns" below has the rest.
- **Handoffs.** A provider that joins a conversation it hasn't seen (a provider switch, a fork, a
  rollback it can't do natively) gets a portable summary of the runs it missed in front of the
  next prompt (T3's context handoff). Switching back to a provider resumes its native thread and
  hands over only what happened since. Runs record what the user sent, never the summary.
- **Forks.** `thread.fork` copies the files of the fork point's checkpoint and starts nothing
  (T3's lazy fork). The fork's first session settles how it gets the parent's conversation: when
  it runs on the parent's provider, that provider forks natively, and the fork point (the end of
  the chosen run) is in its native conversation, the session starts as a native copy through
  that run (`SessionConfig.fork`; Codex `thread/fork` with `lastTurnId`, Claude
  `--resume --fork-session --resume-session-at`); otherwise, or if the provider refuses, it
  starts fresh with the portable summary. Fork points are the native turn refs adapters report
  per turn (`ProviderEvent::TurnRef`), kept in the parent's private state, so forking at an
  earlier run works after a restart too. A `system` node in the fork's first run says which way
  it went (T3's `resolved_native` / `resolved_portable`).
- **Context window** (T3's `ThreadTokenUsageSnapshot`, shown like its `ContextWindowMeter`).
  `Thread.context` and `Run.context` are a `ContextUsage`: `used_tokens` (what the next request
  carries), `max_tokens` (the model's window, unset when unknown: the dashboard then shows tokens
  and never a percentage) and `total_processed_tokens` where the provider reports it. Adapters
  send `ProviderEvent::Context` as the provider reports (each replaces the last); the run keeps
  the newest one of its own, the thread the newest one of its conversation. After a compaction
  `used_tokens` is what's left, so it drops. The thread's context belongs to its provider's
  native conversation (T3 keeps it on the provider thread): a provider switch shows the new
  provider's newest kept run's (none if that provider has no conversation yet), a rollback the
  newest kept run's, and a fork its parent's at the fork point until its first session, which
  keeps it when the fork is native and clears it when it starts fresh with a summary.
- **Runtime modes** (T3's): `full_access` (no approvals), `auto_edit` (edits in the workspace
  allowed, commands ask), `ask` (everything asks). New threads get `full_access` unless their
  project's defaults say otherwise (T3's default; `RuntimeMode::default()`, the composer's and the
  demo's). **Interaction modes**: `default`, `plan`.
- **Checkpoints.** Before the first run the daemon records the base tree; after every run it
  snapshots the worktree into a commit under `refs/roll/checkpoints/<thread>/<ordinal>` using a
  private index (`GIT_INDEX_FILE`), never touching the user's index or HEAD. The diff of run N is
  checkpoint N-1 → N; the run records its stat and, per file, `Run.files` (at most 200), which its
  changed-files card shows, so the card, Open diff and the footer agree (T3's turn diff summary).
  The thread keeps its whole stat too (`Thread.diff`, the "Whole thread" diff's numbers: the base
  to its files now), which the list, the board and the cards show: each run's end and rollback set
  it from the checkpoint, and a thread terminal's output or exit and `fs.write` recount the working
  tree (private index) once the thread has been quiet 800 ms (`orchestrator/whole_diff.rs`). A
  project's own terminal recounts the threads working in its checkout (one tree of it, then each
  thread's stat from its base), and `thread.visit` (opening the conversation) recounts the thread,
  for edits made outside roll.
  `checkpoint.rollback` restores the tree of a checkpoint and marks later
  runs `rolled_back` (and rolls back the provider thread where the provider can). A project in a
  subdirectory of a repository owns only that directory: its diffs, `git.status` and rollbacks
  cover the files under it, and a rollback never touches a file outside it (the user's edits
  elsewhere in the repo stay as they are).
- **Native rollback** (T3's `CheckpointRollbackService`), in one of two ways a provider declares
  (`Provider::rollback_style`). Codex drops the turns in its live thread (`thread/rollback`) and
  keeps it that way. Claude's session file keeps every turn, so the conversation is resumed at
  the newest kept run's turn ref (`SessionConfig.resume_at`, `--resume --resume-session-at`).
  That works from the refs kept in the thread's private state, after a daemon restart too, and
  every session resumes there (the thread's `heads`, T3's `nativeConversationHeadRef`) until a
  turn goes past it. Pi rolls back the same way, but its session can't resume part-way: the
  session resumes, then `fork`s at the first user message after the kept turn's leaf, which
  copies everything before it into a new session file (keeping entry ids), and that file is the
  conversation's native thread from then on. (T3 forks in the live process; roll's refs survive
  restarts, which T3's `thread_rollback_after_stop` scenario needs.) Kept runs' refs still name
  the old file, so a later native fork or rollback to one of them falls back to a summary. A
  kept run with no ref moves the cut back to an earlier one, and the runs
  after the cut are handed over at the next run. A native fork rolled back to before its own
  first run copies the parent's conversation at the fork point again (T3 resumes the copy at its
  fork-head message id instead, which it reads from Claude's transcript; copying again yields
  the same conversation without reading provider files). Only with no native way left (no ref,
  a portable fork, a provider without rollback, or a resume that fails) does the provider start
  fresh with a summary of what's left.
- **Worktrees.** A thread may run in its own git worktree
  (`<data>/worktrees/<project>/<thread>`, branch `roll/<slug>`), so parallel threads never touch
  each other's files.
- **Requests across a restart** (a sandbox going to sleep with an approval pending, `docker stop`,
  a crash). A run that was only waiting on its user when the daemon stopped is *parked*: the next
  start keeps it `waiting`, with its requests pending and its queue (the thread's `queued`) intact;
  any other unfinished run is `interrupted` ("the daemon restarted") and its requests `cancelled`.
  The provider turn that asked is gone, so answering a parked request resolves it and sends the
  answer to the agent as a new turn on its resumed native conversation (sessions resume by native
  id), in the same run: the decision or the answers as a message ("You asked for approval: …; I
  approved it. … Go ahead and do it now."), with a `system` node in the run saying the machine
  stopped meanwhile. The turn's other pending requests are withdrawn (the agent asks again if it
  still needs them); an accepted approval also answers the resumed turn's first ask for the same
  thing (the same action, command, tool and files) at once, so the user isn't asked twice. A
  conversation that can't be resumed starts fresh, with the thread handed over and the run's own
  prompt in front of the answer. `cancel` ends the run, steering a parked run goes on with the
  steering input the same way, and an interrupt ends it. T3 Code does this for questions after a
  restart (`ProviderRuntimeRecoveryService.ts`: a question becomes answerable by message, delivered
  as a user message on the provider thread) and expires approvals there (`not_resumable`); roll
  answers approvals the same way as questions, because a sandbox sleeps with approvals pending as a
  matter of course.

## Sequences, sync and resume

- The daemon stamps every entity upsert with its own monotonically increasing `seq`. On connect
  the relay says the last `seq` it holds for the machine (`welcome.resume_from`) and the daemon
  replays everything after it. Replays are idempotent: the relay keeps the newest `seq` per
  entity.
- The relay stamps each mirrored upsert with an owner-wide `cursor` (one number across all of an
  owner's machines). Browsers load `GET …/state` (a snapshot plus its cursor) and then stream
  `GET …/events` (SSE, `id:` is the cursor, `Last-Event-ID` resumes). Nothing is lost on a
  reconnect, because a snapshot plus "everything with a newer cursor" is complete.
- A save of the owner's canvas arrangement (`…/canvas`, "Canvas") takes a cursor of the same
  sequence, in the same transaction, so the stream carries it as `canvas` and a reconnect that
  missed it gets the canvas's last save from the table.
- The state is in two scopes so the canvas stays light: the **shell** (machines, projects,
  threads, runs, pending requests, terminals) is always sent; **detail** (nodes, checkpoints)
  only for the threads a client asks for (`?threads=`).
- **Deltas** are ephemeral and never stored: streaming assistant text, tool output and terminal
  bytes. They are forwarded live as SSE events without an `id:`. The durable node record catches
  up (the daemon re-upserts a streaming node at most every 500 ms and when it completes), so a
  client that missed deltas loses nothing but smoothness.
- **On the machine's disk** (`agent-host/src/store.rs`), most of `agent.db` is commands and their
  output. A node or a run is compressed (zlib) once it's over; a running one, which is written
  twice a second, and every other record stay text. Records an older roll wrote are compressed in
  the background, keeping their `seq`, so nothing is mirrored again. Pages that deleted threads
  free go back to the disk in small steps, all but 1 MiB kept for the next writes. A database made
  before this is rebuilt once at the start (`VACUUM`), which needs room for a second copy; without
  it the daemon starts anyway and tries again next time. Nothing is ever deleted to save space.
- **In the relay's mirror**, a finished step's output longer than 4 KiB is cut to its last 2,000
  characters after 30 days (`store::cut_old_output`, once a minute on one node), saying so; the
  machine keeps all of it. What was said, inputs and diffs stay. It isn't a change: the record keeps
  its `seq` and cursor, and no client is told. It counts less against the machine's quota.

## The relay protocol (daemon ↔ relay)

One WebSocket per daemon, `GET /v1/code/agents/connect` with `Authorization: Bearer rlm_…`
(a machine token; only valid here). Text frames, one JSON object each
(`agent_proto::{DaemonFrame, RelayFrame}`).

```
daemon → relay   hello {protocol, info}                 first frame
relay  → daemon  welcome {machine, owner, resume_from, usage_every?}
daemon → relay   entities {items: [{seq, entity}]}     batched, ordered by seq
relay  → daemon  ack {seq}                              relay has persisted up to seq
relay  → daemon  notice {message}                       for the user (records over the quota);
                                                        `roll agent up` prints it
daemon → relay   delta {delta}                          ephemeral
daemon → relay   usage {usage}                          ephemeral; every `usage_every` seconds,
                                                        never to a relay that didn't ask
relay  → daemon  command {id, by, command, grant?}      by: who sent it (owner / agent name);
                                                        grant: git access for this command
                                                        ("Agents in roll code")
daemon → relay   reply {id, result}                     exactly one per command id
relay ↔ daemon   ping / pong                            every 20 s; 60 s silence drops the link
relay ↔ daemon   binary: a forwarded stream's frame     docs/code/bots.md §6.3, below
```

**Forwarded ports.** Binary frames carry streams between two machines of one owner, to one of two
targets a machine may ask for: the org's pool (docs/code/bots.md §6.3, "the relay-forwarded port") and the owner's model
gateway (docs/code/gateway.md, "Reachability"), org or person (`agent_proto::tunnel`): a kind
byte, a stream id (u32, big-endian, each side's own), then `open` (JSON `{"target": "pool"}` or
`{"target": "gateway"}`, at most 1 KiB; a machine can name no port or address: `{"target": {"port": 3000}}` is the
relay's own, to a sandbox, "Previews" under Sandboxes), `opened`, `data` (1 byte to 16 KiB), `window`
(credit back, u32), `end` (half-close) or `close` (a reason, at most 256 bytes). Each direction of
a stream has 256 KiB of credit: a side never has more unacknowledged data out, and the relay closes
a stream that goes past it. The relay forwards frames without reading what they carry, decides
each `open` from what's stored, and closes a stream when either link drops. Only the relay sends
`forward.listen {forward, target, endpoint?}` (a loopback port on the machine, kept across
restarts; answers `forward`) and `forward.close {forward}`; the commands route refuses them, like
`pool.*`.

**Usage.** While it's connected, a daemon says what its machine is using every `usage_every` seconds
(3): its CPU since the last one, memory, and the disk its home is on (`agent_proto::MachineUsage`,
`agent-host/src/usage.rs`). In a container with limits of its own (cgroup v2) it's the container's,
of its limits; else the machine's. A sandbox's says what listens on it too (`ports`, "Previews" under
Sandboxes). The relay bounds the numbers and passes them to the owner's event
streams (`usage`, no cursor): it stores nothing, and they never count as activity, so an idle sandbox
still falls asleep. A machine's card shows them (`components/agents/machine-usage.tsx`) once its
daemon names `machine.usage` among its features; an older one shows none until it's updated.

**Room on the disk.** From 80% of its disk a machine's card says so ("Disk filling up, 5.2 GB
left"; from 90% in red, "Disk almost full"), with "Free up space" beside it, also in the machine's
"…". It lists what tools make again by themselves (`disk.look`, `agent-host/src/disk.rs`): build
output, installed packages and package managers' downloads, each with its size and what clearing it
costs. Build output and downloads are ticked; installed packages are the owner's to tick, as a
project doesn't run without them. The daemon decides what's on the list: a folder its tool tagged
as a cache (`CACHEDIR.TAG`), or one of the few known names where git ignores it; never one git
tracks a file in, one with a repository or a project inside, packages outside a repository (an
installed program's own), and nothing else in a checkout, so work that isn't committed stays. One in use (a running build, a process in it, a change in the
last 10 minutes) is listed and can't be picked. `disk.clear {paths}` looks again and clears only
what the new look still finds and isn't in use; the rest comes back in `kept`. Both run with the
agents' own rights, follow no symlink, are the owner's alone (agents' tokens can't), and need
`machine.disk` among the daemon's features (Linux only); an older daemon's card shows the warning
without the button.

**A sandbox's disk looks after itself.** On roll's machines a disk that runs low (a quarter of it
free, 8 GB at most) gets a quarter larger, 8 GB at least, while everything on it runs, up to
`disk_max_gb`: 100 GB unless the owner chose another, never past what its memory (16 GB per GB) or
its plan allows. The machines service does it from its host's reports; roll follows
(`SandboxInfo.disk`) and bills the size it has. The owner sets the limit, or a larger size at once,
in "Disk size…" (`POST …/sandboxes/{id}/disk`, `components/agents/disk-size.tsx`); a disk never
gets smaller. So a card says nothing while the disk still grows (until 96%, when there was no room
for it), and at its limit the warning's button is "More room". When the disk can't grow and is
almost full (under 5% of it free, 4 GB at most, twice in a row a minute apart), the sandbox's daemon clears by
itself what "Free up space" would tick, the largest first, until a fifth is free, and says so there
(`MachineUsage.cleared`): never packages, or anything in use. A person's own computer is never
cleared unasked.

**The mirror's quota.** The relay keeps at most 250,000 records and 512 MB of record JSON per
machine, and 2 GB over all of an owner's machines (`store::QUOTA`; counted from the records
again at every `hello`). A batch that would go past it is still acked, but its new and growing
records aren't kept (updates that don't grow and tombstones always are), and the link sends a
`notice` saying so, at most once a minute. The relay's copy of that machine is then incomplete
until threads are deleted and their records sent again; the daemon's own store is untouched.

A command id is the client's idempotency key, per sender (`by`: two senders may pick the same id
for different commands): a daemon that already ran a command id replies with the stored result
instead of running it again (T3's command receipts). The receipt is written as started before the
command runs, so a command a crash or restart cut short never runs twice: its id answers
`conflict` ("it may have partly run") from then on. A reply comes after
the records its command wrote, so a client that has the reply finds them in `/state`: the daemon
holds it until it has sent every record up to its newest `seq` as of the command's end, also while
a replay is still catching up. A frame the daemon can't read (a newer relay's frame type or
command, or garbage) is skipped and the link stays up; a command among them gets an `invalid`
reply. The relay does the same after `hello`: a daemon frame it can't read is skipped, a reply
among them gives its waiters an `internal` error at once (not the timeout), and an entities batch
keeps the records that parse. The daemon reconnects with jittered backoff (1 s doubling to 30 s).
**Features.** A command field a daemon doesn't know is dropped without a word (serde skips it), so a
field whose loss changes what a run can do is named in `hello`'s `features` (agent-proto `feature`:
`bot.more_mcp`, `bot.runtime_mode`, `bot.lower`, `thread.agent_ceiling`, `bot.no_project_config`), and the relay sends it
only to a daemon that named it. `bot.lower` names a command and the turn a thread is (`bot.start`'s
`turn`, `thread.create`'s and `thread.fork`'s `bot_turn`): the daemon lowers a roll bot's turn's
threads itself, running ones before their next tool call, so roll gives a bot's turn `full_access`
only on a daemon that names it (docs/code/bots.md, "Its own sandbox"). `isolated` is no field: a
daemon names it only when agents run as their own user ("Two users"), and a bot's turn gets
`full_access` only on a daemon that named it too. `bot.no_project_config` says the daemon keeps the
checkout's own config out of the threads a bot starts (`thread.create`'s `guide`) and their forks:
those, and words into them, go only to a daemon whose hello on that link names it
(docs/code/bots.md §7.1). `bot.no_memory` is no field: a daemon that
names it runs a bot's sessions without their provider's own memory (docs/code/bots.md §7.8).
`bot.sealed` is `bot.start`'s `sealed` and `unattended`: a bot's commands on its own sandbox run
without asking, sealed from the network (docs/code/bots.md §7.3, "Sealed commands"). A new
such field adds its name there, in `feature::ALL`, and a check before the relay sends it (a bot's
turn: docs/code/bots.md §5.14, "An older home", which moves the bot's own sandbox to the current
image and tells a person's machine what to run). `version` is the release's
(`agent_proto::VERSION`) and decides nothing.
Before a fleet sleep the relay requests a reconnect (1012) so a checkpoint can capture the daemon
between connections. In the sandbox image the daemon also samples wall time every 200 ms. After
a gap of at least 3 s it redials immediately, even if the old socket still looks open and the
guest's monotonic clock paused. This needs no extra network heartbeats.
A daemon that is stopping
(SIGTERM: a sandbox going to sleep, `docker stop`) sends the records its shutdown wrote, runs no new
command (they stay waiting on the relay, which sends them again on the next link), and closes the
link once the relay has acknowledged every record up to its newest `seq` (3 s at most). The relay's close codes say what to do:
4401 the token was revoked and 4400 the protocol isn't spoken (stop, with a clear error), 4409
another daemon took the machine's link over (stop), 1012 the owner's agents moved to another
cluster node (reconnect; docs/code/cluster.md, "An owner's agents").

## Providers

Each adapter implements `agent_host::provider::Provider` and turns the provider's native
protocol into `ProviderEvent`s (item started/updated/completed, text deltas, requests, turn
completed, native thread ref). The orchestrator owns ids and turns those events into entities.

- **Codex**: `codex app-server` over stdio JSON-RPC (`thread/start`, `thread/resume`,
  `thread/fork`, `turn/start`, `turn/interrupt`, `turn/steer`; approvals arrive as server
  requests `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, …).
- **Claude**: the `claude` CLI with `--input-format stream-json --output-format stream-json`
  and the SDK control protocol on stdio (`initialize`, `can_use_tool` requests answered with
  allow/deny, `interrupt`, `set_permission_mode`), the same protocol Anthropic's Agent SDKs
  speak. Subagents come from `parent_tool_use_id`; questions from `AskUserQuestion`.
- **ACP**: any Agent Client Protocol agent (`session/new`, `session/prompt`,
  `session/request_permission`, `session/update`), configured in the daemon's config
  (`acp::known_agents()` lists how Gemini CLI, OpenCode, Grok, Kiro, fx and others start).
  `initialize` offers ACP v2 with v1's fields alongside, as T3 does; resuming is `session/load`
  or `session/resume`. ACP has no runtime modes of its own: roll answers permission requests
  itself where the thread's mode allows (reads always, edits inside the workspace in
  `auto_edit`, everything in `full_access`) and asks otherwise. The agent may call roll's
  `fs/*` and `terminal/*`, confined to the thread's directory; writes and terminals need the
  mode or an approval of the same kind in that turn.
  - **Google Antigravity** (`acp:antigravity`, `acp/antigravity.rs`, ported from T3's
    `provider/acp/Antigravity*.ts`, `AntigravityAcpSupport.ts`, `antigravityAuthSupport.ts`,
    `AntigravityInstallation.ts`, `Drivers/AntigravityDriver.ts` and `AntigravityAdapterV2.ts`).
    Google's ACP server `agy_acp_server.par` is found on `PATH` with its `localharness_external`
    beside the real binary. It starts with `--uid=` on Linux, `ANTIGRAVITY_HARNESS_PATH` and
    `PYTHONUNBUFFERED=1`. Missing, the detail says to get it from the ACP registry
    (`antigravity-acp`). Its status never starts it, because it unpacks about 1 GB per launch:
    installed means the binary and the harness are there. It is known as Antigravity by its name
    (`antigravity`, or a binary named `agy_acp_server…`) before `initialize`, and by
    `agentInfo.name == "antigravity-acp"` after.
    - It's offered reads but no writes or terminals: advertising writes turns its diff edits into
      whole-file writes. roll names itself; T3 claims to be Zed, which the agent's allowlist
      rewards with Claude and GPT models, so roll's threads see the Gemini models only.
    - `authenticate` goes out eagerly, before `session/new`, with `oauth-personal` (or the first
      method offered). Sending it reads nothing: the agent uses its own stored login.
    - Not signed in, the agent prints `Open the following link to authenticate the ACP server: …`
      on stdout (not JSON). roll ends the start as a sign-in failure, never repeats the link, and
      the provider reports `auth: missing` until a session starts. ACP's -32000 does the same, for
      every ACP agent. To sign in, run it once in a terminal on the machine and send it
      `authenticate` (`(printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}'
      '{"jsonrpc":"2.0","id":2,"method":"authenticate","params":{"methodId":"oauth-personal"}}'; sleep 600) | agy_acp_server.par --uid=`
      with `ANTIGRAVITY_HARNESS_PATH` set), then open the link it prints. Google's redirect goes to
      `127.0.0.1` on that machine, so the browser must run there.
    - A resume is `session/resume`, never a `session/load` that replays every tool call. 1.4.2 to
      1.4.5 get `_meta.antigravity.disabledTools: ["run_workflow"]`, because otherwise it writes a
      skill into the workspace. 1.4.5 gets a thread's instructions as
      `_meta.antigravity.systemPrompt.append`; older ones get them in front of the first prompt.
    - The runtime mode is its `mode` option: `yolo`, `auto_edit` or `default`. It has no plan mode
      (its own `/plan` is a message), and it reports subagents.
    - `interaction_*` permission requests are its questions. Each is a single choice of its own
      options, checked before roll's policy, so full access still asks. The answer is the option's
      label, kept unique.
    - The `agy.security.warning` on "allow always" is the approval's reason.
    - Tools are bounded as T3 bounds them: 8,000 characters kept from the end, inline images and
      `formatted_output` dropped. Its names are read: `CommandLine`, `command_line` and
      `commandLine`; `combinedOutput`; `exitCode` and `exit_code`. A command without a kind is
      `execute`. Its titles are tool names (`Running client_view_file`), which become the tool's
      name, with the path shown.
    - `Running start_subagent` and `Run invoke_subagent?` (unless `_meta.is_mcp_tool_call`) are a
      subagent batch, with the role and prompt from its permission prompt's `rawInput.Subagents`.
      It runs until the turn ends, because no child session is reported.
    - A `client_view_file` read that roll served is completed even when the agent later fails it
      with an unrelated error.
    - `stopReason: "refusal"` fails the turn as the quota.
    - Usage is Gemini's: input plus cached reads, output plus thoughts.
    - Models come from its grouped `model` option, and thinking from the `thought_level` option.

    Not ported, by the credential rule or for cost:
    - T3's own profile and credential store (`GEMINI_HOME`, `AGY_ACP_FORCE_FILE_STORAGE`, its
      `acp_token.json`).
    - The OAuth redirect relay (`antigravityCallback.ts`) and the API-key and Vertex sign-in
      methods it stores.
    - The quota reader (`antigravityUsageLimits.ts`), so there are no usage limits.
    - The SQLite read of the agent's conversation database. Turns its log ends on an API error
      stay completed.
    - Edit hunks rebuilt from the file before an edit.
    - Attachments other than images (audio, PDFs, video).
    - Reading subagents' work.
  - **Cursor** (`acp:cursor`, `acp/cursor.rs`). T3 runs Cursor through its SDK with an API key.
    roll never holds that key, so it keeps `cursor-agent acp` and ports what needs no credential
    from T3's `packages/provider-cursor` (`CursorSdkCatalog.ts`, `sdkModel.ts`, `status.ts`,
    `skills.ts` and `adapter.ts`). The ACP shapes come from cursor-agent 2026.11.05 itself: its
    real `initialize` answer is a fixture, and the rest was read from its ACP server's source. No
    session was ever opened with the real agent.
    - It's known as Cursor by its name (`cursor`, or a binary named `cursor-agent`) before
      `initialize`. After it, its `cursor_login` method says so, since it sends no `agentInfo`.
    - It's asked for its parameterized model picker
      (`clientCapabilities._meta.parameterizedModelPicker`), so a model's parameters arrive as
      config options rather than every combination as a model.
    - The live catalog maps them as T3 does (`buildCursorCapabilitiesFromSdkModel`): effort or
      reasoning first, then context, fast, thinking and the rest. A `"true"`/`"false"` select is
      a switch, which goes back as `"true"`/`"false"`. `context` is the context window and `fast`
      is the speed. A `thought_level` switch, such as thinking, is never the effort. `auto` is
      written as its `default` (unverified: what its model list calls Auto). A `usage_update`
      without a size takes the window from the `context` value (`200k`, `1m`).
    - `$name` in a message goes out as Cursor's `/name` for the SKILL.md skills under
      `{cwd,~}/{.cursor,.agents,.codex,.claude}/skills` and `~/.cursor/skills-cursor`. The scan
      uses T3's bounds and reads only directory names and a skill's `metadata.surfaces`.
    - Its own tools carry `rawInput._toolName`. `updateTodos` and `createPlan` aren't shown as
      tools: `cursor/update_todos` (merged by id) is the turn's todos, and `cursor/create_plan`
      is a plan item, answered `accepted`. `task` is a subagent (`subagentType`, `prompt`); its
      model comes from `cursor/task` or `subagent_spawned`, and its end from
      `subagent_state_update`. The child session's own updates aren't followed.
      `cursor/ask_question` is a question answered with option ids (declined is `skipped`).
      Other `cursor/*` requests get -32601.
    - Status is its own: `cursor-agent status --format json`, which reads its own login and
      prints `status` (`authenticated`, `unauthenticated`, …). roll reads only that and the
      account's email. The format was checked in the CLI's source; the command was never run here
      with a login.
    - Not ported, by the credential rule: T3's API-key catalog (`/v1/models`, `/v1/me`), its
      account, usage and usage-limit readers, the keychain and `~/.cursor/auth.json`. So there
      are no usage limits.
- **OpenCode** (`opencode.rs`, a port of T3's v2 OpenCode driver): OpenCode 2's own server,
  `opencode serve`, over HTTP and server-sent events (`GET /api/event`). One server per provider
  serves every session (each request names its directory); roll starts it with a password it keeps
  in memory and stops it 30 s after its last session. A session is created with the permission
  rules of the thread's modes (`full_access` allows everything; otherwise shell and edits ask,
  edits are allowed in `auto_edit`, work outside the project asks; plan mode is OpenCode's `plan`
  agent, which denies edits), changed between turns. A turn is a prompt whose id roll picks
  (`msg_roll_turn_…`): it is the turn's ref, and rollback (`revert` at the first dropped turn's
  prompt, history only) and fork (`fork` before the next turn's prompt) cut there. Steering is
  native (`delivery: "steer"`), `/compact` is `session.compact`, and `/name` runs a workspace
  command by that name. Permission asks are approvals (accept for session saves OpenCode's own
  `save` patterns as session rules; decline steers T3's note in first, so the model doesn't
  retry), forms with text and choice fields are questions, and `subagent` calls are subagents with
  their child sessions' work beneath them. OpenCode answers a background subagent at once and later
  delivers its report in an execution it starts itself; roll folds that into the turn that started
  it, so the turn ends once the report is delivered. roll's MCP servers are registered per session
  (`PUT /api/experimental/mcp/{name}`) and the session's rules allow only its own; instructions are
  the `roll` instructions entry. The catalog is `GET /api/model` (variants as the reasoning option,
  T3's defaults); a model's `settings` and `headers` (keys, base URLs) are never read. Status: an
  empty catalog means no login (run `opencode auth login` in a terminal); OpenCode 1.x reports not
  installed here and runs as the ACP agent `acp:opencode`. T3 reads OpenCode's `auth.json` and
  database for usage limits; roll never reads OpenCode's private files, so OpenCode shows none.
  Not done: T3's reconnect and backfill (a broken event stream ends the session; the next message
  resumes it) and skills (`$name` mentions).
- **Pi** (`pi.rs`, T3's Pi driver): `pi --mode rpc` with JSON lines on stdio, one process per
  session in its own process group (Pi 0.80.5 or newer). The native thread is the session file
  (`get_state`'s `sessionFile`); a resume is `switch_session` to it. A turn is a `prompt` (Pi
  acks it without an id); steering is the same `prompt` with `streamingBehavior: "steer"`; an
  interrupt is `clear_queue` then `abort`; `/compact [instructions]` is Pi's `compact`, and
  prompts wait while Pi compacts (it refuses them). A turn ends when `get_state` shows Pi idle
  after `agent_settled`; its ref is the session leaf it left (`get_entries`). Pi has no
  approvals and no MCP client, so roll writes its own extension (`pi/extension.ts`, loaded with
  `--extension`): a `tool_call` hook keeps the runtime modes (reads never ask, `auto_edit` lets
  `edit` and `write` through, anything else asks as an `extension_ui_request` confirm), it
  speaks streamable HTTP to roll's MCP servers, and it joins roll's instructions to the system
  prompt. Servers, headers, mode and instructions reach it in the environment only. Changing
  modes restarts the session (the hook keeps one mode per process). Models come from
  `get_available_models` (`provider/id`, plus "Pi default", which keeps Pi's own), with T3's
  thinking levels as the reasoning option (`set_thinking_level`). Pi lists only models it has
  credentials for: none means "log in", with `pi auth check` explaining an unusable default.
- **Muse Code** (`muse.rs`, a port of T3's Muse driver): `muse serve` speaking MSP (JSON-RPC 2.0,
  schema version 1) on stdio, one process per session: `--trust-workspace`, plus
  `--disable-sandbox` in `full_access`. Muse gets the daemon's environment without
  `META_API_KEY` (so it uses its own login, unless `[providers.muse]` sets one) and with
  `MUSE_NO_AUTO_UPDATE=1`, in the workspace's real path. `initialize` asks for session MCP
  servers (an older Muse that can't take them is refused); `session/start` takes a session id
  roll mints (UUIDv7, like every command id), the model, and the approval mode and permission
  profile (`allowAll`/`:unrestricted` in `full_access`, otherwise `promptUnmatched`/`:ask-me`:
  Muse has no accept-edits mode); resuming is `session/resume` then `session/setApprovalMode`,
  and a session Muse lost fails the start so the orchestrator starts fresh and hands the thread
  over. A turn is `turn/start` with a turn id roll mints, `ifBusy: "queue"`, the effort, and
  roll's instructions as the first text part (Muse has no system prompt); a model change is
  `session/setModel` before the next turn. Steering is `turn/steer`, Stop is `turn/interrupt`
  for the turn and any turn joined to it, and `/compact` is `session/compact` (a turn that ends
  with its compaction item; `noop` fails it). Approvals (`approval/requested`, after the server
  request is answered `{}`) offer the narrowest choice per decision (Muse's `abort` is the
  decline for shell); questions are answered with labels and free text (`userInput/answer`).
  Items show as T3's `itemPresentation.ts` does (shell, edits, web by tool name; the user's
  message, reminder children and the todo/question/workflow tool calls hidden); subagents are
  subagent nodes with their child session's items beneath them, a workflow's agents are
  subagents under the workflow, and in `full_access` a child's approval is approved for it (Muse
  doesn't pass `allowAll` to children). A child's approval that comes between turns is asked at
  the start of the next turn. Usage is summed per turn from `session/tokenUsage`, the context
  window is `session/contextUsage`, and `usage/changed` gives the account's windows (between
  turns too); a quota failure ends the turn naming when the limit resets. The catalog is
  `model/list` on a read-only host (`--disable-shell --disable-write --no-session-log`) with T3's
  reasoning tiers; MSP has no login signal, so the login is always unknown and an empty catalog
  says to run `muse login`. Fork, rollback, plan mode and switching modes in a session aren't
  offered. Known gap: roll's orchestrator has no turns a provider starts by itself, so a turn
  Muse starts while idle (its wake after a background workflow finishes) isn't adopted; its
  events are dropped, and a background workflow's agents show only while one of our turns runs.
  A turn Muse starts while one of ours runs (or that still runs when ours starts) is joined to
  ours. roll never reads Muse's home directory, session logs or binary, which T3 reads for usage
  history and updates.

**Models and their options** follow T3 Code's model picker (`apps/web/src/components/chat/
ProviderModelPicker.tsx`, `ModelPickerContent.tsx`, `ComposerModelEffort.tsx`) and its option
descriptors (`ProviderOptionDescriptor`, `packages/contracts/src/model.ts`). Each `ModelInfo` in a
provider's info carries `options`: a `select` (choices with labels, descriptions and a default) or
a `boolean` (with a default), each with an optional `role`: `reasoning`, `speed` or
`context_window`. The role says where a client shows an option, so a client never needs a
provider's own ids. The reasoning option's value is a thread's `effort`. Every other picked option
is in the thread's `options` (`{id: string | bool}`, at most 16, checked by
`agent_proto::check_options`), and so are `thread.create`, `thread.configure`, `ThreadDefaults`,
automations' `agent.start` and `delegate_task`. Nothing picked means the model's default. When
`thread.configure` switches to a new model, the thread keeps the options that model takes
(`ModelInfo::accepted`). A switch of provider clears them, as it clears the effort. A change of
options, like a change of effort, starts the next turn in a new session.

- **Claude** (`claude/models.rs`) follows T3's model manifest:
  - Current and legacy models (`legacy: true`; the picker folds them under "Show more"), each
    with a minimum Claude Code version. A current model the installed CLI is too old for goes in
    `update_required` ("Update Claude Code to v2.1.293 or newer to use …").
  - The profiles' reasoning levels and per-model defaults (Ultracode, Ultrathink), Fast Mode, the
    200k/1M context window and the Haiku 4.5 thinking switch.
  - A selection compiles as `compileClaudeModelSelection` does: the profile's `effortMap`, then
    `--effort`; `fastMode` and `alwaysThinkingEnabled` in `--settings`; `[1m]` on the model for
    the 1M window.
  - A custom slug of a known family gets that family's options.
- **Codex** (`codex.rs`, T3's `mapCodexModelCapabilities`) reads options from `model/list`:
  - reasoning levels with the model's default;
  - service tiers after "Standard" (`serviceTiers`, else the older `additionalSpeedTiers`);
  - text-only models (`inputModalities`).

  A picked tier goes on `turn/start` as `serviceTier`. A custom slug borrows the first model's
  options.
- **ACP agents** apply a thread's options to their own config options of the same id
  (`acp/policy.rs`), when the option offers the value. An agent names its models and options only
  in a session (`session/new`'s `configOptions`, or v1's session models). T3's probe opens one in
  its own directory to find out; roll's probe stops at `initialize`, because a probe session lands
  in the agent's history and may need a login, so it never opens a session or signs in as a side
  effect. Instead the first session the user opens tells the daemon (T3's live configuration,
  `applyAcpRegistryLiveConfiguration`): the session sends `ProviderEvent::Catalog`
  (`acp/catalog.rs`, T3's `acpProviderOptionDescriptors`: the model option's choices as models, the
  current one the default; a `thought_level` as the reasoning levels; every other select or switch
  as an option of the agent's own id; modes, the model and Kiro's Autopilot stay roll's controls;
  16 options, 64 choices, 256-byte texts), and the daemon keeps it per agent and version in
  `agent.db` (`provider_catalogs`), sends `hello` again, and offers it whenever a probe of that
  version lists no models, after restarts too. Until then the picker says "Gemini CLI lists its
  models once a session starts: start a thread with its default model, and they show here
  after."

**Several models at once** (T3's multi-model fan-out, `useMultipleModelSend.ts`): in a new
thread's composer on a git project, Shift-click (or Shift+Enter) in the picker adds a model to the
ones a prompt starts, and again removes it; a plain pick, or one left, is one model again. The
trigger names the first two and how many more ("Opus 5.5, GPT-5.5 Codex, 1 more"; its tooltip all
of them), the picked rows are checked, and the picker's foot says "⇧-click or ⇧ Enter to add a
model". The worktree switch is on and locked ("Each model starts in its own worktree."), and the
send button reads "Start 3 threads": one `thread.create` per model with the same prompt,
permissions and plan mode, each in a worktree of its own. When all started, the first opens and
the rest are on the canvas beside it, siblings under the project; models that couldn't start stay
picked with the prompt, and the composer says which and why ("Started 2 of 3 threads. Couldn't
start …"). Outside a git project it isn't offered (T3 refuses it there too). The threads aren't
linked to each other, as in T3.

**Provider logos.** The picker draws T3's provider logos (`components/agents/provider-logos.tsx`,
generated from T3's path data) in the text's colour, like every mark on the agents surface. roll
never uses orange, so Claude's mark doesn't use its brand colour. A provider without a mark shows
its initial.

**The same picker everywhere.** One `ModelPicker` serves:
- the composer (a thread, and the launcher's new thread), with ⌘⇧M to open it and ⌘⇧E to step
  the reasoning level;
- the canvas's prompt bar (the orchestrator's goal, and "One agent");
- automations' "Start an agent" step;
- machine and project new-thread defaults.

The orchestrator MCP's `orchestrator_capabilities` lists each model's `efforts` and `options`.

**Context usage** comes from each protocol's own report, as in T3's adapters: Codex's
`thread/tokenUsage/updated` (`last.totalTokens` against `modelContextWindow`, `total.totalTokens`
processed); Claude's main-agent message usage (input, cache writes and reads, plus output, from
`message_start`, `message_delta` and the assistant snapshot; `<synthetic>` messages and reports
without input are skipped), with the window from T3's model manifest (`claude/models.rs`) and
`compact_metadata.post_tokens` after a compaction; ACP's `usage_update` (`used`, and `size`
unless it is 0); Pi's `get_session_stats` at each turn's end (`contextUsage.tokens` against its
`contextWindow`, the compaction's estimate while Pi has no count) and the running message's
`usage.totalTokens` while it streams.

**Usage limits** (T3's `ServerProviderUsageLimits` and its usage readers; `provider/usage.rs`)
are `ProviderInfo.usage_limits`: windows (session, weekly, monthly, other), each with its percent
used, when it resets and its length, plus the plan. They come only from what a provider's own CLI or
protocol tells its client:
- Codex: `account/rateLimits/read` in the probe and `account/rateLimits/updated` in sessions;
- Claude Code: `rate_limit_event` (a rejection without overage still fails the turn as a usage
  limit);
- Muse: `usage/changed`.

A session reports them as `ProviderEvent::UsageLimits`, during a turn or between turns. The daemon
merges each window into the provider's info by id, keeping a reset time or length an update leaves
out, and says `hello` again when something changed. A probe that finds none keeps what sessions
reported. T3's readers for Cursor, OpenCode, Grok and Antigravity, and Claude's reset credits, read
the CLI's stored login or keychain and call the vendor's API with it. roll never reads a
credential, so those providers show no limits. The dashboard shows the windows as bars on the
provider's card in machine settings, with "N% left", "resets in …" and T3's even-pace marker. The
picker's provider tooltip gives the tightest window, and a model of a provider whose limit ran out
says "Limit reached".

**Auth is the user's own.** The daemon runs the provider CLIs installed on the machine with the
logins already there, exactly as T3 Code and Conductor do; roll never reads, copies or
relays a provider credential in the clear, and pools none outside an org's own pool on its own
machine (bots.md, "The org's pool"). A provider can instead use an endpoint (a base URL and
a key: CLIProxyAPI, a gateway), set in the daemon config or from roll, where the key is sealed to
the daemon in the browser so roll only ever carries ciphertext ("Endpoints"). A provider's status
(installed, version, logged in, or "via <endpoint>") is reported in `hello` and refreshed on
`provider.refresh`; logging in happens in a terminal on the canvas.

**Probes never hold up the daemon** (T3's provider registry, which starts from its status cache,
`apps/server/src/provider/providerStatusCache.ts`, and refreshes each provider on its own). A probe
can take a while: an ACP agent gets 20 s to answer `initialize`, and one that never does (a broken
or slow CLI on `PATH`) would otherwise hold up every start. So `roll agent up` says `hello` at once,
with each provider on offer as `ProviderInfo.checking`, showing what its last probe found (kept in
`agent.db`, the `settings` table's `provider_probes`) or, with no last probe, not installed with its
login unknown. Every provider is probed on its own in the background, and each probe that answers
sends `hello` again (the frame that already carries `MachineInfo`; a reconnect's `hello` is the newest
info, and probes still running follow on the new link). `machine.configure` probes again without
waiting. `provider.refresh` says `checking` at once and replies once its probes have answered. A
newer probe supersedes an older one still running. A command that reads a provider's status
(delegation: `orchestrator_capabilities`, `delegate_task`) waits for that probe, at most 45 s, and
then goes on with what's known. Starting a session never waits: the provider's own start says
whether it works. An ACP agent on the PATH that doesn't answer `initialize` within 20 s reports
not installed, with the reason as its detail, so nothing delegates to a hung agent until a refresh
finds it answering. The dashboard shows a provider being checked as a quiet shimmering "Checking…",
on the machine card and in machine settings. Code: `agent-host/src/orchestrator/probes.rs`.

### The ACP registry

T3 Code adds agents from the ACP registry (`cdn.agentclientprotocol.com/registry/v1/latest/registry.json`)
as provider instances from its settings (`packages/provider-acp-registry`, `AcpRegistrySupport.ts`;
`AddProviderInstanceDialog.tsx`, `AcpRegistrySearchStep.tsx`). roll does it per machine: a
machine's settings have "Add agent" beside "Check again", and the daemon does all the work. Code:
`agent-host/src/registry.rs` (`registry/{index,archive,packages}.rs`),
`agent-host/src/orchestrator/registry.rs`, `components/agents/add-agent.tsx`, `lib/agents-registry.ts`.

- **Fetching is the daemon's**, never the relay's (it only forwards the commands, which are the
  owner's). The URL is fixed; only the daemon's own `config.toml` can point it elsewhere
  (`[registry] url`; plain HTTP is accepted there, and then for that origin's archives too, for a
  local copy and the tests). The index is read with a 30 s timeout, at most 1 MiB, redirects only on
  the same host, and parsed with T3's bounds: at most 512 agents, ids `^[a-z0-9][a-z0-9._-]*$`,
  versions that can't be `.` or `..` (they name folders), HTTPS URLs without credentials, packages
  pinned to an exact version. An entry that breaks a bound is dropped; the rest stay.
- **`registry.list`** (a query) answers `Reply::Registry { agents, fetched_at, error }`. It reuses a
  fetch for 5 minutes (T3's search); the daemon keeps the last copy at `<home>/acp/registry.json`
  (written to a temporary file, then renamed) and falls back to it when the registry can't be
  reached, with `error` saying why. Each `RegistryAgent` says which distributions suit this machine
  (`kinds`: a binary only for its OS and architecture, Windows on ARM taking x86-64 like T3; `npx`;
  `uvx`), whether it's `installable` (a binary, or npm/uv on the PATH), what vouches for it
  (`integrity`: `sha256` listed, `registry` for an exact package version, `none`), the version the
  daemon `installed`, and the provider that is it already (`offered`): `acp:<id>`, a known agent's
  own name (`github-copilot-cli` → `acp:copilot`, `factory-droid` → `acp:droid`, `grok-build` →
  `acp:grok`, `qwen-code` → `acp:qwen`, `amp-acp` → `acp:amp`, `antigravity-acp` →
  `acp:antigravity`) or a native driver (`opencode`, `opencode-v2` → `opencode`; `pi-acp` → `pi`)
  that is installed. The dashboard shows those as "On this machine" and never installs them twice.
  The other way round, an agent installed from the registry stands for its known name while that
  one isn't installed: `hello` leaves out `acp:grok` once `grok-build` is installed, so the
  machine lists Grok once (back when the registry's copy is removed).
- **Never at probe time.** Only `registry.install` installs; a probe stays `initialize` only (T3's
  registry probe opens a throwaway session; roll's doesn't, as for every ACP agent).
- **`registry.install {agent}`** fetches the registry (an install always does; the kept copy when
  it can't), then uses the first of: the binary for this machine, npx with the machine's own `npm`,
  uvx with its own `uv` (T3's order). One install per agent at a time.
  - A binary is streamed to a temporary folder beside its destination with its SHA-256, at most
    1 GiB and 20 minutes; a listed hash must match. It's unpacked in Rust (no system `tar` or
    `unzip`) by its suffix: `.tar.gz`/`.tgz`, `.tar.bz2`/`.tbz2`, `.zip` (stored or deflated), else
    it is the executable. Only regular files and folders: a symlink, hardlink, device or FIFO, an
    absolute path, a `..`, or an entry listed twice refuses the archive; at most 20,000 entries and
    2 GiB unpacked; files are created new. `cmd` is a relative path (no drive, no `..`), must be a
    regular file inside the folder, and is made executable. The folder is renamed into
    `<home>/acp/tools/<id>/<version>/<target>/` only when all of that holds.
  - A package goes into `<home>/acp/tools/<id>/<version>/npm` (`npm install --global` with
    `npm_config_prefix` there) or `…/python` (`uv tool install` with `UV_TOOL_DIR`/`UV_TOOL_BIN_DIR`
    there): never global. The command is found as T3 finds it (the package's `bin`, the agent's id,
    the package's name).
  - A failure (a hash that doesn't match, a download that fails, an unsafe archive) leaves nothing:
    no files, no entry, no provider. Other versions of the agent are removed after a successful one.
  - `<home>/acp/installed.json` records it (id, the registry's name and version, the command, its
    arguments and the registry's variables, when), and the provider `acp:<id>` is added to the
    running daemon (`Host::add_provider`: configured, probed in the background, `hello` at once with
    `checking`). It replies once all of that is done. The next start offers it too
    (`registry::acp_providers`: `config.toml`'s `[[acp]]` first, then installed agents, then known
    agents on the PATH; a configured `[[acp]]` of the same name wins). `MachineConfig.registry`
    lists the installed agents, so their cards in the settings get "Remove" (unset: a daemon that
    can't install, and the panel is read-only).
  - The relay waits 30 s for a reply; a longer install answers `timeout`, and the dashboard sends
    the same command id again: the daemon runs a command id once, so the retry waits for the same
    install and gets its reply.
- **`registry.remove {agent}`** is refused while a thread on it runs; its idle sessions close, the
  provider goes, then its entry and its folder.
- **Credentials: never.** The registry's variables are configuration (`AUGMENT_DISABLE_AUTO_UPDATE`);
  any name `is_credential_env` flags is dropped when the index is parsed and when `installed.json`
  is read. An installed agent signs in as any ACP agent does, in a terminal or through an endpoint.
- **The dashboard** (`add-agent.tsx`): a popover from "Add agent" (glass, scaling from its trigger)
  with T3's search and rows: the registry's icon (only from `https://cdn.agentclientprotocol.com/`,
  recoloured to the text's colour with T3's SVG filter; the registry's mark otherwise), name, one
  line of description, version, "About", and Install / Installing… / Installed / Update / On this
  machine / Needs npm / Needs uv / Not for this machine. Errors show under their row. The demo's
  daemons list a dozen real agents and install one after a short "Installing…".

## Turns: queue, steer, compact, subagents, plans

How a conversation moves while an agent works, as T3 Code does it (its orchestration-v2
`CommandPolicy.ts`, `Orchestrator.ts` queue handling, the adapters' compaction and subagent
mapping, and the web's `QueuedRunsControl.tsx`, `ContextWindowMeter.tsx`, `V2LifecycleRow.tsx`,
`ProviderSubagentBar.tsx`, `ProposedPlanCard.tsx`, `proposedPlan.ts`).

- **Attachments.** Paste files or screenshots with ⌘V or Ctrl+V, drop them or choose them with
  the paperclip. A file appears at the cursor or replaces a selection. Typing continues after it.
  The editor uses a native textarea for plain text and a flat ProseMirror document of text and
  file references once a file is attached. It saves only the plain text of unsent drafts in the
  browser. A copied path stays text. A message takes up to 32 files, 5 MiB each and 10 MiB in total.
  The queue has the same 10 MiB budget because it travels in one relay frame. A message can
  consist of files alone.
  A machine with `file_attachments` in its hello accepts files beyond images. Older machines
  keep image paste for models that support it. The daemon keeps the bytes in `attachments` so
  a shared transcript can omit them. On the way to a provider, the daemon puts a numbered
  reference to each file in its place in the prompt. This distinguishes even two screenshots
  with the same name. It passes supported images and Claude PDFs through natively. Small UTF-8 files go as named text in the provider's input
  (48 KiB combined). Larger or binary files get private temporary paths on the agent machine
  for the duration of the run. The provider needs file access to read those paths.
- **Queue and steer.** While a run goes, Enter steers it and ⌘/Ctrl+Enter queues (the owner's
  "While a run is going" swaps the two, T3's `followUpBehavior`; with ⌘Enter to send, ⌘⇧Enter
  is the opposite for one message). Queued messages sit on top of the composer (`queue.tsx`):
  three, then "Show all N queued"; each can be sent now (`message.promote`: into the running turn,
  T3's promote-to-steer; on a stopped thread, as the next run, after which the rest drains, T3's
  `queued-run.start`), edited in the composer (`message.edit`; the row says "Editing in the
  composer", the button "Update queued message", Escape gives the draft back; ⌥↑ edits the last
  one), removed, or moved (drag a row, or ⌥↑/⌥↓ on it: `message.reorder`; T3 has reorder only in
  its MCP tools). ⌘⇧Enter with nothing typed sends the first queued message into the turn. A
  stopped or failed run holds the queue, and a restart keeps it held (the thread's `queued`
  persists): the panel says "Queue paused" with Resume, the empty send button is "Resume thread",
  and a new message starts at once with the queue resuming after it. All of this was checked
  against T3's rules on a real stack (rolld and `roll agent up` with the fake provider: queue,
  edit, reorder, remove, refusals, a daemon restart with a parked run, drain, Stop holding the
  queue, Send now both ways, steer); the one difference is on failure, where roll holds the
  queue whatever failed and T3 lets a validation error or another provider's run through.
- **Messages.** A sent message has T3's "Edit from here" (`useTimelineRewind.ts`): after asking,
  the thread goes back to the checkpoint before it (`checkpoint.rollback`: the files, and the
  conversation where the provider can) and the message comes back in the composer, appended to
  what's typed, files too (`lib/agents-compose.ts`); not while the thread runs, and not without a
  checkpoint (a project outside git). Copy, and Fork on a finished run, are T3's; T3 has no retry
  either (Resume continues a stopped thread). T3's rollback without restoring files isn't
  offered: a checkpoint is the files.
- **Compaction.** Claude Code and Codex compact on their own as the context fills; both also
  compact on request (`Capabilities.compact`). A message of exactly `/compact` runs as a
  compaction, a run of its own (T3's `compactThread`): Codex `thread/compact/start` (the turn it
  starts is adopted as ours), Claude `/compact` as the turn's input (its result text is no reply),
  Pi its `compact` command (`/compact <instructions>` passes them on).
  A compaction can't be steered: a steer sent to it queues, and Send now refuses. Every compaction
  is a `NodeBody::Compaction` row (T3's `compaction` item: Claude's `status: compacting`,
  `compact_result`, `compact_boundary` with `pre_tokens`/`post_tokens`; Codex's
  `contextCompaction` item; ACP's `compaction_update`), with the context before and after: the
  provider's counts where it gives them, else the thread's context when it started and the next
  report after it. The transcript shows it as T3's separator ("Compacting context", "Context
  compacted 182k → 41k tokens", "Context compaction failed · why"); the context meter drops and,
  in the composer, opens on hover with "Compact context" and "Context compacts automatically when
  needed"; `/compact` is in the slash menu.
- **Auto-compact and idle compaction** (T3's Claude instance settings and `IdleCompaction*`;
  machine settings, "Machine settings"). Codex has neither knob in T3, so neither does roll.
  - *Auto-compact after* (Claude's `autoCompactWindow`, 100,000 to 1,000,000 tokens, empty for
    Claude's default) goes into the CLI's `--settings`. Claude compacts 33,000 tokens short of it
    and caps it at the model's window, so the context report carries `auto_compact_at` only below
    the window, and the meter says "Compacts automatically at about 267,000 tokens."
  - The context report also carries the prompt cache's lifetime, `cache_ttl_ms`, from the
    request's `cache_creation` (an hour for 1-hour entries, as on subscriptions; five minutes for
    5-minute ones, as on API keys; unknown when the request was served whole from the cache).
  - *Compact idle threads*: on the machine (default "When you return"), and per provider over it
    ("Use default"), for conversations over 200,000 tokens. **When you return** (the default):
    once a conversation has been idle since its last run for longer than its cache lives (Claude
    without a reported lifetime: 70 minutes), the composer's button reads "Compact and send"
    ("Summarize 312k tokens of history, then send"): it sends `/compact`, then the message, queued
    behind it. **Before the cache expires** (beta): the daemon (`orchestrator/idle.rs`) keeps a
    timer per thread from each completed run and, two minutes before the cache expires, compacts
    the thread by itself if nothing changed (the same newest run, idle, nothing waiting or queued,
    not settled, snoozed or archived, still the run's provider, which compacts); the run is marked
    `idle_compaction`, shows no message of the person's, and its row reads "Context automatically
    compacted before cache expiry". A compaction is never compacted again. Timers live in memory,
    as in T3: a restart drops them. **Never** does neither.
- **Subagents.** Claude's Agent (or Task) tool, Codex's collab agents and roll's delegated threads
  are `subagent` nodes; Claude's `task_progress` fills `progress` while one runs, and the Agent
  call's (Codex's collab call's) `model` is kept. In the transcript each is T3's row: an avatar
  with a status dot, what it was asked, what it's doing now or its answer, a live timer and a
  chevron; several started together sit under "N subagents · k running". A provider's subagent
  opens its own transcript in place of the conversation (what it was asked, its steps and words,
  its answer), with T3's bar instead of the composer (the agent and model, "Working 1m 5s" or
  "Completed in 34s", "Runs on its own", Open parent; Escape goes back). A delegated thread opens
  as the thread it is, and its composer says who delegated it with Open parent. Pinned cards,
  which have no subagent view, open a provider's subagent inline under its row.
- **Plans.** `interactionMode: plan` reaches Claude as `--permission-mode plan` and Codex as its
  collaboration mode `plan` (ACP: an agent's `plan`/`architect` mode). The plan is T3's card:
  "Plan", its title (the first heading), a menu to copy it, download it or save it to the
  workspace, long ones folded; it stays out of the "Worked for" fold. "Save to workspace" is T3's:
  a path relative to the thread's folder (its worktree, else the project's), the title as the file
  name by default, written with `fs.write` (folders made, never out of the workspace or through a
  symlink, an existing file replaced, 1 MiB at most; the owner's only). A plan is ready (`lib/agents-plan.ts` `readyPlan`) when the
  newest run ended with one in plan mode (Codex, ACP) or Claude asks to leave plan mode with it
  (its ExitPlanMode is an approval with `action: plan`; T3 denies that tool and captures the plan
  instead, roll keeps it pending so Claude goes on in the same turn when accepted). Then the
  composer says "Plan ready · title", the header pill says so, and the button is T3's split pill:
  Implement (Claude: accept; otherwise switch the thread to build mode and send T3's
  `PLEASE IMPLEMENT THIS PLAN:` prompt), "Implement in a new thread" (a thread in build mode on
  the same project, provider, model and permissions, with its own worktree if this one has one,
  started with that prompt and opened; a pending approval is cancelled first), or, once something
  is typed, Refine (Claude: decline with the words; otherwise send them in plan mode). Shift+Tab,
  the Build/Plan chip, and `/plan` and `/default` switch the mode. Todo lists stay quiet rows
  ("Tasks 2/3 · current"). Not done: T3's "Save to workspace".

## Delegation (roll's orchestrator MCP)

Agents delegate work to subagents that are ordinary roll threads, so they show up on the canvas
under their parent and can run on any provider the machine has. It is T3 Code's orchestrator MCP
server (`docs/orchestration-v2/orchestrator-mcp-server.md` there), ported in
`crates/agent-host/src/mcp/` (the server and the tools) and
`crates/agent-host/src/orchestrator/tasks.rs` (what the tools do).

- **Server.** `Host::open` starts one Streamable HTTP MCP server on the IPv4 loopback address
  and a free port (`POST /mcp`, JSON responses, no SSE stream). Every provider session gets it
  in `SessionConfig.mcp` as server `roll` with its thread's bearer token (`rlx_…`, memory only).
  The token never goes on a command line, which every user on the machine can read (`ps`):
  Claude Code gets its `--mcp-config` as a path to a 0600 file in a 0700 directory of its own
  under the temp directory, removed when the session closes.
  A token names one thread: it sees and controls only the tasks that thread delegated and their
  descendants (anything else is `task_not_found`), and it stops working when the thread is
  deleted.
- **Tools.** `delegate_task`, `task_status`, `task_wait`, `task_cancel`, `task_send` (a follow-up
  message to the subagent, `queue` or `steer`), `list_tasks` and `orchestrator_capabilities`.
  Refusals are tool results with `isError` and `{error: {code, message}}` (T3's codes:
  `parent_not_active`, `provider_unavailable`, `model_unavailable`,
  `runtime_mode_escalation_denied`, `interaction_mode_escalation_denied`, `task_not_found`, plus
  roll's `depth_exceeded` and `too_many_tasks`).
- **A task** is a child thread with lineage `subagent` (parent = the caller, root, `from_run` =
  the caller's running run) and a `subagent` node in that run with `child` set; the node's id is
  the task id. The child gets only the task as its first message (no history), the caller's
  project and checkout (or its own worktree from the caller's HEAD with `worktree: true`), and
  the caller's provider, model and modes unless the call names others. Modes may only narrow
  (`ask` < `auto_edit` < `full_access`, `plan` < `default`). Delegating needs a running turn.
- **The node follows the child**: `running`, `waiting` while the child waits on an approval or
  question, then `completed`/`failed`/`interrupted` with `result` = the child's final answer (the
  last top-level message of its newest run, or a failed run's error). Child approvals and
  questions are ordinary `Request`s on the child thread, answered on the canvas; they never
  surface on the parent.
- **Sync** (`mode: "sync"`) waits for the result, at most `timeout_ms` (10 min default, 60 max);
  a pending request in the child ends the wait (`pending_request`), a timeout returns
  `wait_timed_out` and leaves the task running, and the wait ends when the caller's run ends.
  **Async** (the default) returns at once. Each child run's result reaches the parent once: as
  the answer of a sync call, `task_wait` or `task_status`, or else as a wake (T3's completion
  delivery). A wake starts a run on an idle parent whose prompt is
  `Delegated task <id> (<title>) [<status>]:\n<result>`; on a busy parent it is a message queued
  behind the active run, and results that finish meanwhile join that message (16 KB of results
  inline, then a pointer to `task_status`). A result the parent reads first is taken out of the
  queued wake. A parent whose queue is held (it was stopped) keeps the wake queued.
  The wake's run (or queued message) says which tasks it delivers (`Run.delivers`,
  `QueuedMessage.delivers`), so the conversation, the card and the queue show "Delegated task
  finished · <titles>" with the results under it, never as the user's words, and a queued wake
  can't be edited in the composer (T3's `delegated_task` notification).
- **Stopping.** `task_cancel` interrupts the child and everything it delegated. `run.interrupt`
  on a thread does the same for every task it delegated (T3's Stop). With a `run` id, it
  leaves the thread and its tasks alone if that run already ended. Cancelled tasks report
  `cancelled` and wake nobody. Deleting a thread stops its tasks first.
- **Limits** (`[delegation]` in the daemon's `config.toml`): `max_depth` (3; a user's thread is
  depth 0) and `max_children` (6 unfinished tasks per thread). A provider must be installed and
  logged in, and a model must be one it lists.
- Tasks survive as records: the node and the child thread. Who is waiting and which results were
  delivered is memory only; a restart interrupts every run anyway.
- **Instructions** (T3's `orchestrationInstructions.ts`; `orchestrator/instructions.rs`). Every
  session is told how delegation works (Claude: `--append-system-prompt`; Codex:
  `additionalContext`; ACP: in front of its first prompt): when to use `delegate_task` rather than
  its own subagent tool, `orchestrator_capabilities` first, end the turn instead of polling. A
  delegated thread is also told it is a subagent: do the work itself and report back. The text only
  depends on what the thread is, so it never breaks a provider's prompt cache.
- **Orchestrators** ("Orchestrate" in the command palette and the canvas's prompt bar).
  `thread.create {orchestrator: true}` starts a thread whose prompt is a goal for agents
  (`Thread.orchestrator`; a fork of one is one too). Its sessions are told to look at the project,
  plan, tell the user the plan, hand each part to a subagent (`worktree: true` for parts that edit
  files), end the turn, check each result as it wakes it, and sum up at the end. Nothing else
  differs: it is an ordinary thread with the same MCP, limits and modes, its run records only the
  user's goal, and its tasks are ordinary subagents on the canvas under it. T3 has no such role
  (its threads delegate when the user asks them to); roll adds it so a goal typed outside any
  conversation becomes agents on the canvas.
- **A bot's agents** (docs/code/bots.md §5.13). A roll bot's turn (`bot.start`) runs with roll
  code's MCP as `roll`, and, when `bot.start.agents` isn't 0, this server beside it as `agents`
  (`mcp::BOT_SERVER_NAME`). Its tasks are bounded tighter than a user's: at most `agents` live at
  once (and `BOT_AGENTS_MAX` = 4), depth 1 (a child can't delegate: `no_agents`), only the
  bot's provider (`provider_unavailable`), and a lead's turn gets none (`no_agents`). A child runs
  with no MCP servers (no roll token, no orchestrator), the bot's isolation and, on an org's pool,
  the turn's pool endpoint (`Private.bot_child`); its results never wake the bot's thread, and the
  daemon stops them when the bot's run ends (`Tasks::stop_later` from `finish_run`).
- **Private threads.** `Thread.private_to` (an owner id; `bot.start.private_to` sets it, a fork and
  a subagent copy it) marks a chat's thread and its children as one person's. The relay stores it
  with every record of the thread (`agent_entities.private_to`) and gives those records, their
  events and shares only to that person (and the operator): an org's token, its other admins and
  every bot get nothing, and a command or share naming the thread, or a terminal opened in it, is
  a 404. What's written live asks the same question (`agents/reads.rs`), of the machine that wrote it,
  and again while a stream is open: at the next word once a thread turns private, and within 10
  seconds for a reader who left the org, or a roll code token or a bot's that's gone: nothing more
  goes to them. The stream itself is ended by the gate (docs/permissions.md, "What's open asks
  again"), within about a minute, as it is for somebody who signed out, for a scoped token that was
  revoked or rotated, and for somebody who isn't roll's admin any more. A share or a claim names no
  machine, so it's a 404 when any machine has that thread as somebody else's. The daemon's own
  store and the machine's disk are the machine owner's as before.
- **Tested end to end** without a model: `ROLL_AGENT_FAKE=1 roll agent up` also offers
  `orchestrate` (`provider::fake::Script::Orchestrate`), a fake orchestrator model that calls this
  server over HTTP as Codex or Claude would (`orchestrator_capabilities`, then an async
  `delegate_task` per part), ends its turn, and sums up once both parts' results have woken it.
  `scripts/agents-e2e.mjs` drives it through rolld and the relay.

## Machines, login and tokens

- `roll agent login` starts a device login: `POST /v1/code/agents/login` (with the machine's
  hostname and OS) returns a `device_code` and a short `user_code`; the user opens
  `/dashboard/agents/connect?code=…` (signed in), which looks the login up and asks "Approve
  ada-mbp (macOS)?"; the CLI's poll then receives a machine token `rlm_…` and stores it in
  `~/.config/roll/agent.json` (0600). Anyone may start a login, so at most 20 wait per client
  address (an IPv6 /64; 429 past that), and when 10,000 wait in all the oldest pending one of the
  address with the most makes room: a flood from one address, or many, never locks out a user
  whose login is the only one from theirs. The dashboard can also mint one directly ("Add machine"),
  which `roll agent login --machine-token rlm_…` (or `ROLL_AGENT_TOKEN`) saves the same way after
  asking roll which machine it is (`GET /v1/code/agents/connect` without an upgrade).
- Installing: `curl -fsSL https://roll.sh/install.sh | sh` (`apps/dashboard/public/install.sh`)
  installs the `roll` CLI from the GitHub releases of roll-sh/roll into `~/.local/bin`, checking
  its SHA-256. Releases are built by `.github/workflows/release-cli.yml` on a `cli-v*` tag (Linux
  and macOS, x86_64 and aarch64), and say the tag's version (`agent_proto::VERSION`): in
  `roll --version` and on the machine's page. Any other build says the workspace's.
- **Updating** a computer is the same line again. A running agent keeps the roll it started with
  until it restarts, so what's running isn't stopped: `roll agent service install` restarts one in
  the background, and one in a terminal is stopped and started again. install.sh says so. A
  sandbox isn't updated this way: its image is built from main (`agent-image.yml`).
- **Connect your computer** (the Add a machine dialog) is one command to paste:
  `curl -fsSL https://roll.sh/install.sh | sh -s -- rli_… [--api …]` (Windows:
  `$env:ROLL_AGENT_CODE="rli_…"; irm https://roll.sh/install.ps1 | iex`, which runs the same in WSL,
  since the daemon runs on Linux and macOS, and adds a per-user logon task that keeps that WSL
  distribution running). Opening the dialog makes the code at once (`POST …/install-codes`): a
  device login made already approved by the owner, for a machine id chosen then, good once for 15
  minutes and stored as sha256 only. Only this short-lived code ever sits in shell history or `ps`,
  never the `rlm_` token. install.sh installs roll, then `roll agent login` exchanges the code (in
  its environment, `ROLL_AGENT_CODE`, never an argument) with one `POST login/poll` for that
  machine and its token (kept in `agent.json` as any login), then `roll agent service install`
  starts the agent in the background. The dialog watches the stream for the code's machine: once
  it's online it says "<name> is connected" and opens it. A new login on a computer removes the
  machine of its previous one from roll. The manual steps and the device code stay folded under
  it.
- `roll agent service install|uninstall|status` (`crates/roll-cli/src/agent/service.rs`) runs
  `roll agent up` as a service of the user, no root: a launchd LaunchAgent
  (`~/Library/LaunchAgents/sh.roll.agent.plist`, RunAtLoad, restarted when it fails, logs in
  `~/Library/Logs/roll/agent.log`) or a systemd user unit (`~/.config/systemd/user/roll-agent.service`,
  `Restart=on-failure`, enabled, with `loginctl enable-linger` asked for so it starts at boot, and a
  note when that isn't allowed). The unit runs the binary's absolute path with only `PATH`, roll's
  own path overrides and `ROLL_AGENT_SERVICE=1` in its environment: the token stays in
  `agent.json`. Under it, a machine removed from roll (or replaced by another `up`) stops `up`
  cleanly, so the service doesn't restart it again and again; at a terminal, `up` refuses while the
  service is installed (two would take the link from each other). Installing again rewrites the
  unit and restarts it; `roll agent logout` removes it first. Windows has no daemon: `roll agent
  service` there says to use WSL.
- `ROLL_AGENT_FAKE=1 roll agent up` is for tests only: the daemon offers the scripted providers
  of `agent_host::provider::fake` instead of the real ones (`pnpm test:agents`).
- Machine tokens are stored as sha256 only, looked up on every connect (never cached), and only
  open `/v1/code/agents/connect` (`GET` the link; `DELETE` revokes the machine itself, for
  `roll agent logout`). Revoking a machine closes its link at once. Disabling the person's account,
  or an admin cutting them off (docs/permissions.md, "Cutting a person off"), revokes every machine
  of theirs the same way (`Code::suspend_owner`): the link drops and the `rlm_` token and its
  `rlg_` grants stop; the daemon and its local data stay on the machine.
- Commands need `Code::owns` on the owner, and an agent token (`agent:<name>`) only drives
  threads, so agents can orchestrate agents without being able to reach past a thread's work
  (`code-control/src/agents/policy.rs`, one function for the routes and the MCP tools that
  replay them):
  - Agents may start threads (`auto_edit` by default, or `ask`), configure them
    (modes only go down: `ask` < `auto_edit` < `full_access`, `plan` < `default`, against the
    thread as the relay mirrors it), fork, message, interrupt, archive and publish them, and read
    their state, diffs, status and files inside a project.
  - The one exception: a bot's trusted turn (attended, in its person's chat, nothing untrusted in
    it) on the bot's own sandbox starts threads in `full_access` by
    default and may set any runtime mode there, and its own `bot.start` thread runs in it too
    (docs/code/bots.md, "Its own sandbox"). The relay decides it from its records
    (`policy::full_access`), never from the daemon; anywhere else, for an unattended or untrusted
    turn, and for every other agent token, the rule above holds.
  - Terminals, files outside a project (`fs.list` without one), writing files (`fs.write`),
    answering a thread's approvals
    and questions (an agent could approve itself), adding, changing (`project.update`,
    `project.pull`) or removing projects (also `POST …/projects`), deleting threads, rollbacks and
    `provider.refresh` need `Code::manages`, as do adding, renaming or revoking machines,
    sandboxes and shares. In an admin's direct signed-in chat the bot can read sandbox status
    and costs, and put a proposed change to that admin. It never approves its own request.
  - Why the relay and not the daemon: agent tokens are the relay's idea (the daemon sees only a
    `by`), and the relay is the one place every command passes. Delegated subagents (the
    daemon's orchestrator MCP) already only narrow modes.

## Shares

The owner can share a thread as a read-only link, `https://roll.sh/agents/s/<id>`: "the agent IDE
people will share". Sharing freezes a copy of the thread's records from the relay's mirror (and,
optionally, of the subagent threads it delegated to), so the link shows the run as it was, not
what happens after. Terminals, attachments' bytes, queued messages and a project's repo and git
state (`Project.repo`, `Project.git`: a private repo's name, a remote's credentials) are left
out. In every string the machine's home directory (from its `hello`), and anything that looks
like `/home/<user>`, `/Users/<user>` or `/root`, is written `~` wherever it appears, and
credentials that look like what they are become `<prefix>[redacted]`: roll's `rlm_`, `rlg_`,
`rlc_`, `rlx_`, `rla_` and `rld_` tokens, GitHub's (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
`github_pat_`), `sk-` keys, Stripe's `sk_live_`/`sk_test_`/`rk_live_`, Slack's `xox?-`, AWS
`AKIA`/`ASIA` key ids, whatever follows `Bearer` or `Basic`, and a URL's userinfo
(`share.rs`, `secrets` and `tilde`). It is a best effort for what a share shows, not a promise
that no secret can be in it: the owner chooses what to share. The page is the canvas in read-only mode with **replay**: a timeline
rebuilt from the records' timestamps (threads appear, nodes start, text streams, the accent pulse
while a run is going), a play button and speed, and the final frame at once with reduced motion.
A share has no daemon to ask for a git diff, so its conversation's **Diff** is built from the
records (`editsDiff` in `lib/agents-replay.ts`): every file its edit tools touched, each edit's
hunks after the one before, per run or the whole thread, failed edits and rolled-back runs left
out; it follows the replay. The button shows only when the agent edited something.
Revoking a share removes it; nothing else does. Routes are in docs/code/http-api.md ("Shares").

## Agents in roll code

The canvas and the code live in the same place: a project can be a checkout of one of the
owner's roll code repos, a thread's work is published as a roll code change, and what happens to
that change (checks, reviews, the merge queue, landing) shows on the thread. The relay side is
`crates/code-control/src/agents/code.rs`.

- **Machine identity for code: per-command grants.** A machine token (`rlm_…`) only opens the
  relay link; it never opens git or the API. When a command needs a repo (`project.add` with
  `clone`, a new worktree or `thread.publish` in a roll code project), the relay mints a **grant** and sends it in
  that command's frame (`RelayFrame::Command.grant`, `agent_proto::CodeGrant`): a token
  (`rlg_…`, kept as sha256 in `agent_grants`) for that one repository and that machine, valid ten
  minutes. It opens git smart HTTP and the clone snapshot for that repo only, acts as
  `agent:<machine name>` on a push and is refused by other API routes (401).
  While the repo's default branch is broken, the grant also names its last green commit (`start`),
  and a new worktree starts there instead of at the head ([proofs.md](proofs.md#green)).
  It is looked up on every request,
  so revoking the machine ends it at once. The daemon passes it to git in the environment of that
  one process (`GIT_CONFIG_*` `http.extraHeader`), never in a remote URL, a config file or the
  command line, and forgets it after. That process runs no hooks (`core.hooksPath=/dev/null`: not
  the repo's, the user's or a clone template's) and no fsmonitor, so nothing it would start can
  read the grant.
  - What it may push is one ref. A clone's grant only fetches. A publish's grant pushes
    `refs/heads/<the thread's worktree branch>` (as the relay mirrors the thread), create or
    update, nothing else: not the default branch, another branch or a tag, and never a delete.
    That one ref is all roll code needs: pushing a branch opens or revises its change. The git
    adapter checks every ref of a push against the grant (`git.rs`, `receive`; an atomic push
    with a ref outside it pushes nothing). A thread without a worktree gets no grant, and one
    whose branch is the repo's default branch is refused (400). The one exception is **the first
    commit** (below): a grant that names an empty repo's default branch, which it pushes only as a
    create while that branch is still absent (`git.rs` checks again at push time).
  - A grant never exceeds the command's sender: a clone (or a pull) needs read access, a publish
    needs `check_write`, and nothing in it ever needs `manages`. A bot's turn acts at the least of
    its own, its asker's and its person's rights (`BotCaller`), never more.
  - **Another owner's repos.** Like a laptop cloning its person's org's repos on GitHub, a
    person's own machine works on any repo that person reaches, not only its owner's: ada's own
    machine clones `roll/roll` (to `<clone dir>/roll/roll`) when she reads it, and publishes to it
    when she may write it. Only on the person's own machine, for that person: the command's sender
    is the machine's owner, signed in (or their roll token), or a bot's turn on their machine (its
    asker or its person is the machine's owner, as for `bots.md` §6.2). Never on a machine others
    share: a member of acme driving one of acme's machines can't clone beta's repo onto it (acme's
    other members would read it there), nor get a grant on it from Pull when that machine's daemon
    says one of its projects is beta's repo (400). The operator (an admin's session, the admin
    token, an open daemon, or a bot's turn the operator started) reaches what it always did, on
    every machine. An org's own token, or an `rlc_` token of an owner that is no person, gets the
    machine's owner's repos only (400).
  - **Checked again on every use.** A grant records whose rights it stands on
    (`agent_grants.via`: the person's `own_…`, a bot's turn's asker, or `operator`), and every git
    request with it checks again, as minting did:
    - on another owner's repo, that it stands on the machine's owner (or, for a bot's turn, the
      machine's owner is its asker or its person) or the operator, that the person still reads
      the repo (and may write it, for a push), and that the repo's org still lets members'
      machines in. A member removed, a base permission lowered or the setting turned off ends it
      at once, as revoking the machine does. One that names nobody is refused: the repo moved
      away from the machine's owner since it was made.
    - a bot's turn's grant, on any repo: the bot as it is now (`BotCaller`: its own access, its
      asker's rights and a personal bot's person's) still reads it (writes it, for a push), so a
      bot deleted, its access taken back or its person's access lost ends its grants at once.
  - **Auto-pull of another owner's repo** follows only what a command someone sent granted on that
    machine. Minting such a grant records (machine, repo, whose rights) durably
    (`agent_repo_grants`), cleared when the machine's last project naming the repo is removed or
    the machine is. Auto-pull asks for another owner's repo only where that record is, standing on
    the machine's person (who reads the repo now) or on the operator when theirs was the command;
    a project the daemon only says is that repo is never pulled, so a stolen machine token reaches
    nothing the person didn't open there. The machine's owner's own repos auto-pull as before.
  - **An org can keep its repos to its own machines.** Its setting "Members' own machines"
    (`member_machines`, docs/orgs.md, default on) decides whether a machine that isn't the org's
    (a member's laptop or sandbox) gets grants for the org's repos. Off, only the org's own
    machines and sandboxes do; anything else is 403 `member_machines` ("roll keeps its repos to its
    own machines, and laptop is ada's. An admin of roll can let members' own machines work on its
    repos in the org's settings"), at grant time and on every use of a grant made before. The
    operator's command is refused too: the setting is the org's.
  - Why not let machine tokens open git as `agent:<machine name>` on all the owner's repos? A
    machine token is long-lived and sits on disk on a laptop; a grant is scoped to the repo the
    user just asked about, lives minutes, and is only in memory. The relay already sees every
    command, so it is the one place that knows which repo is needed and who asked.
- **Cloning.** `project.add {path, clone: {owner, repo}}` clones into `path` (absolute), into
  `<clone dir>/<owner>/<repo>` when `path` is empty, or under the clone dir when it is relative
  (`..` refused). The clone dir is `[code] clone_dir` in the daemon's config, else `~/roll`. An
  existing complete checkout of the same repo at the path is kept; any other non-empty directory
  is refused. The clone is made in a temporary directory next to the path and moved into place
  once complete, so a failed or killed clone leaves nothing there. It goes on as long as git
  reports progress (two minutes without any give up). The project records `repo`.
  Both foreground and background clones try the [indexed checkout](architecture.md#indexed-checkouts)
  for the default branch. The project in the machine's persistent home holds the Git objects.
  Each new thread worktree fetches with a fresh read grant and shares that database. The fetch
  updates remote-tracking refs only, leaving edits in the project and other worktrees alone.
  A bot starting on an existing change can fetch its branch on demand.
  The dashboard asks for `background: true`. The daemon stores the project with
  `clone_status.status = "cloning"` before replying, then mirrors the receiving percentage
  up to four times a second. On fallback it fetches depth one, clears the status after the
  checkout is installed, and fetches the remaining default branch history using the same grant. A failed transfer or a
  restart before checkout leaves a failed project. Adding it again with a fresh command id
  retries. Local commands need no credentials to read the files. If the second fetch fails
  the checkout stays shallow.
  By default callers such as bots and automations wait for a full checkout. The command's
  30 s reply wait may run out on a big clone; the daemon finishes anyway and a retry with the
  same id gets its receipt. A clone or push that fails on the way (the network, the server, no
  progress) is `internal` and leaves no receipt, so a retry with the same id runs again; a
  refusal (the path is taken, no grant) is that id's answer for good.
- Projects report `git.remote` without credentials, a query or a fragment
  (`https://ada:ghp_…@github.com/ada/app.git` is `https://github.com/ada/app.git`).
- **Starting a repo from the canvas.** `POST /v1/code/agents/{owner}/machines/{machine}/projects
  {id, repo: {name, description?, visibility?}, path?, name?, background?}` creates the repo through
  `POST /v1/code/repos` on the caller's behalf (a 409 means a retry, or a repo of that name: it is
  cloned as it is), lands a first commit (a README) when the repo has no history, so worktrees and
  publishing work at once, and sends `project.add` with `clone`, answering its `Reply`. MCP:
  `create_agent_project`.
- **Publishing.** `thread.publish` commits the thread's worktree on its branch. In a roll code
  project the daemon pushes the branch to the grant's URL: roll code's git adapter opens the
  branch's change (or revises it), exactly as for any `git push`. The relay then reads that change
  (`change_by_branch`) and fills `Published.change` and `url`. With `land: true` the relay calls
  `POST /v1/code/changes/{id}/land` with the sender's own token: on a `queue` repo that enqueues it
  (the queue lands it once tested), otherwise it lands through `Code::blockers`. Nothing goes
  around the rules; the answer is `Published.landing {status: landed | queued | blocked |
  conflict | failed, message, blockers}`, a result, never an error. A project that isn't a roll
  code repo pushes to `origin` as before (and refuses `land`).
- **When roll is down.** A publish's grant for a GitHub-connected repo names its GitHub side
  (`CodeGrant.github`: owner, repo, web URL, default branch; never a credential). If the push to
  roll fails on the way (`git::Network`), the daemon pushes the thread's branch to GitHub and
  opens a pull request with the user's own GitHub credentials on the machine
  (`agent_host::github`: `GH_TOKEN`/`GITHUB_TOKEN`, `gh auth token`, or git's credential helper;
  a header in that one git process's environment, never relayed, stored or logged). The default
  branch is never pushed. The reply is `Published` with the pull request's `url` and, with `land`,
  `landing: queued` ("queued on GitHub as pull request #N"); the relay leaves the daemon's
  landing alone. The daemon keeps it with the thread in `agent.db` (`github_queued`) until a
  publish reaches roll: roll ingests the pull request as the branch's change (webhook or
  reconcile), and publishing again links it and lands it through roll's rules.
- **The first commit.** A repository with no commits has nothing to branch a worktree from, so its
  threads work in the project folder (`thread.create`). Publishing one of them is the repo's first
  commit, the way T3's local-mode commit and push works: the daemon commits the folder's files on
  the folder's branch and pushes it as the branch the grant names (`CodeGrant.branch`), whatever
  the clone called its unborn branch. Any other project pushes the folder's branch to `origin`.
  The relay grants it only while the thread's folder has no commit (`Project.git.head` is null),
  the thread works in it (`cwd` is the project's path), and the repo's default branch is absent; a
  repo that has commits by then is a 400 ("… has commits now: pull the project, then fork this
  thread into a worktree"). The grant names the default branch itself when a push could land
  there directly: it lands as it is (the same commit id, so the folder's branch is the repo's) and
  the answer's `landing` is `landed` whatever `land` said. When nothing lands on the default branch
  directly (a `queue` repo, or a repo that requires reviews), it names `roll/first-commit`
  instead: the push opens a change like any branch and `land` works as for any publish (queued, or
  blocked until it's reviewed). The project's `git` is read again after it, and the thread's next
  publish forks it into a worktree like any thread in a project folder. Another thread busy in the
  same folder makes it a `conflict`. The dashboard says "<repo> has no commits yet" and offers
  "Publish the first commit" (no land toggle: it lands when it can).
- **The change on the thread.** `Thread.change {repo, number, status, url, detail}` and
  `Thread.work {id, repo, number, title}` are the relay's, not the daemon's: they are kept in
  `agent_links` and merged over every thread record the daemon sends (daemons leave them unset),
  so the canvas sees roll code's view even while the machine is offline. `status` is one of
  `checking`, `failing`, `blocked`, `ready`, `queued`, `landed`, `conflict`, `closed`.
  - **Following.** The node serving an owner's agents re-reads every unsettled linked change from
    the changes table, the durable record that checks, statuses, reviews, the merge queue and
    landings all write. Commits and the event feed wake the follower. It also checks every
    45 seconds, every second while keeping a claim alive, and before each `/state` snapshot. A changed status re-stamps the thread record under a new cursor, so it reaches
    streams like any other change. Landed and closed changes stop being followed.
- **Work items.** `POST /v1/code/agents/{owner}/threads/{thread}/work {work? | repo, labels?,
  lease_s?, agent?}`: the thread takes `work` (`wi_…` or `owner/repo#N`, read through the API),
  or claims the next open item of `repo` through `POST …/work/claim` (as `agent`, default the
  caller's agent or `agent:<machine name>`); 204 when there's none. The item must be in one of the
  owner's repos. `DELETE` lets go of it (the claim stays the claimant's to release). MCP:
  `claim_agent_work`.
  - **The claim stays alive while the thread works.** The node serving the owner's agents renews
    the claim the item had when the thread took it (by its lease length, once half of it is left)
    while the thread works: busy, or idle for under ten minutes by the relay's clock, not
    archived, and its machine connected. A renewal only extends a claim its claimant still holds
    (one conditional update), so it never revives a lapsed, released or taken-over claim. When
    the thread stops working the lease runs out like any other, and the item goes back to `open`.
  - **Publishing does the item.** `thread.publish` links the branch's change to the thread's item
    (`PATCH /v1/code/changes/{id} {work_item}` as the sender), as if the change had been opened
    with it: the item moves to `review`, and landing the change marks it `done`.

## Project settings

A project keeps settings of its own (`Project.settings`), T3 Code's per-project settings
(`packages/contracts/src/settings.ts`, `ProjectStore.ts`, migration
`045_ProjectionProjectsAutoPull.ts` there). `project.update {project, name?, settings?}` renames
it or replaces its settings whole, and replies once the record is stored. Code:
`agent-host/src/orchestrator/projects.rs`, `git.rs` (`fast_forward`),
`code-control/src/agents/pull.rs`; the panel is `components/agents/project-settings.tsx`.

- **Auto-pull** (`auto_pull`, off by default as in T3): keep the checkout's default branch current
  when a change lands or a PR merges. It follows T3's `maybeAutoPull` (`VcsStatusBroadcaster.ts`):
  the checkout must be on the remote's default branch (`refs/remotes/<remote>/HEAD`, else `main` or
  `master`) with an upstream; after a fetch it must be behind and not ahead, and the work tree clean
  (untracked files count); then `git merge --ff-only` of the fetched branch. Anything else is a
  reason (`not_git`, `detached`, `other_branch`, `no_upstream`, `local_changes`, `diverged`, and
  roll's own `busy`: a thread is running in the checkout itself, and `no_access`), and nothing is
  touched: the user's files and index move only in that one fast-forward (`status` runs without
  refreshing the index, `GIT_OPTIONAL_LOCKS=0`). `project.pull` does the same at once, whether or
  not auto-pull is on, and answers `Reply::Pulled`.
- **The last result** is kept on the project (`Project.pull {at, outcome}`; T3 only logs it), so
  the canvas says what happened ("Pulled 3 commits into main", "Didn't pull: the checkout has
  uncommitted changes"). The same outcome again keeps its first time and writes nothing, so a
  project that stays up to date sends no records.
- **What triggers it.** Both, because a roll code checkout can't fetch on its own:
  - A plain git project fetches with the user's own git setup (credential helpers, ssh in batch
    mode), a round at startup and every `[projects] pull_every` seconds (60; 0 never), as T3 pulls
    every project at startup and polls while a client watches.
  - A roll code project's remote has no credentials, so the relay asks: `project.pull` with a
    fetch-only grant for the repo whenever the repo's default-branch head isn't the project's
    mirrored `git.head`, looked at every 30 s and as soon as the store says something landed (a
    hint; a dropped one loses nothing). Once per head, again after 5 minutes while the checkout
    still isn't there (it may have had local changes). After a pull that failed it waits longer each
    time, up to 6 hours, whatever lands meanwhile. Turning auto-pull on (`project.update` with
    it, granted the same way) pulls at once.
- **Defaults for new threads** (`defaults`: provider, model, effort, runtime and interaction mode,
  worktree or the checkout), T3's project defaults. The composer starts a new thread from them;
  `thread.create` itself always says everything, so the daemon doesn't apply them.
- **Scripts** (`scripts`: id, name, command, icon), T3's project scripts. `terminal.open {script}`
  runs one in a terminal, in the thread's worktree or the project's checkout, with
  `ROLL_PROJECT_ROOT` (and `ROLL_WORKTREE_PATH`) set. The first with `on_worktree` is the setup
  script: it runs in each new worktree (new threads, forks and delegated tasks with one) beside the
  agent, as T3's `ProjectSetupScriptRunner` does for `async` scripts (roll doesn't make the agent
  wait). A script that can't start never fails the thread.
- **Auto-settle** (`auto_settle`): when the project's threads settle by themselves ("Settling").
- **Cleanup** (`cleanup`): when the worktrees of its settled and archived threads go ("Settling").
- Shares leave a project's settings and last pull out (a command can hold anything).

## Identity

Projects, machines and sandboxes are recognisable at a glance, the same everywhere they show: canvas
cards and edges, the threads sidebar, ⌘K rows, the launcher, the conversation's breadcrumb, settings
and the automations list. T3 Code's project icons (`ProjectFavicon.tsx`, `ProjectMonogram.tsx`,
`projectIdentity.ts`, `ProjectFaviconResolver.ts`, `ProjectIcon*` in `packages/contracts/src/project.ts`
there), with roll's own palette. Types: `agent-proto/src/identity.rs`; the dashboard's are
`lib/agents-identity.ts` and `components/agents/identity.tsx`; the look is in agents-design.md,
"Identity".

- **A colour each** (`IdentityColor`: slate, violet, purple, pink, rose, teal, cyan, green). T3's
  palette has orange, amber and yellow, which roll never uses, and blue, which on roll means busy:
  none of those is in it, nor anything that reads as a status (`green` is stored under its old
  name but drawn as stone, a warm grey: a green edge on a failed card read as done). Unset, a project's colour is T3's hash of its repo (`owner/repo`), else
  its name, so the same repo checked out on a laptop and in a sandbox (two projects) looks like one
  on every device; a machine's is the hash of its id, so a rename keeps it.
- **A project's icon** (`ProjectSettings.icon`): `auto` (its own logo, else its monogram on its
  colour), `monogram` (with letters of its own: 1 to 3), `emoji`, or `file` (a picture in the
  project, T3's `faviconPath`). `ProjectIcon::check` holds the rules (mirrored in
  `checkProjectIcon`); `project.update` refuses what it refuses. A colour and an icon are project
  settings, kept by the daemon, so every device agrees.
- **A project's logo** (`Project.logo {path, url}`) is found by its daemon (`agent-host/src/logo.rs`,
  T3's resolver): the `file` icon's picture, else the first of T3's well-known favicon, app icon
  and logo paths (less `.icns`, which browsers can't show), else the icon `index.html` or a root
  route links to. It rides in the project record as a `data:` URL rather than behind a command:
  logos are small once bounded, every client and share needs them, and a record already syncs to
  every device and survives the machine going offline. Bounds: each candidate is resolved inside
  the project (a symlink out of it is never read) and must be a regular file; at most 1 MiB of a
  source file and 2 MiB of a picture are read; an SVG goes as found, anything else is decoded with
  limits and re-encoded as a PNG of at most 64 px; a URL over 48 KiB is skipped for the next
  candidate. AVIF isn't decoded. It's looked for when the project is added, when its icon setting
  changes, after a pull that moved it, and on each auto-pull round (hourly when auto-pull is off),
  with a cache by path, size and mtime; the record is rewritten only when the logo changed.
  Clients show it only in an `<img>` (an SVG's scripts never run) and accept only
  `data:image/png` or `data:image/svg+xml` URLs.
- **A machine's colour and kind** (`Machine.appearance {color?, kind?, role?, tags}`; laptop,
  desktop, server, cloud, container) belong to the relay with its name (`PATCH …/machines/{machine}`
  `{name?, color?, kind?, role?, tags?, temporary?}`, `null` clears one), not to its daemon: an
  offline laptop or a sleeping sandbox has no daemon to ask, and the canvas shows it anyway. A
  machine's colour is one of the ten bots' colours (`MachineColor`, the `--bot-*` tokens: blue, sky,
  teal, green, lime, yellow, red, pink, violet, slate; one lightness), not a project's palette; the
  names it had before (`cyan`, `rose`, `purple`) are read as sky, red and violet. Unset, its kind
  comes from its OS (a sandbox is cloud, a Mac a laptop, Windows a desktop, the rest servers).
  They're in the machine's settings ("Machine": Role and colour, Kind) and change while it's
  offline. Its role, tags and lifetime are "Roles" below.
- **Never state.** Colour tells things apart; the accent still means busy, green done, red failed.
  A card's border keeps its state; identity is the icon tile, a flat tint behind a machine's or
  project's header, the project's tile and left edge on a thread's card, and the edge into a card
  (busy edges stay accent).

## Roles

A machine, the person's own computer or a rented sandbox, can be marked with what it's for, a
colour, tags and a lifetime (the owner's request: "roles for boxes … and colours … temporary
sandboxes … full coverage"). Types: `agent-proto/src/identity.rs` (`MachineRole`, `MachineColor`,
`MachineLifetime`, `Temporary`); the relay's `agents/roles.rs` and `store.rs`; the dashboard's
`lib/machine-roles.ts`, `components/agents/machine-role*.tsx`.

- **A role each, at most** (`appearance.role`): `management`, `gateway`, `development`, `checks`
  (Checks & previews), `temporary`, or words of the owner's own (1 to 32 characters on one line;
  a preset by any spelling is the preset). Several machines may share one.
- **What a role decides**, read where it's used, every time (never cached), and an explicit choice
  always wins over it:
  - *Management*: a bot's home. A bot made with no home gets the home `{"kind": "role", "role":
    "management"}` when a machine has the role (the dashboard's new-bot dialog picks it first, from
    `…/bots/options`); each turn runs on whichever machine has the role then (`bots/turn.rs`
    `home()`; none: the turn is refused `no_home`). A bot with a machine or sandbox of its own keeps
    it.
  - *Development*: new threads. The launcher, the prompt bar, "Run on…" and Add a project start
    there when nothing's asked for (a project or machine picked, a pinned draft); an automation's
    `any_online` target starts there when it's online and has the project (or the project is a
    repo it can clone).
  - *Gateway*: the model gateway's host. It follows the gateway: putting a plan with a new host or
    moving it (`…/gateway/move`) gives the new host the role and takes it off the others
    (`Code::follow_gateway`). Choosing it in a machine's settings, when the gateway is elsewhere,
    offers "Move it here".
- **Several in one role**: the default is the least busy awake one (fewest threads starting,
  running or waiting; then the oldest), else an asleep sandbox (a command wakes it), else the first
  (`roles::pick`, the dashboard's `roleDefault`).
- **A colour** (above) is a faint tint behind the machine's card header and its row in lists, and
  its dot in pickers: never text, a button or a state.
- **Tags** (`appearance.tags`): up to 16 words of up to 32 characters, each once (any case), for
  the canvas's filter.
- **Where it shows**: the canvas card (tint and role chip); the canvas's Roles filter beside Filter
  (a view's `roles` and `tags`, matched against each machine as it is now); Agents settings →
  Machines; the machine's settings (one section: role, colour, tags, Temporary); every machine
  picker grouped by role (presets in order, custom roles by name, then Other; no headings when no
  machine has one); the new-sandbox popup (role, colour, Temporary, folded under one line);
  `roll agent machine list|set` (`--role`, `--color`, `--tag`, `--no-tags`, `--expires 30m|24h|3d|<time>`,
  `--keep`).
- **Temporary** (`temporary`, a `MachineLifetime`: `{"idle_minutes": N}`, below; `{"idle_hours": N}`, deleted N hours after it
  was last used, or `{"at": ms}`): the record carries `{lifetime, expires_at, waiting?}`, and the
  card counts down quietly with one-click Keep (`temporary: null`). "Used" is a command sent to it,
  marked at most once a minute, or one that runs on it from outside ("Running commands"). The owner
  gets a notice a day before when it lives two days or more, else an hour before, and none at all for
  one that lives an hour or two (a one-time run's) or goes when it's idle; at the end a sandbox is
  deleted as Remove does, and the person's own
  machine is only unlinked (its token revoked; nothing on its disk is touched). A sandbox that
  hosts the gateway or runs threads waits instead and says why (`waiting`, and a notice once per
  reason); Keep or a new lifetime ends the wait. It runs on the owner's lease (`agents:<owner>`):
  `Code::start_machine_expiry` checks every minute and hands each owner's sweep to its owner node,
  which claims each step in a write (`store::claim_expiry`: warned once per end, waited once per
  reason, expired once, recorded in the row) and only then acts, so a restart or a takeover never
  repeats or skips one. Once expired, the lifetime can't be changed (409).
- **Gone when it's idle** (`{"idle_minutes": N}`, 1 to 1440; sandboxes only, as roll can't tell when a
  person's own machine is idle). It's deleted at the moment it would have gone to sleep: N is its idle
  window, by the rules of "Sleep and wake", so a thread at work, a running command or terminal output
  keeps it however long that takes. Going to sleep ends its lifetime (`store::idled`) and the sweep
  deletes it, after the look at unpushed work. While it's up the sweep leaves it alone, and
  `expires_at` only says when it would go. Stopped by hand, it has its N minutes from then. The
  dashboard's new temporary sandboxes start with 30.
- **Work that isn't pushed keeps it** (`sandbox/unpushed.rs`). Before a sandbox past its end is
  deleted, roll wakes it, looks in the repositories in its home for changed files, commits no remote
  has and stashes, and puts it back to sleep at once. With any, it stays asleep: `waiting` and a
  notice say where ("it has work that isn't pushed: web (2 changed files, 1 commit)"). It's looked at
  again once it was used. A push by address (roll's own, on publishing) is noted under
  `refs/roll/pushed`. The look isn't a use: the lifetime doesn't start again. One that can't be
  looked at (an older roll on it, or no answer three times, an hour apart) stays and says so. Not
  looked at: one made for an hour or two, one that failed, and one that never connected. Files
  outside a repository don't count.

## Settling

Threads settle like T3 Code's (`ThreadSettlementService.ts`, the settle and snooze commands of
`Orchestrator.ts`, `threadSettled.ts`, `Sidebar.logic.ts` there): finished work leaves the canvas
for the settled shelf, by hand or by itself, and comes back the moment anything happens in it. The
state is `Thread.inbox` on the daemon's record, so every device agrees; the relay only mirrors it.
Code: `agent-host/src/orchestrator/settle.rs`; the threads sidebar is
`components/agents/threads-sidebar.tsx`, its rules `lib/agents-inbox.ts`.

- **The record** (`Inbox`): `settle` is unset (the daemon decides), `settled {at, by}` (`by`:
  `user`, `inactivity`, `landed`, `closed`) or `active {at}` (un-settled by hand: auto-settle leaves
  it alone until it is active again), T3's `settledOverride` with its times. `snooze {until, at}`,
  `woke_at` (a snooze that ended by itself: the thread reads "Back from snooze" (T3's "Woke") until it is visited after
  that), `visited_at` (`thread.visit`, when the conversation was last opened; runs that ended after
  it are unread) and `manual` (auto-settle off for the thread, T3's `autoSettleDisabledAt`).
- **By hand.** `thread.settle` is refused (`conflict`) while the thread runs, waits on its user or
  has queued messages, and for an archived thread (T3's checks and reasons). It closes the idle
  provider session, as T3 detaches it, and the thread's terminals that have finished (T3's
  `closeIdle`; a running one, a dev server, stays); settling a settled thread keeps its time.
  Archiving closes all of the thread's terminals, as T3 does. `thread.unsettle`
  sets `active`; with `restore` (the `settle` and `snooze` the client saw before it settled) it
  undoes the user's settle instead, if it still stands: back under the project's rules (or kept
  active, if it was), its snooze back while it has time left. `thread.auto_settle {enabled}` turns auto-settle off or on for one thread.
- **What brings a thread back.** Every new run (a message, a queued message draining, a delegated
  task) clears `settle`, `active` included, as T3 clears the override on every dispatch. A message
  also ends a snooze. A request or a failed run ends a snooze early and records `woke_at` (T3's
  `isThreadSnoozeWokenEarly`); a completed run doesn't. A settled thread never has a request: it
  can't settle while one waits, and it has to run to get one.
- **Snooze.** `thread.snooze {until}` hides a thread until then (in the future, at most a year
  ahead), refused while it waits on its user or has queued messages; a settled thread snoozed comes
  back to the inbox when it wakes. `thread.unsnooze` wakes it now (no "Back from snooze"). T3's clients work
  out when a snooze is over; roll's daemon does it in its sweep and records `woke_at`, so every
  device shows the same thing at the same time.
- **Automatically** (T3's rules, per project: `ProjectSettings.auto_settle {after_days, on_land}`,
  T3's `sidebarAutoSettleAfterDays` and `sidebarAutoSettleOnMerge`, default 3 days and on). The
  daemon sweeps every minute: due snoozes wake, and a thread settles (`by: inactivity`) once its
  last activity is `after_days` old (1 to 90; `null` never). Activity is a run being asked for,
  starting or ending, the thread's creation, or a snooze waking; renaming, visiting or settling
  isn't, so opening a thread neither delays nor blocks it. The run's outcome doesn't matter
  (completed, failed or interrupted), as in T3. Only a thread with no `settle`, auto-settle on, not
  archived, not snoozed, not busy, waiting on nobody and with nothing queued settles by itself; it
  is dated at its last activity, so the shelf reads in the order things happened.
- **Changes.** When a thread's roll code change lands or closes, the relay's follower (which
  stops following it then) sends `thread.change_ended {landed}` once, and the daemon settles the
  thread by the same rules (`by: landed` when `on_land`, `closed` always), T3's settle on a merged
  or closed PR. It's best effort: a machine that is offline then misses it, and inactivity settles
  the thread later. `auto_settle.keep_changes` (T3's `sidebarAutoSettleKeepPullRequests`, off by
  default): inactivity never settles a thread whose change is open. The daemon knows that from its
  own publish (a successful `thread.publish` to a roll code repo, kept in the thread's private
  state) until `thread.change_ended`; a plain git project's push opens nothing roll can follow, so
  it doesn't count.
- **Cleanup** (T3's `storageCleanup.ts` worktree rules, `ProjectSettings.cleanup`, off by default
  as in T3; code: `agent-host/src/orchestrator/cleanup.rs`). With `worktree_after_days` set (0 to
  3650), the minute sweep removes the worktree of a thread settled or archived that long ago (and
  at least a minute since its record last changed, T3's 60 s). Every check runs again on the live
  record just before, and any of them keeps the worktree (`KeptReason`): the thread is busy, waits
  on its user or has queued messages; a running terminal is in it; another thread works in it (a
  fork without a worktree of its own); it isn't one roll made (outside the worktrees folder, a
  symlink, the checkout itself, not the top of its own work tree); it's on another branch than the
  thread's; or it has local files (`keep`: `uncommitted_changes`, T3's default, is changes to
  tracked files and untracked files git doesn't ignore; `any_local_files` counts ignored files,
  `.env` and build output, too). T3's `tracked-changes` option isn't offered: it would remove
  untracked files. Removal is `git worktree remove` without `--force`, so git refuses a dirty tree
  as well. The branch (with every commit, pushed or not) and the checkpoints always stay, and
  `Worktree.removed_at` says it's gone. Diffs and `git.status` keep answering from the project's
  repository (worktrees share its objects and refs). The thread's next run, rollback, terminal,
  publish or a fork working in its folder puts it back first, in the same place, on its branch
  (T3's turn start and checkpoint restore do the same); if the branch was deleted, a new one from
  the worktree's base gets the newest checkpoint's files. `project.cleanup` does it now for every
  settled or archived thread of the project, whatever their age, and answers `Reply::Cleaned`
  (what went, what stayed and why), T3's "Run now". T3's other rules (inactive, merged, unchanged
  worktrees, browser artifacts, rotated logs) aren't ported: an inactive thread settles first, and
  the daemon keeps no such files.
- **Idle sessions.** A provider session nobody has used for 30 minutes is closed (T3's
  `idle_timeout`); the next message resumes the native conversation in a new one.
- **Delete** removes the worktree only when it has no uncommitted changes; otherwise the folder
  stays (T3 never removes one without asking), and the branch always does.
- **Seen.** The dashboard sends `thread.visit` when a conversation opens and when a run of the open
  one ends; it isn't activity and leaves `updated_at` alone. Agent tokens may settle, snooze and
  visit (they're thread work, like archive); `thread.change_ended` is the owner's.
- **The dashboard.** Settled and snoozed threads leave the canvas (their requests can't exist;
  a thread brought back by new activity comes back). The threads sidebar, left of the canvas and
  toggled with its button or ⌘B (remembered; a sheet on a phone), lists each project's threads as
  T3's sidebar does: active first (newest activity first) with their status (working, waiting for
  you, failed, woke, done and unread), then a collapsed "Snoozed" shelf with each thread's time
  left, then a collapsed "Settled" shelf, newest first, ten at a time and then 25 more per "Show
  more" (the older settled). A shelf's open state is remembered; a collapsed shelf still shows the
  open thread. Clicking a row opens the conversation. A row's menu and the
  conversation's menu settle, un-settle, snooze (T3's presets: in 1 hour, in 3 hours, this evening,
  tomorrow, next week, or a custom time or duration) and wake. ⌘⇧S settles the open thread and
  opens the next one in the sidebar's order (wrapping, skipping settled and snoozed ones; the
  canvas when there's none), T3's settle and advance; on a settled thread it un-settles it.
- **The shelf** (`components/agents/project-shelf.tsx`, `lib/agents-shelf.ts`). What left the
  canvas stays off it: no project card carries a list. "Shelf" in the canvas toolbar, beside
  Display, counts what's settled, snoozed and archived (the focused project's while one fills the
  canvas; no control when nothing is) and opens (or ⇧S) a popover with every one of them, grouped by
  project, a tab per shelf, 40 rows and then 60 more per "Show more". The search matches every word
  in the title or the project's name; ↑/↓ walk the rows, Enter opens the conversation in the side
  panel with its transcript, diffs and checkpoints as they were, and ⌘Enter (or a row's button)
  restores it (un-settle, wake or unarchive). A project's ⋯ menu ("Settled and archived (12)"),
  ⌘K "Settled and archived in…" and a project's header in the popover open it narrowed to that
  project, with a chip whose × widens it again (`?shelf` or `?shelf=<project>` in the URL opens it,
  the demo's way in). Linear keeps its archive behind one control, not
  on each team; T3 has the Settled shelf in its sidebar, which roll's sidebar keeps too. The
  conversation itself says where it is above the composer, T3's "Settled 2d ago" line with
  Un-settle (Wake, Unarchive), and that its worktree was cleaned up and comes back with the next
  message.
- **Archive** is T3's: a thread leaves the inbox and the canvas, its session and terminals close;
  unarchive brings it back as it was. T3 lists archived threads in settings; roll keeps them on an
  "Archived" shelf per project in the sidebar and on the toolbar's shelf, and ⌘K finds them.
  Delete asks first (the owner's "Confirm before deleting a thread", T3's text plus what roll
  keeps: the branch, and a worktree with uncommitted changes).
- **Undo** (T3's `showThreadUndoNotice.ts`): settling, snoozing, archiving and restoring show one
  notice at a time for 5 seconds, from wherever they were done (the sidebar, the shelf, the
  conversation's menu, ⌘K); Undo or ⌘Z (outside a text field) puts the thread back exactly
  (a settle's undo is `thread.unsettle` with `restore`, not "kept active by hand").

## Machine settings

What lives on a machine is set from roll and kept by its daemon (T3 Code's server settings,
`apps/server/src/serverSettings.ts` and the provider instances of `packages/contracts/src/settings.ts`
there). `machine.configure {settings}` replaces the machine's `MachineSettings` whole; the daemon
checks them, stores them in `agent.db` (the `settings` table, never mirrored as a record), applies
them, sends `hello` again and then replies, so a client that has the reply finds them on the relay.
They ride in `MachineInfo.settings` (`MachineConfig`): what was set (`set`), what applies where it
says nothing (`base`: `config.toml`, else roll's defaults), every provider the daemon has, on or off,
with what `config.toml` gives it (its binary, how many arguments, the *names* of its variables), and
the path of `config.toml`. Riding in `hello` rather than an entity keeps them with the machine record
the relay already persists and streams (`machine` events, the last word of an offline machine), and
next to `providers`, which they change; a lagged link sends `hello` again, so nothing is lost. Code:
`agent-host/src/orchestrator/settings.rs`; the panel is `components/agents/machine-settings.tsx`.

- **Over `config.toml`, never rewriting it.** `config.toml` stays the machine's own file. Every
  setting overrides it: the binary instead of its binary, arguments after its arguments, variables
  over its variables of the same name; unset falls back to it.
- **Never a credential in the clear.** `MachineSettings::check` (agent-proto, mirrored in
  `lib/machine-settings.ts`) refuses any variable whose name holds `KEY`, `TOKEN`, `SECRET`, `PASS`,
  `CREDENTIAL`, `AUTH`, `COOKIE`, `SESSION`, `PRIVATE`, `URL`, `ENDPOINT`, `PROXY` or `HOST`
  (`is_credential_env`): keys, tokens and anything that points a provider somewhere else, because
  settings travel and are reported in the clear. The dashboard refuses them before sending, the
  relay before forwarding (400) and the daemon again. Base URLs and keys go in an endpoint instead
  ("Endpoints", sealed to the daemon) or in `config.toml` on the machine; the panel shows
  `config.toml`'s variables by name only: their values never leave the machine.
- **A provider turned off** (`enabled: false`) leaves `MachineInfo.providers` (never probed), so
  nothing offers it; new threads, switching to it and delegating to it are refused (`provider`), and
  a thread already on it takes no new turn until it is turned on or switches provider. Rolling back
  its records still works.
- **Binary, arguments, environment** reach the adapters for their next process (`Provider::configure`,
  `LiveConfig`); a running session keeps what it started with.
- **Custom models** are added to the provider's `models` (`custom: true`), after its own, so every
  picker lists them and delegation accepts them. The panel holds T3's rules (a slug, at most 256
  characters, not built in, not twice). Each one's chip opens T3's custom model editor ("Edit name
  and options", `custom-model-editor.tsx`, logic in `lib/custom-models.ts`): a display name and the
  options the composer shows for it (`CustomModel.options`, T3's custom `optionDescriptors`), copied
  from one of the provider's models ("Copy from…", without Claude's context window), added from the
  provider's presets (Reasoning, Fast Mode, Thinking on Claude; Reasoning and Speed, `serviceTier`,
  on Codex; Reasoning elsewhere) or the owner's own (an id the provider takes, a label, choices or a
  switch, a default). The reasoning levels are always a select with the id `effort` (the thread's
  effort).
  None: the provider's own options for a slug like it. The daemon checks them with T3's messages,
  numbered as the editor shows them ("Option 2: id "a" is used twice."; `check_custom_options`), at
  most 16 options and 64 choices, one line each. The editor closes on Save, Cancel or Escape, never
  on focus leaving (Safari doesn't focus a clicked button).
- **"New" models.** A current model is badged `new` for a week from its release day
  (`ModelInfo.badge`, T3's `MODEL_NEW_BADGE_DURATION_MS` and `releasedAt` in
  `model-manifest.json`; Claude Haiku 5.5 from 2026-10-07), and the picker shows a small New chip
  after its name.
- **Machine limits** (agent-proto `settings_limits`): 64 variables, 64 arguments, 100 custom models
  per provider; paths absolute or `~/…`; a branch prefix git takes; auto-pull at least daily;
  subagents at most 8 deep, 1 to 32 tasks per thread; a git name and email both or neither.
- Changing them is the owner's (`Code::manages`); agent tokens can't (agents/policy.rs).
- **Agents from the ACP registry** are added and removed from the Providers section ("Add agent",
  and "Remove" on an installed agent's card): `registry.list`, `registry.install` and
  `registry.remove`, under "The ACP registry" in "Providers".

## Endpoints

A provider can talk to an endpoint instead of (or besides) its own login: CLIProxyAPI
(github.com/router-for-me/CLIProxyAPI), any Anthropic- or OpenAI-compatible gateway, or a key in
the provider's own variables (Gemini's `GEMINI_API_KEY`). The owner sets them from roll, for any
machine (laptops, servers and sandboxes), at any time. Wire: `agent-proto/src/endpoint.rs`; daemon:
`agent-host/src/endpoints.rs` and `orchestrator/endpoints.rs`; browser: `lib/agents-seal.ts`.

**The rule** (it replaced "API keys and base URLs come only from `config.toml` or a sandbox's
sealed env"): the owner may set endpoints and keys from roll, and a key is sealed end to end to the
daemon that uses it, so roll's relay only ever holds ciphertext, in memory, while forwarding it;
it never stores, logs or returns a key. Nothing is shared across owners (an org's own pool, bots.md "The org's pool", is its members' accounts on its own machine; a person's gateway may run the organizations they run, with keys and never a sign-in, gateway.md "In an organization"): an endpoint is
the owner's own, set on the owner's own machines, and a sandbox is one owner's machine.

- **An endpoint** (`EndpointSpec`): an id (the client's, `[a-z0-9_-]`), a name, a kind, a base URL
  (`http(s)://`, no credentials in it), the providers that use it, and for `custom` the variables
  its URL and key go in. A provider uses at most one endpoint on a machine: setting one takes its
  providers from the machine's others. At most 32 per machine.
- **Kinds and what a provider's process gets** (`Provider::endpoint_use`, so every adapter, including
  new ones, gets the generic default and overrides it only when its CLI is configured otherwise):
  - `anthropic`: `ANTHROPIC_BASE_URL`, and the key as `ANTHROPIC_AUTH_TOKEN` (a bearer token, what
    gateways and CLIProxyAPI take; `ANTHROPIC_API_KEY` would make Claude Code ask before using it).
  - `openai`: the base URL includes `/v1`; `OPENAI_BASE_URL` and `OPENAI_API_KEY`.
  - `cliproxy`: one server with the Anthropic, OpenAI and Gemini routes at its root. Claude Code gets
    the Anthropic variables; Codex gets a model provider of roll's (below); other agents get all
    three families (`OPENAI_BASE_URL` = `<base>/v1`, `GOOGLE_GEMINI_BASE_URL`, `GEMINI_API_KEY`).
  - `custom`: the base URL in `url_env` and the key in `key_env`, whichever are named.
  - `gateway`: roll's model gateway on another of the owner's machines (docs/code/gateway.md), set by
    the relay when a machine joins it (id `roll-gateway`): `cliproxy`'s variables without Gemini's,
    plus `x-roll-thread`/`x-roll-project` headers per session, and with `fallback` a `<base>/health`
    check before a process starts (down: the provider starts on its own login).
  - Codex: `-c model_provider="roll_<id>"` and `-c model_providers.roll_<id>.{name,base_url,
    wire_api="responses",requires_openai_auth=false,env_key="ROLL_ENDPOINT_KEY"}` before
    `app-server`, the key in `ROLL_ENDPOINT_KEY` (never in an argument: arguments show in `ps`).
  - A provider that can't speak the kind is refused (`invalid`): Claude Code with `openai`, Codex
    with `anthropic`.
  An endpoint's variables are laid over the provider's config (`config.toml`, then the machine's
  settings) for its next process, and reach nothing else: not terminals, records, `hello` or
  shares. A running session keeps what it started with.
- **Sealing** (`roll-seal-v1`; crates/roll-seal): the daemon makes an X25519 key pair once (`agent.db`'s `settings`,
  `seal_key`) and says the public half in `hello` (`MachineInfo.seal_key`). The browser seals the
  key in audited pure JS (`@noble/*`; a page over plain http, such as a dashboard reached over a
  tailnet by name, has no `crypto.subtle`, and older Safari has no X25519 there): a fresh X25519 pair, HKDF-SHA256 over the shared secret (salt `epk ‖
  seal_key`, info `roll-seal-v1`) to an AES-256-GCM key, a random nonce, and `roll-endpoint:<id>`
  as associated data, so a box opens only on that daemon and only for that endpoint (`SealedSecret`).
  `endpoint.set {endpoint, key}` carries it (`key`: `keep`, `clear`, or `set {sealed}`). The relay
  checks the box's shape (`SealedSecret::check`) and the spec, and forwards the command; commands are
  never stored on the relay. The daemon opens the box (an all-zero shared secret is refused), keeps
  the key in `agent.db`, which it keeps at mode 0600, and replies; its receipt holds only the reply.
  Debug output of a sealed box or a key never shows it.
  **P-256** (`roll-seal-v2-p256`, docs/secrets.md "Sealed boxes"): with `[seal] p256 = true` in
  config.toml the daemon's key is P-256 instead (made then, and kept; turning it off makes an X25519
  key again), and `seal_key` is its 65-byte uncompressed point (87 characters). The browser, the
  relay and `roll` seal to it with ECDH P-256 and info `roll-seal-v2-p256`, as `v: 2`. A FIPS
  build of rolld seals only to such a key (its relay refuses an X25519 one, saying so), though the
  browser's boxes reach either: the relay only checks their shape. The daemon isn't a FIPS build:
  its P-256 is aws-lc, not the module.
- **1Password** (T3's secret providers): instead of a sealed key, an endpoint may name a reference
  (`key_ref`, `op://vault/item/field`). The daemon reads it with the `op` CLI on the machine
  (30 s, its value only in memory) at start, when the endpoint is set and on each check. A reference
  isn't a secret, so it travels in the clear.
- **roll secrets**: `key_ref` may instead be a roll secrets reference (`roll://ENV[/folder]/KEY`,
  exactly as `roll_secrets::Reference::parse` reads it, in `EndpointSpec::check`; ` roll://…` is an
  error, never trimmed into one). The daemon never reads it itself.
  (`code-control/src/agents/endpoint_refs.rs`.)
  - **Bound on `endpoint.set`.** The relay has roll secrets bind it to the command's sender
    (`Secrets::bind_ref` for `agent:<machine name>`, through the project whose canvas holds one of
    the owner's repositories and stands for it; a roll code owner token is no one to roll secrets,
    so it's a session, the operator token or a roll token). It keeps the maker in
    `agent_endpoint_refs`, which only the relay writes. A sender who may not reveal it gets the 403
    and nothing reaches the machine.
  - **Sent sealed after each `hello`.** While the machine's link is up, the relay reads every such
    endpoint its `hello` reports as the maker may now: `digest_as` each time, `resolve_as`
    (audited, `agent:<machine>` in reach) only when the value moved. It sends the value sealed to
    the daemon's `seal_key`, with `SealedSecret::ref_context` (`roll-endpoint-ref:<id>`, so it never
    opens as a browser-sealed key). The command is `endpoint.key {endpoint, key: {type: set,
    sealed}}`, from `roll`.
    - It does so on the link's first `hello`, when a `hello` reports a new reference, and when the
      once-a-minute check finds the value rotated.
    - The relay drops the value once sealed: it never stores, logs or returns it.
    - The daemon keeps it in memory only, as a 1Password value. A restarted daemon gets it again
      after its first `hello`.
  - **Failing closed.** When the maker can no longer reveal it (removed, demoted, signed out for
    good), or the key is gone, the next `hello` or check sends `endpoint.key {type: refused,
    reason}` instead. The daemon drops the key, the providers get none from their next process, and
    the endpoint's `error` says why ("roll secrets: maker unreachable: …"). Until the first key
    arrives, the error says it's waiting for the relay.
  - **Only on a refusal.** A refusal is roll secrets refusing (`code_control::Refused`), or the
    binding gone from `agent_endpoint_refs`. When roll secrets can't answer (starting after a
    rolld restart, a database failover, a timeout), nothing is sent: the daemon keeps the key it
    holds, and the relay asks again after 1 s, doubling up to the minute.
  - **Relay only.** The relay refuses an `endpoint.key` sent to `…/commands` (403), from anyone.
- **Reported, never the key**: `MachineConfig.endpoints` (`EndpointInfo`) has the spec, where the
  key comes from (`none`, `sealed`, `reference`), the models it listed and the last check's error.
  The UI shows "Key set (never shown)" with Replace and Remove; it never shows any part of a key.
- **Models**: after `endpoint.set`, at start for endpoints never listed, and on `endpoint.check`
  (which answers `endpoint_checked {ok, models, ms, error}`), the daemon asks the endpoint for its
  models: `<base>/v1/models` (anthropic, cliproxy) or `<base>/models` (openai), with the key as a
  bearer token (and `x-api-key`), 10 s, at most 2 MiB, no redirects, 500 models. Each provider that
  uses the endpoint offers them after its own, with `ModelInfo.via` = the endpoint's name (the picker
  shows it), and its status says "via <name>". A private or tailnet address is fine: the daemon calls
  it; roll's relay never calls an endpoint. Errors name the failure, never a key.
- **Profiles** (`EndpointProfile`, `code-control/src/agents/endpoints.rs`, `GET`/`PUT`/`DELETE
  /v1/code/agents/{owner}/endpoints[/{id}]`): the owner's endpoints kept on the relay without a key
  (one sent with a profile is dropped by the parser), at most 32, one of them the default for new
  sandboxes. Applying a profile to machines sends `endpoint.set` with the profile's spec (same id) to
  each, the key typed once and sealed to each machine separately in the browser; a machine shows which
  profile its endpoint came from by the id. A new sandbox has no daemon yet: the dialog applies the
  chosen profile once the sandbox's `hello` brings its seal key.
- **Who**: the owner (`Code::manages`); agent tokens can't set, remove or check endpoints, or change
  profiles (`agents/policy.rs`, `agents/endpoints.rs`); they can read profiles.

**In the dashboard** (`components/agents/endpoint-settings.tsx`): machine settings have an
Endpoints section (`MachineEndpoints`: each endpoint's kind, URL, providers, key state, models and
last check, with Check, Edit, Replace or Remove the key, and Remove after asking) and an Endpoint
row in each provider's card (`ProviderEndpointRow`: its own login, a compatible endpoint, or New
endpoint…; switching sends `endpoint.set` with `key: keep`). The editor (`EndpointEditor`) checks
the spec with `checkEndpoint` before sending and shows the daemon's `invalid`; a provider that can't
speak the kind is disabled with the reason; the key field is a password field, swapped for an
`op://` or `roll://` reference by "From a reference", and emptied once sent; a `roll://` key shows as
"roll secrets: roll://…". An old daemon (no seal key) or an
offline computer is read-only; an asleep sandbox stays editable (a command wakes it). Owner settings
list the profiles (`EndpointProfilesSection`: the editor without a key, "Default for new
sandboxes", and Apply to machines…, which takes the key once and seals it to each picked machine).
The new-sandbox dialog (`add-machine.tsx`) offers the profiles, the default picked, waits up to
three minutes for the sandbox's seal key ("Setting up CLIProxyAPI…", `applyWhenReady`), then
applies it; closed first, a quiet notice says it wasn't applied. The model picker tags endpoint
models "via <name>".

**roll's own gateway** (docs/code/gateway.md) builds on endpoints. One of the owner's computers
runs `crates/model-gateway` inside its daemon, with the owner's API keys sealed to it. Every machine
that joins gets the endpoint `roll-gateway` of kind `gateway`, with a client key minted on the
gateway's computer and sealed straight to the joining machine (the relay passes the box on, as for
any endpoint). Everywhere a machine uses it, the dashboard says that its AI requests go out from
that computer (`GatewayNotice`). The gateway never holds a Claude.ai or ChatGPT login: those stay
on each machine, as above.

The gateway's card has a "…" (`components/agents/gateway/manage.tsx`, docs/code/gateway.md,
"Managing it"): Move to… another machine or a new sandbox, Restart, Stop or Start, Settings, and
Remove model access…, each one click. A move carries every account and key from one daemon to the
other sealed to the new machine (`gateway.export`, `gateway.import`, which only roll's relay sends):
the relay passes the box on without opening it, and the old machine forgets them once the new one
took them in.

### On the canvas

Model access is on the canvas too (`components/agents/access.tsx`, `lib/agents-access.ts`): a card
for each endpoint profile (and each endpoint a machine has without one), the gateway when the owner
has one, and the org's CLIProxyAPI pool when there is one. Each card shows its kind, name and
address, and "Runs on <machine>" when it's hosted on one of the owner's machines. The pool's card
takes machines once an admin lets it (`pool_for: bots_and_members`): connecting one is the pool's
join (`POST …/bots/pool/machines`; the host seals the machine's key to it, so no key is asked for,
and `PoolNotice` says the machine's requests go out through the org's pool and its members'
accounts), a line runs to it from each machine on it, and disconnecting is the pool's leave.
Otherwise it says it serves the org's bots only and links to the pool's settings.

- **Lines come from records.** `deriveAccess` draws a line from a machine to a card for every
  endpoint the machine reports (`settings.endpoints`, labelled with the providers it carries), and
  one for each gateway member or machine on the pool whose machine hasn't reported it yet (pending,
  or failed with the error the relay kept). A machine's `roll-pool` endpoint is the pool's card. A dotted line runs from a gateway's or pool's host to its card. The dashboard
  never draws a line from what it asked for alone. Until the machine's record says so, a connect or
  disconnect it sent is a dashed line ("connecting…", "disconnecting…"), and after 90 s without an
  answer it is given up with a notice. A machine card says "via <name>" for each card it goes
  through.
- **Connect** by dragging the port on a machine card's left edge onto a card (the access cards
  stand in a column left of the machines), or from the card's
  ⋯ menu ("Connect to…"). Both open a small popover offering the providers the card can serve and
  the machine has, each one it can't serve shown with the reason. It asks for a key only when the
  profile has no key reference and the machine has none for it. It sends what the settings send:
  `endpoint.set` with the key sealed in the browser to that machine (`setEndpointOn`; the field is
  emptied before anything is sent), or, for the gateway, the relay's join (its client key is sealed
  by the gateway's computer, so no key is asked for; `GatewayNotice` is in the popover).
- **Disconnect** from the button on a hovered line, asked once more: `endpoint.remove`, or the
  gateway's leave. Machine settings work as before.
- **Model access first.** A machine card whose providers need a login offers roll's gateway
  before a sign-in (docs/code/gateway.md, "One click"): "Set up model access" when the owner has
  none (a sandbox rented for it and every machine joined, quietly: one line while it runs, Try
  again if it fails), "Use roll gateway on <machine>" when it has one, or "Joining…" for a new
  sandbox `new_sandboxes` joins. "Sign in on this machine only" leads to the provider's own login.
  Accounts come when they're wanted: the gateway's card lists your accounts per provider
  (Connect, or Manage and "Add another"), each opening one chooser, the subscription first, then
  an API key, then a custom endpoint. A machine that sends a provider through the gateway with
  nothing there for it says so in one quiet line on its card ("No Claude account yet · Connect",
  to the gateway's card), and the launcher offers "Connect <provider>" itself.
  Machine settings › Endpoints leads the same way, with every other endpoint behind "Custom
  endpoint".
- **+ Add** in the canvas toolbar adds a machine (a sandbox, or your computer: the add-machine
  dialog on that tab), Model access (one click while there's no gateway, its settings once there
  is one; first, the way in), a custom endpoint profile (the owner's settings with a new profile
  open), or, last, "CLIProxyAPI pool": for an org with no pool, a sandbox rented for it and the
  pool made there (`lib/pool-host.ts`), then its sign-ins open; with one, its settings. A person's
  own owner is told that a pool is an org's, with a link to making one.

## Owner settings

What follows the user to every device (T3's client settings that roll has a use for) is one
document per owner, kept by roll beside the canvas's (`GET`/`PUT /v1/code/agents/{owner}/settings`,
`agents/docs.rs`): opaque JSON of at most 32 KiB, saved over a revision, and announced on the event
stream as `settings`, so open devices load it again. `lib/owner-settings.ts` is its schema (keys it
doesn't know are kept). Agent tokens read it but never change it. It opens beside the canvas
(`/dashboard/agents/settings/owner`) from the agents header's gear and ⌘, (T3's desktop menu shortcut; on
every page), and links to each machine's settings.

**Every T3 setting, and where it lives in roll.** Machine: in the daemon (above). Owner: in the
owner's document. Project: `Project.settings` ("Project settings"). Not applicable: what roll's
dashboard or desktop app already decides, or features roll doesn't have.

| T3 setting | roll | Where |
|---|---|---|
| Providers: enabled, display name, binary path, home path (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`), launch args, environment | on/off, binary, extra arguments, environment (home paths are variables); names are the daemon's | machine |
| Provider secrets (API keys, `secretProviders`, sensitive env) | endpoints: keys sealed to the daemon from roll, a 1Password reference read on the machine, or a roll secrets reference the relay sends sealed ("Endpoints"); `config.toml` stays the machine's own | machine (sealed) |
| Custom models (`customModels`), hidden models, model order | custom models; hiding and ordering: not applicable (the picker sorts favourites first) | machine |
| Claude's "Auto-compact after" (`autoCompactWindow`), idle compaction (`idleCompaction`, per instance over Providers > Advanced) | `auto_compact_window`, `idle_compaction` on the provider (Claude), over the machine's `idle_compaction` | machine |
| Favourite models (`favorites`) and roll's recent models | `favorite_models`, `recent_models` (localStorage is the cache; `agents-models.ts`) | owner |
| New agent layout | `launcher_layout` selects Command bar (`command_bar`, the default) or Single line (`single_line`) | owner |
| Default model (`defaultModelSelection`), permissions (`defaultRuntimeMode`), workspace (`defaultThreadEnvMode`), plan mode | new-thread defaults: project, then machine, then owner (`newThreadDefaults`) | project, machine, owner |
| Worktrees: `worktreesDirectory`, `branchNamePrefix` | worktree folder, branch prefix | machine |
| `branchNamingMode`, `newWorktreesStartFromOrigin`, `worktreeSubmodules` | not a setting: branches are `<prefix>/<title>`, from the checkout's HEAD, or from its upstream as last fetched when HEAD is only behind it (auto-pull refused over local changes; a stale base made every first publish conflict) | — |
| `worktreeCleanup`, `storageCleanup.worktreeSettledAfterDays`, `worktreeKeepWhen` | `ProjectSettings.cleanup` (`worktree_after_days`, `keep`: uncommitted changes or any local files), "Clean up now" (`project.cleanup`) ("Settling") | project |
| `storageCleanup.worktreeAfterDays`, `worktreeOnMerge`, `worktreeUnchanged`, `worktreeOnDelete`, browser artifacts, rotated logs | not applicable (an inactive or merged thread settles and then its settled rule applies; delete removes a clean worktree; no browser artifacts or rotated logs) | — |
| Git identity for commits | `git_name`, `git_email` for publishing | machine |
| `defaultAutoPull`, `automaticGitFetchInterval` | auto-pull per project; how often it fetches (`pull_every`) | project, machine |
| Add project starts in (`addProjectBaseDirectory`) | the clone folder (`clone_dir`); folders start at the machine's home | machine |
| Delegation (T3's orchestrator limits) | subagent depth, tasks per thread | machine |
| `notificationMode`, `inAppNotificationsEnabled` | notifications: off, notifications, sound, both (the browser; the desktop app notifies itself) | owner |
| `confirmThreadDelete` | confirm before deleting a thread | owner |
| `confirmThreadArchive`, `confirmThreadUnpin`, `confirmQuit` | not applicable (archive is undoable from its toast; no pins; the desktop app quits from its tray) | — |
| `sendShortcut` | send with Enter or ⌘/Ctrl+Enter | owner |
| `followUpBehavior` | while a run is going: queue or steer | owner |
| Keybindings | the shortcuts, listed (not rebindable) | owner (read-only) |
| Theme, contrast, glass, fonts, chat width, word wrap, timestamps, effort display, math | not applicable: the dashboard's theme and type | — |
| Auto-settle after days, on merge, keep PRs (`sidebarAutoSettleAfterDays`, `sidebarAutoSettleOnMerge`, `sidebarAutoSettleKeepPullRequests`) | `ProjectSettings.auto_settle` (`after_days`, `on_land`, `keep_changes`) ("Settling") | project |
| Snooze presets, sidebar grouping and order, working shelf | T3's snooze presets as they are; the threads sidebar groups by project, newest first | — |
| Text generation model, thread title instructions, response streaming | not applicable (titles come from the first message; streaming is always on) | — |
| Diffs & PRs (layout, whitespace, colours, open in app), source control writing style, review guides | not applicable yet (roll code's review is its own) | — |
| Browser, devices, SnapShots, scheduled tasks, environments, sharing, labs, maintenance, update checks | not applicable (no browser or device tools; sharing is `shares`; the CLI updates itself) | — |
| Rename, remove, sandbox size/start/stop/delete, provider logins | in the machine's panel (still on its card) | machine |
| Project icon (`projectIcon`: lucide, emoji, monogram) and `faviconPath` | colour, and icon: logo, monogram, emoji or a picture in the project ("Identity"); no lucide icons (the logo or monogram reads better at 14px) | project |
| — (roll's own) | a machine's colour and kind ("Identity") | machine (on the relay) |

**Search** is T3's `settingsSearch.ts` (`lib/settings-search.ts`): every word of the query in a
row's title, section or search terms (accents and case ignored), the title ranked first; matching
rows stay in their sections, a provider's card opens on a match inside it, and `/` or ⌘F focus it.

## Sandboxes

A sandbox is a machine roll hosts: a container running `roll agent up` with a machine token, so it
appears on the canvas like any other machine (`Machine.sandbox`: size, status, price). It's the
product for people who don't want to connect their own machine. Hosted, it runs on roll's own
machine fleet (the `machines` backend) at roll billing's list price, billed to the account of the
namespace it's for (an org's, or the person's own) and held to that account's plan ("Billing on
roll's machines" below). A person sees one price for a size, a running hour, and what it costs
asleep; never where it runs or what it costs roll, and an error from the backend reaches them as
roll's own words, its detail in the server's log ("Errors" below). It runs only while its agents
work: it sleeps when idle and wakes when an agent needs it ("Sleep and wake" below). It's charged
from the first time its daemon connects: a sandbox that never reaches roll is never billed. Code:
`code-control/src/agents/sandbox/`; routes: docs/code/http-api.md, "Sandboxes".

- **From a bot chat.** A bot in the owner's or admin's signed-in chat can inspect the owner's
  sandboxes, rates and usage. Creating, starting, stopping, updating or deleting one requires a
  decision on the specific card in that person's chat. It expires in ten minutes. The operation
  rechecks the owner, target, image and price, then records the result on the card. Only name
  and size can be proposed when creating a sandbox. Credentials stay in the dashboard.
- **Updating a sandbox.** A stopped sandbox takes the current image automatically on its next
  cold start, and so does one whose daemon never connected, however machines shows it (there is no
  memory to keep, and the image may be why). Any other running or sleeping one keeps its image until you choose **Update** in its
  settings or its ⋯ menu, or run `roll agent machine --owner acme update <name-or-id>`.
  This stops running processes and restarts the sandbox and any gateway it hosts. A sleeping
  sandbox loses its saved memory and boots fresh on the next wake. Home and disk volumes,
  machine identity, size and settings stay. Changes to the root filesystem, files in `/tmp`
  and a VM's scratch disk are lost. Asking again for the same image does nothing.
  The reconciler records the image reported by the backend in `agent_sandboxes.image`, including
  for older sandboxes. While `image_pending` is true the reported image is the requested one.
  roll remembers that target until a host boots it, even across a server restart. If a pull
  fails, machines clears the pending flag and restores the old image when it emits `image_failed`.
  roll detects that fallback from the machine view and offers **Update** again. The sandbox
  keeps running on the old image. An older host may leave an update pending until it upgrades.
- **A gateway's sandbox updates itself.** A wake resumes the old process from saved memory, so the
  sandbox that hosts its owner's model gateway would stay on an old roll for good. The reconciler
  moves it to the current image while it's asleep, without waking it: the next request boots the new
  one, which takes longer than an ordinary wake. It waits while a thread there is under way or
  waiting on someone, or a terminal is open (that memory is someone's work), and it doesn't retry an
  image that failed to load. A gateway that never sleeps is updated by hand (docs/code/gateway.md,
  "Update the gateway"). A bot's own sandbox (docs/code/bots.md, "Its own sandbox") is moved the same
  way, once: while its daemon's last hello doesn't name `bot.no_memory` or `bot.sealed`.
- **Copies.** A new sandbox can start as a copy of one the owner has (`copy_of`; **Make copies…** in
  its ⋯ menu makes up to twenty at once, `build-2`, `build-3`…), so ten of them start with the same
  checkouts, tools and finished builds. Only on roll's machines, once a server that's up can do it
  (asked each minute; `copies` in the list): the copies
  share every chunk of the disk neither has changed, so nothing is copied and one takes as long as
  a cold start.
  - **What comes along**: the home and disk volumes, as last written back (seconds ago, when it's
    running), the size, and the variables it was made with. Values from roll secrets stay under
    whoever copied them into the first one: read again as they may now, taken out once they may
    not. Running programs, memory and `/tmp` don't come along. One that just stopped is copied once
    its last writes are kept; the copy says `creating` meanwhile.
  - **It's a machine of its own.** roll gives it its own id and token and sets `ROLL_AGENT_COPY`. Its
    daemon, before it opens anything, forgets what was the other machine's
    (`agent-host/src/copied.rs`): threads and their records, the seal key and what's sealed to it,
    and the gateway's and the pool's sign-ins, which live on one machine only. A login file on the
    disk is ignored when it's another machine's. Projects stay, under new ids. This happens once;
    a copy of a copy does it again.
  - **What people keep in the home comes along as it is**, a provider CLI's own sign-in included: roll
    never reads those. Both sandboxes are then signed in with it, and a provider that rotates a
    sign-in may sign one of them out.
- **Backends** implement `SandboxBackend` (create, find by roll's id, status, start, stop, sleep, update,
  delete; all idempotent; `sleep` is a stop unless the backend has something that wakes faster):
  - **machines** (the hosted product, `sandbox/machines.rs`): machines on roll's own fleet through
    the machines service's API (`ROLL_MACHINES_URL`, default `https://machines.roll.sh`), the default
    whenever `ROLL_MACHINES_API_KEY` (a tenant key, `mk_…`) is set. A machine boots
    `ROLL_MACHINES_IMAGE`, the image built from `deploy/agent/Dockerfile` and pinned by digest (a tag
    is refused), with its disk on `/home/roll`, public egress (the service always blocks private,
    metadata and other machines' addresses), `metadata.roll_sandbox` = roll's id, the size
    (`memory_mb` = GB × 1024) and its tier, in the billing `account` that pays for it. The env goes
    in the machine's write-only `env`. A create whose answer was lost is found again by
    `GET /v1/machines?metadata.roll_sandbox=<id>`; the sweep lists every machine and leaves out
    those being deleted or asked to be. Sleeping is the service's (`POST …/sleep`: a memory
    checkpoint that wakes in about 200 ms), and a start wakes it. A start with copied secrets read
    again sends only that change (`env_change`: `set` and `unset`, merged into what the machine was
    made with). The service discards a sleeping machine's checkpoint and boots with the new env
    in response to that one request. While a
    machine's `desired` and `state` disagree (asked to run but still asleep, or the other way) it's
    on its way, and the reconciler waits, unless machines says no host could take it (`error`
    `no_capacity` or `adopt_failed`): then it's `starting` with why, and asked to start again at
    every look until a host has room. Errors: unreachable, 5xx, `no_capacity`, 409
    `invalid_state` and the tenant's own 429 are retried; 400 `invalid_spec` and 401 aren't. A
    refusal by the account's plan (429 `limit_reached` / `rate_limited`, 403 `size_not_allowed` /
    `account_suspended`, 402) is a plan limit ("Billing on roll's machines"). The key goes only to
    the service, never into `Debug`, a log or an error; every call has timeouts, follows no
    redirects and reads a bounded body. Tests use a mock service.
    - The image: `.github/workflows/agent-image.yml` builds `deploy/agent/Dockerfile` for the
      fleet's architecture (linux/amd64) and pushes it to roll cloud's public ECR repository
      (`roll-agent`, the stack's `AgentImageRepo`), which machines pull anonymously. It runs on
      every merge to main that changes what the image is made of (`deploy/agent/inputs.sh`: the
      `roll` binary's crates and everything they depend on, and `deploy/agent/`, which pins the
      proxy release and the provider CLIs); a merge that changed none of it reuses the image
      tagged `inputs-<hash>`. `roll` is built outside Docker with the fleet deploy's compiler
      cache. It's then started both ways roll's machines start it (`deploy/agent/smoke.sh`, under the
      fleet's gVisor release: as root with three capabilities, where it must run as two users and
      the agent's commands must run sealed, and as uid 1000 with none, as older sandboxes are), and one that doesn't stay up is never
      published.
      Only after that does it publish the digest to the servers:
      `releases/agent-image.json` (`{"image": "<repo>@sha256:<digest>", "commit": …, "layout": "two-users"}`,
      the layout from the image's label) in the data bucket, which only the deploy role writes. Every server reads it again each minute
      (`ROLL_MACHINES_IMAGE_FROM`, by default the fleet's releases, `ROLL_SWAP_SOURCE`) and boots
      new sandboxes on it, moves updated ones to it and warms the hosts with it; a published
      image must be pinned by digest and in `ROLL_MACHINES_IMAGE`'s repository. Nothing
      published (or no source) is `ROLL_MACHINES_IMAGE` (the stack's `MachinesImage`), the
      fallback, and a pin that can't be read or used keeps the image the server has. No deploy
      waits for the image, and no stack update is needed for a new one. On startup each server checks
      `GET /v1/images/warm` in the background and sends
      `PUT /v1/images/warm` with the current digest first and the previous one while sandboxes
      still use it. Every host can pull ahead of the first create. Failures retry with exponential
      backoff up to a minute between attempts. Updating a machine sends only the configured
      image to `POST /v1/machines/{id}/image`. A running sandbox with copied secrets stops first
      so its cold start can refresh them as the copier.
    - **Tiers**: a size is `shared` (gVisor, a shared kernel; every backend) or `vm` (a microVM with
      its own kernel, so Docker runs natively; this backend only). With it the default sizes are
      `standard` (2 vCPU, 4 GB, 8 GB disk), `large` (4, 8, 16) and `xlarge` (4, 16, 32), shared, and
      `vm` (2, 4, 8) and `vm-large` (4, 8, 16). `ROLL_SANDBOX_SIZES` names a tier after the numbers
      (`box=2:4:8@vm`; none is `shared`), and a `vm` size with any other backend is a config error.
      So is a size whose disk is past what machines allow its memory (16 GB per GB, at most 256 GB:
      docs/billing.md, "Plans"); the plan's largest disk can hold it lower (`max_disk_gb`). It's the disk they start with:
      it grows ("Room on the disk").
  - **docker** (self-hosted and development): the `docker` CLI; no new privileges, every capability
    dropped but CAP_SETUID, CAP_SETGID and CAP_KILL (what the daemon needs to run agents as their
    own user, "Two users" below), memory (no swap), CPU and process limits, an init, a named volume for `/home/roll`, no
    Docker socket, `runsc` (gVisor) when Docker has it (`ROLL_SANDBOX_RUNTIME`). The env goes in
    through a 0600 env file removed after `docker run`. Change `ROLL_SANDBOX_IMAGE` to a new
    reference to offer an update. Nothing publishes one for a self-hosted server: keep the image
    current by building `deploy/agent/Dockerfile` from the release you run (its `roll` must be as
    new as the server for bots' features) and setting `ROLL_SANDBOX_IMAGE` to it by digest,
    then restarting the server. The replacement uses the same named home volume and env.
    Files outside the home volume belong to the old container's writable layer.
    - Network: a bridge of their own, `roll-sandboxes`, made on first use with traffic between
      its containers off (`enable_icc=false`), so sandboxes can't reach each other; or the
      operator's `ROLL_SANDBOX_DOCKER_NETWORK` (never `host` or another container's).
      `host.docker.internal` only with `ROLL_SANDBOX_DOCKER_HOST_GATEWAY=1`. A bridge still routes
      to the host's addresses and to cloud metadata (`169.254.169.254`), and only a firewall rule
      stops that; roll never changes the host's firewall, so the operator adds it, e.g.
      `iptables -I DOCKER-USER -s <the network's subnet> -d 169.254.169.254 -j DROP` and the same
      for the host's own addresses (allow the roll API's port first if it runs on that host).
    - Disk: Docker's local volume driver can't cap the home volume, so `disk_gb` isn't enforced
      there. `ROLL_SANDBOX_DOCKER_DISK_LIMIT=1` caps each container's writable layer
      (`--storage-opt size=<disk_gb>G`) on storage drivers that support it (overlay2 on xfs with
      `pquota`, btrfs, zfs). machines enforce the size's disk themselves.
  - **fargate** (roll cloud's fleet, `ROLL_SANDBOX_BACKEND=fargate` with `ROLL_CODE_RUNNER=fargate`;
    `code-preview/src/sandbox.rs`): a running sandbox is one Fargate task of the stack's sandbox
    template named `roll-sbx-<id>`, with a task role that has no permissions, in the isolated
    subnets and security group (docs/cloud/README.md, "Isolated work"). Stopped or asleep is no
    task. The env is kept sealed with `ROLL_SECRET_KEY` in S3 (`code/sandboxes/<id>.sealed`) until
    the sandbox is deleted, since every start needs it again, and goes to the task in a bundle
    behind a short presigned URL, never in the `RunTask` request; `fetch` writes it to
    `/roll/env`, which the image's static entrypoint reads and removes before anything dynamic runs
    ("Two users"). After a deployment-key rotation
    roll code's reseal (`code-control/src/reseal.rs`, the cluster singleton `reseal`) seals each
    kept env that only an older key opens again with the new one, a page of 250 after a cursor,
    each replaced only while it's still the object read (S3's `If-Match` on its ETag), so a start
    that wrote it meanwhile wins; a bucket without conditional puts gets none replaced and the
    reseal never reports done (docs/secrets.md, "Key rotation"). Its home is the task's storage:
    a sleep loses it (provider logins, `agent.db`); an EFS access point per sandbox would keep it.
- **The image** is `deploy/agent/Dockerfile`: the users `roll` (the daemon) and `agent` (what
  agents run, "Two users" below), the `roll` CLI built from
  this repository, git, node, ripgrep, what projects need to compile (C and C++ with the mold
  linker, cmake, pkg-config, OpenSSL's and zlib's headers, Python's venv, pip and headers, protoc,
  and rustup: the first `cargo` installs the project's own Rust in the home), gh, psql, sqlite3,
  rsync, and the codex and claude CLIs at pinned versions,
  `IS_SANDBOX=1`, and a pinned CLIProxyAPI release for hosting an org's pool, named by
  `ROLL_AGENT_POOL=/etc/roll/pool.toml` (docs/code/bots.md §8.6, "The pool"). Its command is `roll agent up`, which, with no login file, takes the machine token
  from `ROLL_AGENT_TOKEN` (and `ROLL_API_URL`, `ROLL_AGENT_MACHINE`, `ROLL_AGENT_OWNER`,
  `ROLL_AGENT_NAME`) and starts again without those variables, so neither the providers and
  terminals it starts nor its own `/proc/<pid>/environ` (which unsetting a variable doesn't change,
  and which the user's other processes can read) hold the token: it writes what it took to a pipe,
  execs itself (same pid) with `ROLL_AGENT_LOGIN_FD` naming the pipe, and reads the login back
  from it. The token is never written to disk. With a login file the file wins, and the variables
  are dropped the same way. Providers and terminals run as another user ("Two users" below), so
  they can't read the daemon's `/proc` or its data either.
- **`localhost`** needs no name server: roll's machines come without `/etc/hosts`, so `roll agent up`
  writes one while it is still root (`agent_host::user`): `localhost` and the machine's own name, with
  `::1` only where the machine has it. A file that is there stays (Docker and Fargate bring their own).
  `*.localhost`, and sandboxes that don't start as root, are answered by the image's
  `libnss-myhostname`. A sandbox gets both at its next start on a new image.
- **Creating** makes the machine and its token at once and records the sandbox as `creating`; the
  token and the owner's env (provider keys such as `ANTHROPIC_API_KEY`) are sealed with
  `ROLL_SECRET_KEY`, bound to the sandbox, until the backend has them, then dropped. They go to the
  backend and nowhere else. Values copied from roll secrets (`secrets`) aren't sealed: the
  reconciler reads them as their copier may at the create and again at each start, and hands them
  to the backend the same way (`SandboxBackend::start_with`: docker a new container on the home
  volume, fargate its kept env, machines an `env_change` on its start), so a
  rotated value reaches the sandbox and a revoked one leaves it (docs/code/http-api.md,
  "Sandboxes").
- **The reconciler** (one per owner, on the node holding `agents:<owner id>`; kicked by the
  owner's requests, started by taking the lease, on a single node by `Code::start_sandboxes`)
  looks every 30 s. A create or command wake gets its own look under the same per-sandbox lock
  so it can start while another machine is busy. The first hello during a boot or wake triggers
  a fresh look. The relay publishes online immediately, and the backend confirms running for
  metering. The reconciler creates what isn't created yet (retrying capacity errors, adopting a create
  whose answer was lost by roll's id, failing one the backend refuses or that takes over 15
  minutes), starts a sandbox that should run but stopped on its own, puts an idle one to sleep,
  records the backend's status into
  the sandbox and its machine (a `machine` event when it changes), and deletes. A sandbox's machine
  being removed deletes the sandbox; deleting a sandbox revokes its machine once the backend has
  deleted it. The lease isn't let go as idle while the owner has sandboxes.
- **The sweep** (`Code::sweep_sandboxes`, every 10 minutes on the node holding the
  `sandbox-sweep` singleton) lists what the backend holds tagged with roll's ids and deletes
  strays, so a create whose answer was lost never leaves a paid instance running with a token in
  it: one whose sandbox was deleted (a delete that came before the create showed up; its machine,
  and so its token, was revoked then), one whose sandbox failed before it was made, and a second
  one of a sandbox that has its instance. One tagged with a sandbox this server doesn't know is
  logged and left alone: another deployment may share the account (roll never removes sandbox
  rows, so its own are always known).
- **Metering**: each backend says what an hour of a size costs (`SandboxBackend::hourly_cost`),
  running and stopped, and that, with the operator's markup on backends that aren't roll's
  (`ROLL_SANDBOX_MARKUP_PERCENT`; a config error on machines), is its price
  (`code-control/src/pricing.rs`, for any compute roll passes on: integer nano-dollars, rounded
  once). The API, the canvas and MCP show only the price (`SandboxPrice`: `running`, `stopped`):
  - **machines**: roll billing's list prices (`roll_billing::machines::Prices`, docs/billing.md),
    asked through `machines::list_price` (a size's month added up, then made an hour once); no
    price is kept in the backend. Asleep or stopped it's the disk alone, which the plan has some of
    for free: the list says how much (`asleep_free_gb`), and a month's `price_usd` leaves it out by
    billing's own rule (`roll_billing::machines::asleep_free`). What's charged is roll
    billing's, from machines' own usage feed (per millisecond, to the account); the backend's
    figures are what the canvas shows. `ROLL_SANDBOX_MARKUP_PERCENT`, `ROLL_SANDBOX_RATES` or a
    size's cost with this backend is a config error.
  - **fargate**: AWS's on-demand Linux/ARM64 rates for the size the task runs at (`fargate_size`
    rounds a size up to one Fargate has), plus ephemeral storage past what every task gets; built
    in for us-east-1 and eu-west-1 from AWS's price list. Elsewhere `ROLL_SANDBOX_RATES` is
    needed, or rolld won't start sandboxes. Stopped is no task, so nothing.
  - **docker** (self-hosted): the operator says what a running hour of a size costs them (the
    fourth field of `ROLL_SANDBOX_SIZES`, cents, decimals allowed), or each resource
    (`ROLL_SANDBOX_RATES`); with neither it's free.

  `ROLL_SANDBOX_RATES` (`vcpu=…,memory_gb=…,disk_gb=…,disk_gb_stopped=…`, dollars an hour)
  replaces a backend's built-in rates, and a size's stated cost wins over both for its running
  hour.

  Each look charges the time since the look before (split at UTC month boundaries) at the rates
  that look took, as what it found the sandbox doing: running, or stopped (asleep too) at the
  stopped rate. A look then takes the rates of now (`agent_sandboxes`' `*_cost_nanos`,
  `markup_percent`), so a change of rate, markup or backend counts from that look and the hours
  before keep theirs; a request that moves it on (a start, a stop, a delete) charges the time up to
  it first. `agent_sandbox_usage` keeps each month's running and stopped time and what it's
  charged (`price_nanos`, beside the backend's cost for the operator); `GET …/sandboxes/usage`
  shows the time and the price. On the backends other than machines there's no payment processor.
- **Errors** a person sees are roll's: `reconcile.rs` turns what the backend said into one of a
  few sentences (try again soon, every server is full, refused, failed; a plan limit names the
  limit) and logs the
  backend's own words with the sandbox's id. A sandbox made on a backend this server no longer
  runs (the agent37 backend's, before roll's machines) fails with roll's words and deletes without
  calling any backend; the server logs its backend and id, for the operator to delete it there.
- **Billing on roll's machines** (`sandbox/billing.rs`; docs/billing.md): a machine is in a
  billing account, and roll billing charges it from machines' usage feed and holds it to the
  account's plan through machines' quotas.
  - **The account** is a namespace's (`roll_workspace::Namespace::of`): the namespace of the
    workspace project the sandbox was made for (`project` on create, one of the owner's own
    namespace; the canvas's "New sandbox for this project" sends the one workspace project that
    holds the project's repo, when the repo is the owner's), else its owner's: an org's roll code owner bills the org (`org_…`), a person's own
    owner bills them (`usr_…`). The operator's namespace is roll's own account (`roll`), which
    roll billing doesn't bill. rolld says whose namespace an owner or project is
    (`Namespaces`, read at every create and look, never cached); without it every sandbox is
    roll's.
  - **Before each create** roll billing is asked: a reached spend cap answers the create 402
    `spend_cap_reached` (`plan_limit` in the body), and fails a create the reconciler still had to
    make; `ensure_account` makes the account (on `free`) and sets its quotas at machines before its
    first machine is made there, so machines never holds an account to nothing.
  - **Moves**: each look resolves the account again. When it's another than the one the machine is
    in (the project moved into an org, or a machine from before accounts), the new account is
    ensured and the machine moved (`PUT /v1/machines/{id}/account`). rolld kicks the looks of a
    project at its `project.transfer`, so it moves at once.
  - **Limits come from the plan**, as machines' quotas: a refusal is kept on the sandbox as
    `plan_limit` (`code`, `limit`, `account`, `retry_after`) with an error naming the limit. A 429
    (`limit_reached`: `awake`, `machines`, `vm_memory_gb`; `rate_limited`: `creates_per_minute`,
    `creates_per_day`) is transient: the sandbox stays `creating` (or stopped) and isn't tried
    again before its `Retry-After`. A 403 (`size_not_allowed`: `tiers`, `max_shared`, `max_vm`,
    `max_disk_gb`; `account_suspended`) and a 402 fail it until the plan changes. The canvas names
    the limit and links to the account's billing page (`/dashboard/settings/billing`, or
    `/dashboard/orgs/<org>/billing`).
- **Limits** (config): sandboxes per owner (`ROLL_SANDBOX_MAX_PER_OWNER`, 5; none past an
  owner's machines for an account roll billing holds to no plan, roll's own: docs/billing.md,
  "roll's own accounts"), sizes
  (`ROLL_SANDBOX_SIZES`, `name=cpu:memory_gb:disk_gb[:cost][@shared|@vm]`), the URL sandboxes connect to
  (`ROLL_SANDBOX_API_URL`, default the API URL).

**Running commands** (`sandbox/runs.rs`, the daemon's `agent-host/src/runs.rs`). Anyone who manages the
owner, or an agent with their token, runs a command on a sandbox from outside it: `roll sandbox` in
a terminal, `agents_run_sandbox_command` and the tools beside it over MCP, `POST …/runs` over HTTP.
The daemon runs it as the agent user, in a process group of its own; the relay only checks the
caller, wakes the sandbox and carries the request over a stream of its own (`TunnelTarget::Runs`).
It never reads or logs a command's output or a file.

- **It goes on by itself.** Its output is kept on the sandbox and read by offset, so a connection
  that breaks, or a tool call that has to answer, loses nothing. The caller can name it (`id`): sent
  twice, it runs once.
- **It ends.** Every command has a time limit, an hour unless it says (a day at most). At the limit, or
  when it's stopped, everything it started ends with it.
- **The sandbox is up while it runs**, and its lifetime starts again. The daemon says how many are
  running with what the machine uses (`MachineUsage.runs`). What a command left in the background
  doesn't count.
- **One-time work** is a sandbox with a short life, not a kind of its own: `temporary: {idle_hours: 1}`
  and `idle_minutes: 5`. `roll sandbox run -- npm run build` makes one, sends the folder it's run in
  (without `.git`, `.env` files and what git ignores), runs the command, brings back what `--get`
  names, and deletes it. When the command fails, the sandbox is stopped and kept for its hour, to
  look inside. If the caller vanishes at any point, the sandbox still goes by itself.
- **It answers before a proxy gives up.** A request waits at most 75 s for its sandbox to wake
  (`Code::wake_for_request`), then answers `503`: the sandbox goes on waking, and asked again it's
  likely up (the CLI asks again by itself).
- **An older sandbox says so.** A daemon that answers these streams names `sandbox.runs` among its
  features. One without it gets 15 s to answer (those from before 27 December 2026 leave a stream they
  don't know unanswered), then the caller is told to update the sandbox: `roll sandbox update`,
  `agents_update_sandbox` or its menu in the dashboard. Its files stay.
- **An agent's sandbox is temporary unless a person wants it kept.** `roll sandbox create` and
  `agents_create_sandbox` make one that's deleted once nobody has used it for 3 days (`--keep`, `keep`), or after 30 idle
  minutes (`--temporary`, `temporary`);
  their answers say when it sleeps and when it goes.

**Sleep and wake** (`sandbox/wake.rs`). Compute is billed per running hour, so a sandbox runs only
while its agents work: it stops when it's idle or only waiting on its user, and everything about it stays
on the server meanwhile.

- **Idle** means no thread of the machine is `starting` or `running` in the mirror (and the machine
  is connected: offline, the mirror's statuses are the daemon's last word, not work going on). A
  thread only `waiting` on its user is idle: it was asked to wait. A delegating parent isn't idle
  while its children run, because the children are threads of the machine too. Activity the relay
  sees go by also counts: a command run on it from outside, for as long as it runs; a command for the machine (as it goes out and as its reply comes), and
  terminal output (provider logins happen in a terminal). It's noted in memory and folded into
  the sandbox's durable `last_active_at` at each look; a busy look, a wake and an owner's start
  set it too, and so does coming up (its status becoming `running`), so the window starts once
  it's running however long it took to start.
- **A stuck thread** doesn't keep it up for good. When a thread says it runs and its machine has shown
  nothing for `ROLL_SANDBOX_STUCK_STOP` (2 h; `0`: never) - no record, no output, under 5% CPU, no
  command run from outside - it stops counting, and the sandbox sleeps an idle window later. Its owner
  gets a notice; a message to the thread wakes it.
- **Sleeping**: the owner's reconciler stops a running sandbox once nothing happened for
  `ROLL_SANDBOX_IDLE_STOP` (30 min; `0` turns sleeping off), or its own `idle_minutes`. Its desired state becomes `asleep`
  (`Sandbox.status` `stopped`, `stopped_reason: idle`), apart from the owner's stop (`stopped`,
  `stopped_reason: owner`); both are in the API and in `SandboxInfo` on the machine. On roll's
  machines it's the service's sleep (a memory checkpoint; disk-only billing, like a stop) and an
  owner's stop is a stop; elsewhere both stop it. roll drives stop and start itself. A reconciler that just started on a node (a restart, or the
  owner's lease moving) never puts a sandbox to sleep sooner than one window after it started:
  what the previous one saw since the last durable write is lost.
- **Waking**: a command to a sandbox machine that's asleep, stopped by its owner or on its way down
  (`message.send`, `thread.create`, `request.respond`, `terminal.open`, `run.interrupt`, `diff.get`,
  `fs.*`, anything through `/commands`, the MCP tools that call it, and new projects) sets it running
  (`starting` on the stream, so every open canvas pulses it), kicks the reconciler, and holds the
  request until the daemon's link is up: a link newer than the one the stop left behind, at most
  `ROLL_SANDBOX_WAKE_TIMEOUT` (180 s). Then the command goes out once, with the usual idempotency:
  the daemon replies only after it has sent every record up to its newest `seq`, its replay
  included, so a client that has the reply finds the woken machine's records. A wake that runs out
  answers `machine_offline` ("still waking up"; the sandbox keeps waking and the same id is safe to
  send again). Clients just wait for the HTTP request (the dashboard's commands have no timeout of
  their own), rather than retrying a "waking" answer. A deleted or deleting (or failed) sandbox
  never wakes.
- **The race**: a command notes its activity before it reads the desired state, and the reconciler
  puts a sandbox to sleep only if `last_active_at` hasn't moved, then reads the notes again (and
  undoes it if one came in): either the command sees the sandbox asleep and wakes it, or the
  reconciler sees the command. A wake takes the sandbox's lock, so a stop in progress finishes first.
- **Nothing is lost while it sleeps**. The mirror keeps every record, so the machine's threads,
  transcripts, requests and terminals still show, with their statuses. `docker stop`'s SIGTERM and
  a machine's stop let `roll agent up` stop cleanly (`Host::shutdown`, 5 s): a run waiting on its user
  is parked as it is (still `waiting`, its requests pending and answerable, its queue kept), any
  other run is interrupted, every provider session is closed (providers write their conversations
  out), and terminals end (`exited`). Then the link sends the records it wrote and closes once the
  relay has acknowledged them (`relay::DRAIN`, 3 s); commands that come meanwhile aren't run (the
  relay sends them again on the next link). A request answered after the wake resumes the
  conversation ("Requests across a restart", in the domain model).

**Previews** (`sandbox/ports.rs`, `agent-host/src/ports.rs`). What an agent or a person starts on a
sandbox opens in a browser at `https://sbx-<machine>-<port>.<preview domain>`
(`Config::sandbox_preview_url`; `roll.site` in the cloud, `preview.localhost` on one's own server).
Nothing to set up, and the sandbox opens no port to the internet: the relay carries each request
over the link its daemon keeps open.

- **On the card**: the daemon says what listens on it with its usage (`MachineUsage.ports`), read
  from the kernel's own table (nothing is probed), each by its program's name (`vite`,
  `next-server`). Not databases and other things that aren't pages, nor ports from 32768 up, which
  tools take for themselves; those open too when their address is typed. A click opens it
  (`components/agents/sandbox-ports.tsx`).
- **Who gets in**: people signed in to roll who manage the owner. A page load without a session of
  that address goes to `/dashboard/agents/visit`, which gets a one-use ticket (a minute, bound to
  that browser) for a host-only cookie of 12 hours. It ends within seconds of signing out of roll or
  of leaving the owner. roll's own session never reaches a preview's host. The card's lock shares
  one port with anyone who has the link (`public_ports`), and takes it back at once; bots can't.
- **The app reads it's on localhost**: `Host`, `Origin` and `Referer` say `http://localhost:<port>`,
  and a redirect or an allowed origin there comes back as the address, so a dev server that refuses
  other hosts needs no setting. Live reload works (WebSockets), and no body is capped.
- **Sleep**: opening a page wakes a sandbox that's asleep and keeps it up, and so does what isn't a
  browser (a webhook). What the page asks for by itself counts for an hour after someone opened it; a page that
  reloads itself and live reload's socket never do, so a forgotten tab doesn't keep it running (and
  charged for). That tab says the sandbox is asleep, with a link that wakes it. One its owner stopped
  isn't woken.
- One sandbox answers 40 requests at once (more wait their turn) and holds 32 WebSockets.

**Logging providers in.** The owner signs the providers in from the machine's card, without a
terminal in the way (`components/agents/sign-in.tsx`, `lib/agents-login.ts`): "Sign in to Claude
Code" opens a hidden terminal running the provider's own plain login (`claude auth login`, which
skips Claude Code's first-run theme picker; `codex login --device-auth` on a sandbox, `codex login`
on a computer), reads the sign-in page's link (and Codex's one-time code) from what it prints, and
shows them as a button and a code to copy; Claude's page answers with a code the person pastes into
the card, which types it into that terminal. The card says when the daemon sees the provider
logged in ("Signed in") or why not (the provider's own error, with Codex's "turn device sign-in on"
hint), and "Show terminal" puts the terminal on the canvas for anything it didn't foresee. Both
are browserless flows that print a URL and take a code; the authorization is the provider's own
(PKCE: the code is useless without the verifier only the machine holds), and the login stays on the
machine (a sandbox's home volume): roll relays the code as it relays any terminal input and keeps
no credential. An endpoint set on the sandbox ("Endpoints"), sealed to its daemon like any machine's, or
provider API keys through the sandbox's env at creation, are the alternatives. roll never reads
or copies these credentials. A subscription login on a machine roll hosts is still the owner's own login
on a machine they rent, but it isn't their own computer: whether Anthropic's (and OpenAI's)
consumer terms allow a subscription to be used from a hosted sandbox is an open policy question to
settle with them before this is marketed; API keys have no such question.

### Two users

On roll's sandbox image, a sandbox made since two users came in runs the daemon and what agents
run as two users (`agent_host::user`; docs/code/bots.md §7.3). The daemon is `roll`. Providers,
everything they start (shells, MCP stdio servers, an ACP agent's terminals), the canvas's
terminals, and git are `agent` (uid 10002, home `/home/roll/agent`). An `auto_edit` edit or an
injected command therefore can't read or change what the daemon keeps:

- **Only a sandbox made for it.** Two users only where roll's control plane said so when it made
  the sandbox on a disk of its own (`ROLL_AGENT_LAYOUT=two-users` in its env: only roll sets
  `ROLL_*`, an owner's env and copied secrets never hold one), and only with an image known to do
  it (`SandboxBackend::two_users`: the docker backend reads the image's `sh.roll.agent.layout`
  label; on roll's machines the published image says so, `"layout": "two-users"` in
  `releases/agent-image.json`, and one that says nothing, such as the `ROLL_MACHINES_IMAGE`
  fallback, is one user; on Fargate a task's home is fresh every start). And only on a home whose data directory
  the daemon lays out itself, with a marker in it (`layout`) that no single user could have made:
  a file owned by the agent user, made as that user (after the daemon checked it can act as it)
  and moved into the daemon's own 0700 directory, where the agent user can't reach it. A boot that
  can't switch users on such a home doesn't start (non-zero, said once; the backend starts it
  again): one user there would let what agents run change the daemon's data, and its logins and
  worktrees are the agent user's. Its marker and data stay, and the next boot that can goes on as
  two users. Only a fresh home's first boot (no data yet) may fall back to one user. Any other home stays exactly as it is: nothing in it moves or
  changes owner, the daemon runs as `roll` with no capability, and its `hello` doesn't name the
  `isolated` feature. People's sandboxes become two-user when they're
  made again; a bot gets a fresh sandbox of its own when full access is turned on (#3086).
- **The daemon's data** (`~roll/.local/share/roll/agent`: `agent.db` with the seal key, the
  endpoint keys sealed to it, settings and the lowered modes of bots' turns; `config.toml`; the
  gateway's and the pool's sign-ins) is `roll`'s, 0700. `/home/roll` is 0751 in the
  agent's group: an agent passes through it to its own home and may list it (`bwrap` opens every
  folder above what it binds), and what the daemon keeps there is in 0700 folders. The machine token is in neither (it's in the
  daemon's memory), and an agent can't read the daemon's `/proc/<pid>/environ` or memory.
- **What agents work in** is `agent`'s, under its home: worktrees and the leads' folders
  (`<agent home>/.local/share/roll/agent`, `Config::work_dir`), roll code clones (`~/roll`), and
  the providers' own logins (`~/.claude`, `~/.codex`). The home itself is `roll`'s, group `agent`,
  setgid, 2770. What the daemon installs for agents to run (registry ACP agents, Pi's extension,
  which holds a thread's mode) is in `~roll/.local/share/roll/agent-tools` (`Config::tools_dir`):
  agents run it, never change it.
- **Starting a child.** Every child the daemon starts for an agent goes through `user::confine`:
  the agent's uid and gid, no supplementary groups, no capabilities, no new privileges, `HOME`,
  `USER` and `SHELL` the agent's, the container's env and no `ROLL_*` variable the caller didn't
  set. A test (`user::tests::every_child_is_confined_or_named`) fails on a `Command::new` that is
  neither confined nor named as the daemon's own (1Password's `op`, the pool's proxy). A
  registry package's install (`npm`, `uv`) is confined too, in a staging folder under the agent's
  home, and the daemon publishes what came out into its tools folder after checking every entry
  (`registry/publish.rs`; docs/code/bots.md §7.3). The pool's management key goes only over a
  connection the kernel says the proxy process it started accepted (`pool::check_listener`): the
  agent shares the proxy's loopback. Acting as the agent's file system identity (`user::as_agent`)
  also drops the daemon's supplementary groups on that thread. Credentials an agent legitimately needs reach it as before: its provider login in
  its home, an endpoint key in its provider's environment, the turn's MCP tokens in its MCP config
  (Claude Code's in a 0600 file in a 0700 directory, both the agent's, written as it), and a code
  grant (`rlg_`) only in the environment of the one git process that uses it.
- **Files.** What the daemon makes where agents work (worktree folders, a clone's move into place,
  the private index of a checkpoint, a terminal's PTY) is made with the agent's file system
  identity (`user::as_agent`, `setfsuid`). Reading, writing and listing for the canvas, for an ACP
  agent (`fs.list`, `fs.read`, `fs.write`, `fs/read_text_file`, `fs/write_text_file`) and a
  project's logo are descriptor-relative and as the agent (`fs::open_beneath`, `fs::mkdir_beneath`):
  `openat2` from the root's directory with `RESOLVE_BENEATH`, so the kernel refuses a step out of
  the workspace at the open itself; a kernel without `openat2` walks the path a component at a
  time with `O_NOFOLLOW` (no symlink, no `..`); folders are made with `mkdirat` from their parent's
  descriptor; a listing reads the opened directory (`fdopendir`, `fstatat`); a read opens
  `O_NONBLOCK` and reads only a regular file. The daemon reads what agents make (diffs) as a member
  of the agent's group. Checkpoints
  (`refs/roll/checkpoints/`, a private `GIT_INDEX_FILE`) are git run as the agent in its
  repository, so the user switch changes nothing about them. GitHub's fallback (`gh auth token`,
  git's credential helper) runs as the agent, whose logins they are.
- **The container's env is the tenant's.** The owner's provider keys and copied secrets come in
  the container's env, which nothing dynamically linked ever runs with as root: the image's
  entrypoint is `deploy/agent/entry.c`, linked statically against musl (no loader, and musl reads
  none of those names), on every backend (Fargate's task command starts it first thing when the
  image has it, and it reads and removes the env `fetch` writes, `ROLL_AGENT_ENV_FILE`; the task's
  own env holds nothing of the tenant's). It hands everything but roll's `ROLL_*` variables
  and who and where the process is to the daemon in a sealed memfd (`ROLL_AGENT_TENANT_FD`; no
  write, grow or shrink), drops names that make a loader or a
  runtime load code (`LD_*`, `DYLD_*`, `GCONV_PATH`, `GLIBC_TUNABLES`, `NODE_OPTIONS`, …:
  `agent_proto::SANDBOX_ENV_INJECTION`; a test keeps the two lists equal), and starts tini and
  `roll` with a fixed env (`PATH`, `LANG`, `HOME` and the `ROLL_*` ones). `roll`'s own drop hands
  the memfd on the same way. The daemon gives the tenant's env only to what agents run (and its own
  `op`), and reads the few names it needs from it (`user::env_var`). roll also refuses those names
  when a sandbox is made, leaves them out when its copied secrets are read again, takes them out of
  a docker sandbox's env whenever its container is made again, never keeps or uploads them on
  Fargate, and, on roll's machines (whose env it can't read), unsets the known ones
  (`SANDBOX_ENV_INJECTION_KNOWN`) at the first start of a new image, and at the next start of a
  sandbox whose copied secrets named one (`env_scrub`, set once by a migration for those alone, as
  that start drops a sleeping machine's memory checkpoint; cleared, and the names dropped from its
  copied variables, only once a start took them out).
- **The privilege.** The container starts as root only for `roll agent up` to drop to `roll` first
  thing (before its runtime's threads exist). On a fresh home it keeps CAP_SETUID, CAP_SETGID and
  CAP_KILL across one exec (ambient), then only in its own permitted and effective sets, never
  inherited by a child; it drops the rest of the bounding set where the container lets it. It's the
  image's `ROLL_AGENT_RUN_AS=agent`. The docker backend adds those three capabilities back after
  `--cap-drop ALL`, and no new privileges stays (they're kept, never gained by an exec). **Roll's
  machines** run every image as uid 1000 in both tiers, with no capability and no new privileges,
  unless the machine was made with `own_users`: roll makes a two-user sandbox's with the uid of the
  image's `roll`, so its process starts as root holding those three capabilities alone (still no
  new privileges) and the home disk is `roll`'s. It's for the machine's life, and the service
  places and moves such a machine only to hosts that do it. A service that answers without it is
  asked once, then new sandboxes there are one user's until the server restarts. A sandbox made
  before that stays as it was: the entrypoint keeps the container's `HOME` (the home disk), the
  daemon and its agents are that one user, its `hello` doesn't name `isolated`, and a bot's turn
  runs at `auto_edit` until it moves to a new one. A setcap'd binary wasn't chosen: no new privileges ignores file
  capabilities, and the home disk can't hold them.
- **When it can't.** Anything that goes wrong on the way (no capabilities, no `agent` user, an
  older home, a step that fails after the uid changed) ends as `roll` with every capability out
  of every set it can clear, its own group only, no new privileges, `roll`'s own `HOME` and data
  directory, and the memfd it made closed, all checked, or the daemon doesn't start (root that
  can't drop to `roll`, or a home laid out for two users, above): never root. It says why once on stderr, and its `hello` doesn't name `isolated`. The
  relay lets a bot's turn run in `full_access` only on a daemon that named it
  (`agents::policy::full_access`), and such a daemon turns a `bot.start` asking for
  `full_access` into `auto_edit` whatever it's sent.
- **An agent's command never runs above `auto_edit`** (`feature::AGENT_CEILING`), unless the
  relay's ceiling on its frame (`RelayFrame::Command`'s `ceiling`) is `full_access`, this daemon
  is `isolated`, and the command is a bot turn's in its own threads (`agent_capped`;
  docs/code/bots.md §7.3): the daemon
  gives a fork an agent asked for of a `full_access` thread `auto_edit`, and lowers a
  `full_access` thread, under its lock, before an agent's message or edit in it. A session
  running above the thread's mode is never steered: the steering restart goes on in a session at
  the thread's mode, held to `auto_edit` again when it runs. A queued message an agent sent or
  edited keeps that: when it's promoted or drained, the thread is held to `auto_edit` first (a
  promotion that fails keeps the mark). While an agent's words wait (a restart, a queued
  message), the thread's mode isn't raised. A delegated follow-up carries its delegator's: from a
  thread below `full_access`, the child is held to `auto_edit` too. The relay sends none of those
  commands to a daemon that doesn't name the feature, and a bot's turn brings its home up to it
  first (`home_update`).
- **Rolling out.** Neither half waits for the other. An image from before two users under the
  new servers: no `ROLL_AGENT_LAYOUT` (its pin, label or task says nothing of two users), and
  Fargate's task command falls back to sourcing `/roll/env` as before. A new image under older
  servers: no `ROLL_AGENT_LAYOUT` either, so one user; on Fargate the container's root has its
  default capabilities to drop to `roll` with. The one order that matters is the
  docker backend's, self-hosted: its containers get CAP_SETUID, CAP_SETGID and CAP_KILL from this
  server on, and the new image under an older server (every capability dropped) refuses to start
  rather than run as root, so update the server before `ROLL_SANDBOX_IMAGE`.
- **Off the image** (a person's own `roll agent up`): `ROLL_AGENT_RUN_AS` is unset and nothing
  changes. One user, as before: the person already trusts their own processes.

Tests: `agent-host/tests/users.rs` (as root, in a container, `pnpm test:agents` runs it there: an
agent's terminal can't read `agent.db` or `config.toml`, doesn't see `ROLL_AGENT_TOKEN`, and
commits in its worktree; a checkpoint and a saved file work there; a bot turn's fork and message
at the relay's `full_access` ceiling; a registry install as the agent, published by the daemon;
the pool's key withheld from a listener of the agent's or one the proxy doesn't hold; a file only
the daemon's group reads stays closed to `as_agent`; the drop with no agent user,
root that can't drop, one that fails after the uid changed, a home roll didn't make for two
users, a fresh home and an older one), `user::linux::tests::a_home_is_fresh_two_users_or_one`,
`user::tests::the_entrypoint_leaves_out_the_same_names`, `fs::tests::the_walk_without_openat2_follows_no_link`,
`agent-host/tests/threads.rs::{an_agents_fork_or_message_runs_at_auto_edit_at_most,an_agents_steer_restarts_a_full_access_session_at_auto_edit,a_full_access_ceiling_is_ignored_where_agents_run_as_the_daemon}`,
`agent-host/src/registry/publish.rs` (the copy's checks), `agent-host/src/pool.rs::tests::the_kernels_socket_table_is_read_by_both_ends`,
`code-control/src/agents/link.rs::tests::full_access_goes_out_only_to_an_isolated_hello`, and
`roll-cli/tests/agent.rs` (the daemon's command line never holds its token: `/proc` isn't
`hidepid`, so agents can read it).

## Canvas

The Workspaces row in the dashboard sidebar opens `/dashboard/agents`, and the sidebar becomes the
space's own (docs/code/agents-design.md, "The space"): the canvas, `/needs`, `/running`,
`/machines` and `/machines/<id>`, then the projects with their threads (`/project/<id>`), the
machines and tools; each is the canvas with only what it's about. The row shows how many are
live (accent when one waits on you). The "+" opens
`/dashboard/agents/new`. Individual live threads appear on the canvas. The teammate panel
docks beside the page as it does elsewhere in the dashboard.

A bot appears on its sandbox with its live face, status and a Chat link. The roster's
`home.id` identifies the machine within the owner, including after a rename or while asleep.
Running and Waiting on me count each matching bot once and show its machine. The filter
matches its name or handle and never searches its chat. The agents client keeps the full
mirror for sync. Its workspace view, and the MCP's `list_agent_threads`, leave out the daemon's
`leads` project (beside its config, or in the agents' user's home), private chat roots (`private_to` without lineage) and their runs, requests and
terminals. A chat in a real checkout leaves the project and its other threads in place. The
agents the bot starts still open from the chat.

Back and Forward walk the views. The header's × and ⌘J return to the page that opened the
agents, or to `/dashboard` for a direct link. The dashboard and the desktop app's dedicated
Agents window share the route and the history in `lib/agents-surface.ts`. Only the dedicated
window hides the dashboard frame.

The surface has three views:

- **The canvas.** Machines are anchors; projects hang off machines; threads off projects; forks
  and delegated subagents off their parent thread; provider-native subagents and pending requests
  are satellites of their thread. Only what is running right now moves: a running thread or
  subagent (and the edge into it) and a booting sandbox carry a calm accent pulse (`--accent`,
  1.6 s loop, off with reduced motion); the machine and project above them, and anything waiting
  on you, keep still. Cards stay small: a thread's card is T3's thread row as a card
  (`thread-status.tsx`): the project's icon and name and the machine it runs on ("Identity"), T3's status
  pill (pending approval, awaiting input, plan ready, working, connecting, failed, completed; the
  card loads no runs, so "plan ready" for a plan a run ended with, Codex's or ACP's, comes from the
  thread's `plan_ready`, T3's `hasActionableProposedPlan`, set when a run completes with a plan
  and cleared by the next run or a rollback), the
  title and what it's doing, the PR and work item it's attached to, its worktree and running
  terminals, and what it cost; a run that finished since it was last opened says "Completed" by a
  green dot (T3's completed tone, said once: no green border) until it's opened; a project's card sums it up like T3's project view (threads, running and
  waiting, the PRs its threads made, the agents working in it); actions on machine and project
  cards show on hover (always on touch screens). The end of a thread card's footer and the
  conversation's composer footer show its context window as a small ring (T3's
  `ContextWindowMeter`; "62% of 200k" on hover, tokens only when the window is unknown),
  monochrome until it's more than 90 % full, then accent. Every request is answered right on its
  card, without opening the conversation (`pending-request.tsx`): the thread's name (it opens the
  conversation), the last three steps that led to it in the work log's rows (the earlier ones a
  click away), then the request itself: an approval with Approve and Decline (a note back to the
  agent) and the rest under "More options", a plan with the plan itself (folded to its first lines, "Show the whole plan") above Implement
  and Refine, questions one at a
  time as T3's user-input panel (radio or check rows, 1–9 pick, one choice moves on after 200 ms,
  your own words in a line, Previous / Next question / Submit). A phone's canvas shows the oldest
  the same way. The canvas grows one of two ways, chosen per view
  (`lib/agents-layout.ts`), and cards never overlap either way:
  - **Left to right** (the default on a wide screen): a tidy tree in columns, one per depth, as
    wide as its widest card; machines on the left, then projects, threads and their satellites.
    Machines with nothing open (no card under them) share rows, side by side within the width the
    work already takes, so four machines with two of them idle aren't four trees tall; with no
    work anywhere the machines stay a column. Dragging reads such a row left to right.
  - **Top-down** (the default on a phone): a board, like Linear's. The machines sit in a row on
    top, each spreading its projects side by side under it in a row as tall as its tallest card;
    everything in a project is a list down that project's column, indented, each thread's
    requests, subagents and forks under it before the next thread. A plain top-down tree would put
    a project's threads side by side, and a busy project would run off a phone's screen sideways;
    as a column a narrow screen reads it top to bottom, and a wide one reads a column per project.
    Edges route for it: a machine's into the top of each project, a listed card's down a trunk
    inside its parent's left edge and into its left side (`canvas-engine.ts`, `EdgeRoute`).
  The toolbar's direction button, ⇧D and ⌘K ("Lay out top-down", "Lay out left to right") switch
  it. It's kept with the view in the owner's canvas document (`display`), a phone's choice apart
  from a wide screen's, so turning the laptop's canvas around doesn't turn the phone's. Dragging a
  card moves it among its siblings along the axis they're laid out on (they make room as it
  passes; ⌥↑/⌥↓ do the same from the keyboard, ⌥←/⌥→ for siblings side by side); that order is
  remembered per owner and synced through roll, new work keeps its default place (newest first),
  and the view is remembered per device.

  **Working from the keyboard** (`nextCard` in `lib/agents-layout.ts`). The canvas is where an
  owner triages many agents, and Linear and T3 both move by keyboard faster than by pointer, so
  every card can be reached and answered without the mouse. The canvas is one tab stop (a roving
  tabindex): Tab lands on the card last focused, else the first in reading order, then goes
  through that card's own controls and on out of the canvas; other cards' controls are out of the
  tab order (39 Tabs went by before the first conversation). A card takes focus from Tab or a
  click; then the arrows go to the nearest card that way, in line first and the first in reading
  order of those as near. That follows the tree either way it grows: left to right, ← is the
  parent, → a child and ↑/↓ the next card in the column (across parents); top-down, ↑/↓ walk a
  project's column and ←/→ go to the next column. Enter opens what's focused (a thread's
  conversation, a machine's or project's settings; on a request or a pinned card it goes into the
  card). Space goes to the request waiting on that card, else the next one waiting anywhere in
  reading order, with its answer focused (a question's options, or Approve / Implement), so a run
  of approvals is Space, Enter, Space, Enter, without opening a conversation. With nothing focused
  the arrows still pan.

  **Focusing a project** (`focusOn` in `lib/agents-views.ts`). With several projects the canvas is
  busy, and most of the time one project is what's being worked on. F on a card (or "Focus on this
  project only" in any of its menus, or ⌘K "Focus a project…") fills the canvas with that card's
  project: the project, its machine above it and everything under it, framed again. The sidebar
  lists only its group and the header counts only its work. An "Only roll" chip in the views bar
  (and one atop the sidebar) names it; its × or Escape (before Escape closes anything else) shows
  every project again. It's remembered per view on this device (`loadFocused`), on top of the
  view, so it never changes what a view picks.

  **A project's actions** (`projectActions` in `project-actions.tsx`) are one list wherever the
  project shows: its card's ⋯, its group's header in
  the sidebar, and ⌘K "Project: roll" (which starts with "Show on the canvas"). In order: New agent
  here, Run on another machine or a sandbox…, Focus on this project only, Pin to the canvas (on
  the canvas), Pull (a notice says what it did), Open in roll code, Settings, Settled and archived
  (N), and on the card Remove from roll. **Run on…** (a project with a roll code repo;
  `PlaceRepo` in `project-actions.tsx`) is a dialog that lists the owner's machines first: one
  that has the repo already starts an agent there, a connected one or a sandbox (asleep or
  stopped too: cloning wakes it, "Sleep and wake") clones it there, and "Rent a new sandbox" is a
  size and a name. Then its steps as they happen (rent, start, clone `owner/repo`, each with its
  time), waiting up to 3 minutes for a new sandbox's hello before cloning with `project.add` and
  `clone`; then "Start an agent" there. A failure stops on its step and says why (a clone onto a
  machine that exists offers Try again or Pick another); closing the dialog stops waiting, and a
  rented sandbox stays. "Start an agent" on a repository's page (`components/resource/repo/agents.tsx`,
  `launch.tsx`) opens the same dialog while the repo is on none of the owner's machines, and the
  launcher once it's on one, or when there's no machine yet. T3's "Add to another
  machine" (`AddProjectToMachineDialog.tsx`) is the clone half.

  **A machine's actions** (`machineActions` in `machine-actions.tsx`) are one list wherever the
  machine shows: its card's ⋯ ("More for this machine"), its name on a project's group in the
  sidebar, and (as buttons) a sandbox's settings. In order, where they apply: New agent here, Add
  a project, Wake it now (asleep) or Start (stopped by its owner), Stop, Rename… (a small dialog),
  Settings, then Delete sandbox ("Delete it and its disk?") or, for a connected computer, Remove
  from roll ("Remove ada-mbp?"); each of the last two asks once more in the menu, and what fails
  says so in a toast. A viewer gets Settings alone.

  **Adding a project** (`AddProjectDialog` in `project-new.tsx`) is one dialog wherever it starts:
  a machine card's + (and its "Add a project" when it has none), ⌘K "Add project…", the launcher's project picker and its "No project yet", the
  prompt bar's chip. Nothing grows inside a card. It picks the machine when there are several it
  can reach: connected ones, and sandboxes asleep or stopped (adding a project wakes one; the
  dialog says so). One that's offline is never swapped for another: the dialog says it's offline
  and how to bring it back, or offers another machine. Then three ways: a folder (browsed with `fs.list`; folders that are projects say so and go to
  them; the home folder itself isn't a project), a clone of a roll code repo (searchable, `roll/`
  finding all of roll's; one already on the machine goes to its project), or a new roll code repo
  (its name checked as it's typed). The repos are grouped by owner, each under its name and mark
  (`services.repoGroups`): the machine's owner's, then every org the viewer is in (every org, for
  the operator), as far as the viewer reads them; an org that keeps its repos to its own machines
  shows one quiet line saying so instead of its repos. The person's roll projects (the
  workspace's, `services.projects`: those holding a repo of those groups, only those repos kept)
  come first, each with a link to its page: one with a single repo clones it, one with several
  opens to them, and their repos aren't listed again below. A project card whose repo is in exactly one roll project says "In
  <project>", linking to its page (`roll-projects.ts`). A pending project stays on the canvas
  with its clone progress. Once ready, the dialog offers Start an agent, Open settings or Add another. Pull merged changes is
  offered on the way, on for a clone and off for a folder.

  **A machine that can't run an agent** (`readiness` in `lib/agents-setup.ts`, `ProviderSetup` in
  `provider-setup.tsx`): online with no provider installed, or with providers but none logged in
  (a login the daemon reports as unknown counts as usable). It can still hold projects, but
  nothing offers a launch that would fail. Its card leads with what to do: sign in to each
  installed provider (in the card: "Logging providers in"; a sandbox's device login),
  add an agent from the ACP registry or use an endpoint or gateway (machine settings, opened at
  Providers with "Add agent" open, or at Endpoints), or check again after doing it elsewhere;
  "Add a project" stays, no longer the primary button. Its projects' + and "Start an agent" say
  why not ("No agent provider on ada-mbp yet. Set one up"), their actions disable "New agent
  here" and offer "Set up a provider on ada-mbp…" (or "Log in to a provider…") under it, an
  empty project's card opens its settings, and the launcher shows the same
  steps in place of the composer.

  **Display** (Linear's display options; `DisplayMenu` in `views.tsx`, `applyDisplay` in
  `lib/agents-views.ts`). Each view has its own, kept with it in the canvas document, in a
  popover beside the filters:
  - **Layout:** across or down (this screen's; a phone keeps its own), as above.
  - **Density:** comfortable, or compact. Compact folds each card to its name, status and what
    it's doing (the rest is `data-detail` in `nodes.tsx`) and roughly halves the gaps, so about
    twice as much work fits a screen when there's a lot running.
  - **Grouping:** by project (the default, the user's rule: the projects are the anchors, by name, and
    each says which machine it's on), or by machine (machines, then their projects). By project
    the machines are tiles after the projects, their lines to the model access cards drawn when pointed at.
  - **Show:** idle threads (not working, not waiting, nothing unseen; an idle thread stays while
    a fork under it works, or while a card of it is pinned) and terminals. Leaving idle threads
    off makes the canvas the work in flight, the thing an owner checks most. **Projects without
    threads** is on by default. Switch it off to hide empty projects.
  - "Reset to default" when anything differs (projects pinned onto the view stay pinned).

  **A machine's card stays short.** Its system line (OS, architecture, roll version) and a
  sandbox's use this month are details: compact density hides them, and the sandbox's size keeps
  the month's use in its tooltip. More than four providers show three chips and "+N" (their names
  in its tooltip; a click opens the machine's Providers settings); one waiting for a login or
  still being probed always keeps its chip.

  **Project cards.** Each project has a card next to its machine, including before the first
  thread. A click (or Enter) goes into the project, its own canvas; an empty card's Start starts an
  agent there. The checkout determines which machine owns the card. Other machines with
  work on that project ID connect to the same card, including in the focused view. Separate
  checkouts of the same repo are separate projects.
  A view can hide projects with no thread, terminal or pin left after filtering
  (`Display.hide` includes `emptyProjects`). Projects pinned to the view, focused, cloning,
  named by a project filter or grouped as anchors keep their cards.

  **At scale** (`foldQuiet`, `groupByStatus`, `absorbChildren` in `lib/agents-graph.ts`;
  `planWraps` in `lib/agents-layout.ts`; `folded-threads.tsx`, `minimap.tsx`). One busy project (25 threads, or
  200) must not turn the canvas into one unreadable column, either way it grows. The structure is
  an overview you drill into:
  - **The overview** shows, per project, every thread that matters now (working, waiting on you,
    failed, open beside the canvas, pinned, or asked for by a link or ⌘K, or with any of that under
    it), then the most recently active up to four cards, and folds the rest into one card after
    them, "27 more threads", drawn as a small stack. Its summary line ("9 done · 18 quiet") peeks
    at the list on hover (250 ms) or a click: a row opens that conversation, and its card shows
    while it's open. Folding needs at least three to fold; a project with six threads shows them
    all. The project's card sums it up: a hairline status strip in proportion (needs you and
    running in the accent, failed red, done green, the rest the line colour) over "38 threads · 1
    need you · 1 failed · 11 done".
  - **A project's space.** A click on a project with threads or its fold card (or F, or ⌘K "Focus a
    project…") drills in: the canvas shows the project, its machines and its threads under
    status headers, Needs you · Running · Failed · Done · Quiet, only those with threads, in that
    order: rows growing right, columns growing down (Linear's board). Done and Quiet show their 12
    most recent and fold the rest into a card that expands the group in place (and folds it
    back). The views bar's breadcrumb, "All projects › site", or Escape goes back out.
  - **Grids, planned for the screen** (`layoutCanvas`, `planWraps` in `lib/agents-layout.ts`).
    Nothing is ever one tall column. A project's (or a section's) threads fill a grid of cells,
    row by row, every grid sharing its column widths and each row as tall as its tallest cell, so
    cards line up across projects. Thread cards have a fixed height. One count of cards to a row
    holds for every grid. Growing right, projects run side by side as far as the screen's
    width at Fit's zoom takes them (`Wraps.flow`), then start another row, each beside its grid; the
    ones with no threads come after the rest and share rows of their own. A machine sits either beside its projects or over them (in from it, a trunk down the indent),
    so it doesn't take a column that's empty under it. Growing down, projects sit side by side,
    every grid in a row starting at one line, or wrap into rows of 2–6 under the machine (a trunk
    down the indent to a bus over each row). A machine with one project (or the one drilled into)
    sits beside it as a band, the project's grid or sections under the band with the whole width;
    listed down the screen, a machine with more projects sits beside its first one too, the others
    listed under it (its grid a step further in, the machine's trunk left of it).
    A phone lists projects down. Machines wrap into columns (rows); each machine with nothing open
    goes where the canvas grows least (often under a machine beside its projects). The canvas lays out every arrangement for its real room (above the
    prompt bar, which it follows as it mounts and grows, beside any panel) and judges each at the
    zoom Fit will use: constraints first, counted (cut off at the right; a grid of two or more one
    column wide where the screen has room for two from where it starts; an empty rectangle a sixth
    of what's framed and a third of it each way; below 100 %, less than 60 % of the room filled;
    what matters out of view; only part of the canvas shown; a cut column weighs four), then the
    biggest zoom. A wrap must earn 2 %. A thread's requests, terminals and pins
    stack under it in its cell, a grid's gap apart; its forks and subagents are a chip on its card,
    a failed one marking the card and putting it under Failed (`absorbChildren`
    in `lib/agents-graph.ts`), so nothing hangs indented in the gutter, and revealing or opening
    one reveals and marks that card. The fold card is the grid's last cell. A parent lines up with
    its first child (their edge is straight). The layout routes the edges: growing right a trunk
    in the gap before the children into each row's first card (the rest of a row sits beside it);
    growing down one bus in the gap above a row of lanes, dropping into each card's top, and a
    trunk down a project's indent into each row's first card. Only a busy child's last leg is the
    accent. The dot field keeps still behind the work (and 56 px around it): no pointer swell,
    ripple or busy sweep there, the sweep fading out over 220 px as it nears it, and none over the
    canvas's controls.
  - **A fleet.** With more than five machines (`FLEET`; an agent rents sandboxes to build and test
    on), a machine as a tree is a row three cards wide, and 25 of them a strip nobody can read. So
    each is a tile (`CanvasShape.tile`, `data-tiled`): its card, its projects as labels and its agents in
    two lines each, in one frame (`Placement.frames`), and the
    tiles fill the room in columns (`Wraps.tiles`). Its card keeps the name, state, size, price and
    what it's using, with anything that needs doing (a sign-in, an error); what's `data-spare` is left
    to machine settings. A machine with more than three projects (`TILE_PROJECTS`), or one that shares
    a project with another machine, keeps its tree, the tiles beside and under it.
    A tile says which access cards it goes through (`ViaChips`; red when it couldn't
    join). Pointing at a machine draws its lines; pointing at an access card dims the machines that don't
    go through it, as a line to each covered them. No other line is drawn: one that's joining or failed
    says so on its own card.
    On Everything the sandboxes with nothing on them (no project, bot or gateway) are one card once there are
    more than five (`foldMachines`, `folded-machines.tsx`): "45 more sandboxes" over how many are online, asleep
    and stopped. That line lists them, each a click from its page; the card opens Machines, where each has
    its card. One asked for by a link or ⌘K, or that failed to start, keeps its own, and a filter shows
    them all. Sleeping and waking move nothing in or out of it.
    A fleet's pan and zoom are remembered apart. `?demo=fleet` shows one, `&agents` with agents on all of it, `&machines=100` as many,
    `&churn` with commands starting and ending and sandboxes sleeping, waking and being replaced.
  - **By project, the machines are a column of their own** (`CanvasShape.hosts`, `placeHosts`), left of
    the projects and in their order, each joined to its projects by a `runs` line in the project's
    colour. A machine shows on every page that has a project of its (Everything has them all; a
    fleet's only those with a project shown), and an access card wherever a machine it serves does.
  - **A fleet keeps still** (`lib/agents-steady.ts`). Agents make, stop and replace sandboxes and run a
    command every second or two; none of it may move what somebody is reading.
    - Every tile has a seat, and keeps it. A new sandbox takes the seat of the one of its name that
      left, else the seat open longest, else the end of the shortest column. A seat nobody took in 20 s
      (`HOLD_MS`) goes to the last tile, so one card moves, once. Room for more is made at once and
      given back after the same wait (the rows above the tiles after five minutes).
    - The number of columns changes only when another arrangement is clearly better (`keepWraps`), and
      a canvas that became a fleet stays one down to four machines (`FLEET_STAYS`).
    - A tile's card is as tall asleep, starting or joining as it is running: its meters stay, dimmed,
      its price line is one line, and a sign-in is offered after it has been missing for 6 s.
    - The view moves by itself only when what's on the canvas no longer fits it (`stillFramed`).
    - Fit tidies: it closes the gaps and frames everything. Dragging a tile (or ⌥ and an arrow) trades
      seats with the one it's dropped on; nothing else moves, and the order is kept.
  - **Commands are on their machine's card** (`foldCommands`, `components/agents/commands.tsx`), on every
    canvas: a terminal of the machine itself is one row there, of one height, and never a card that
    comes and goes. It names the command rather than the `bash -c` around it (`commandName`), counts
    the rest, and says which failed. It opens a list (running first), each a click from its live
    terminal, with Close, "Clear finished" and "Pin to the canvas", which gives it a card. Opening a
    terminal on a machine opens it there. A thread's and a project's own terminals are cards under them
    (folded, they say what they run, how they ended and their last line, which follows the output); only
    a machine that's up is asked for its output.
  - **Sections.** In a project's space each status group is a section: its header row (dot, name
    at a title's size, count, a hairline as wide as its cards) with its cards in a grid under it,
    flush left; no edge from the header to each card, and an edge into it meets its label, never
    its rule. Sections are 80 px apart, at least twice a grid's gaps. Growing right they share a
    row while they fit in the grid's width (a one-card Failed left a row of empty cells), a section
    narrowing its grid to fit beside the one before it when that's no taller than a row of its
    own; each has its own edge (the first in a row from the trunk, the rest along a bus above the
    row and down the gap before them).
  - **Zooming out never enlarges text** (the user's rule): everything shrinks in proportion, as in
    Figma. No text turns into bars (a sharp display still reads it): rows, chips,
    buttons and icons stay at every zoom, and only the identity edges widen so they stay ~2 screen px. What waits on you, works or failed keeps its
    mark at every zoom: the card's border tone, drawn a step firmer as the zoom halves it, and a
    section header's dot. The card keeps its frame, colours and size; nothing moves. Readability
    comes from the layout, folding, drilling in and Fit.
  - **Fit** (`fitPlan`, `fitTo`) frames everything, filling most of the room above the prompt bar
    (6 % of it clear each side, at least 40 px), if that's 55 % or more (100 % on a phone): a few
    points under where cards read best (75 %) beats a cut-off canvas. Else, from the top, it zooms out as far as 55 % (titles still read) to keep
    everything running, waiting on you or failed (a conflicting change, a failed fork or subagent
    on the card too; and the open card) in view, and so no
    column is cut at the right (centred, 24 px in from each side); the minimap and panning reach
    the rest. The canvas ends above the prompt bar: under it, the zoom bar and a phone's waiting
    request it fades into its own colour over 24 px (`data-chrome-band`), so nothing reads in the
    gaps between them, and Fit plans for the room above the fade. The planner scores arrangements at that zoom, and
    growing right it may turn the canvas into a list down the screen (each card over what it holds,
    so the grids get the whole width) when the cards beside them would starve them; a phone is
    always that list, every card one width. Pressing Fit again, when it couldn't show everything,
    lays the canvas out for everything at once and frames it (a phone: two columns, as wide as the
    screen, 45–55 %); when everything shows, it only refits. Fit follows the work again: cards that grow or arrive stay framed until the view is
    moved by hand. Off screen a card keeps its last real size (its contents are skipped there), so
    the layout settles.
  - **Getting around.** While the canvas is bigger than the screen and the view has been moved by
    hand (not at Fit, which keeps the whole width for the cards) a minimap sits over the zoom bar:
    every card as a block (requests and busy work in the accent) and the screen's frame; a press
    or a drag moves the view there. The zoom bar's accent "◉ 2" goes to the next request waiting
    on you in reading order (round again), its answer focused, as Space does from a card.
  - **The busy demo** (`?demo=busy`) gives the web project 30 more threads.

  One canvas engine (canvas 2D + `requestAnimationFrame`, paused offscreen) draws edges,
  pulses and the dot field; cards are DOM, positioned by the same world transform. Navigation is
  Figma's: scrolling pans (two fingers on a trackpad, any direction; shift turns a mouse wheel
  sideways), pinching zooms about the fingers (ctrl+wheel in Chromium, Firefox and Electron,
  gesture events in Safari, two touches on a touch screen), ⌘/ctrl+wheel zooms with a mouse,
  dragging the background or space-drag pans, and + − 0 1 and the arrows work from the keyboard.
- **Views.** The canvas is a workspace the owner composes (`lib/agents-views.ts`,
  `components/agents/views.tsx`). A slim bar over it holds "All" (the whole canvas) and the
  owner's views as tabs, each with how many threads it picks. A view is a named filter (machines,
  projects, thread status: running, waiting on me, errors, recent; providers; a text match on the
  title, project and machine) with its own sibling order and its own frame (pan and zoom, per
  device). It starts with "Waiting on me" and "Running"; views are created with + (or from All's
  filter: type in the filter field or open the filter editor, then "Save view" or ⌥S, in the
  field too), renamed (double-click or the tab's menu), reordered (drag a tab, or "Move
  left/right") and deleted; ⌘K has New view, Rename and Delete the shown view, and its Display
  options. A view with no filter would be All, so it can't be created. In the filter field ↓ or
  Enter goes to the first card it shows; "Save view" and Clear appear left of the field, which
  stays put. A
  filter that picks threads keeps them, what they hang off and their satellites; one on machines
  or projects alone keeps them whole. Switching eases the cards to their new places and the frame
  to the view's (or fits it); ⌥1…⌥9 jump to a view (1 is All), `[` and `]` step, `/` filters
  (the canvas's own + − 0 1 and arrows stay). Which view shows is per device.
- **Working at scale: list, board, selection, bulk actions** (`lib/agents-collection.ts`,
  `lib/agents-selection.ts`, `lib/agents-bulk.ts`; `thread-list.tsx`, `thread-board.tsx`,
  `bulk-bar.tsx`, `palette-scale.tsx`). A view shows its threads as the canvas, a list or a board
  (Linear's), switched in the views bar (⇧C, ⇧L, ⇧B, ⌘K "Show as…") and kept with the view
  (`display.layout`), so a saved view is what it picks and how it shows it. The list and the board
  show exactly the canvas's threads for the view (archived only when asked, settled and snoozed on
  the shelf, a finished delegated agent gone), narrowed by the same filter and focus.
  - **List:** a dense table drawn only where it shows (a few dozen rows whatever the count):
    status, title (with what it's doing), project, machine, agent and model, waiting, last
    activity, changes, PR, cost. Headers sort (again reverses), edges resize (remembered on the
    device), and a narrow list (a conversation open beside it) drops the least needed columns.
    Keyboard: j/k or ↑/↓ move, Enter opens, x selects, Shift+j/k extends, ⌘A selects everything
    shown, ← goes to the row's group, ←/→/Enter fold a group. On a phone the rows are cards.
  - **Board:** a column per group (by status: Needs you · Running · Queued · Failed · Done, with
    ready-to-land changes first in Done; every status column always there, an empty one narrow),
    the sub-grouping as swimlanes. A column draws only the cards in view. A card whose state
    changes glides to its place, or over from its old column. Dropping cards on Done settles them;
    no other column takes a drop (the rest is what the agents are doing). h/l or ←/→ across.
  - **Grouping and order** (both, in Display and ⌘K): group and sub-group by status, project,
    machine, agent, PR state or nothing; order by last activity (the default), created, title,
    status, project, machine, agent, changes or cost, either way. Groups fold (per device) and
    count their threads. Threads have no labels, so there is no label grouping.
  - **Selection**, one for the whole surface (T3's `threadSelectionStore`): ⌘/Ctrl-click toggles a
    thread and makes it the anchor, Shift-click selects from the anchor in the order that place
    shows (a list, a column, the sidebar, the canvas's reading order), x toggles the focused one, a
    group's box all or none, Escape clears. On a phone a long press (or Select) starts picking and
    taps pick more. Canvas cards and sidebar rows take part; a selected card or row has a faint
    accent fill.
  - **The bulk bar** is a strip of the frame under the views bar while anything is selected (never
    floating): Settle, Snooze, Archive, Approve, Decline, Stop, Retry (failed threads are told to
    try again), Model, Follow-up (one message to all, typed in the bar), Publish. Each shows how
    many it applies to when that's fewer than selected, and is off when none. Every action is the
    single action's daemon command per thread, a fresh command id each (the daemon's idempotency
    key; a step that got no answer is retried with the same id, one refused gets a new one), 12 at
    a time; the result is one notice, "12 settled · 1 failed (why) · 3 skipped", with Undo (⌘Z)
    where the single action has one, and the failures stay selected with Retry. Moving threads to
    another project or machine isn't offered: a conversation lives in its project's folder on one
    machine.
  - **Next that needs me** (N, ⌘K): the conversation of the thread that has waited longest, then the
    next, round to the first, in every layout.
  - At 1000 threads (`?demo=1000` adds them to the demo) the list scrolls and selects at 60 fps;
    under the list and the board the canvas isn't mounted.
- **A thread's menu** (`thread-menu.tsx`, T3's thread context menu): a right-click or the ⋯ on a
  thread's canvas card, list row, board card or sidebar row (a long press on a touch screen's card):
  open, pin, fork, rename, settle, snooze, archive, publish, auto-settle, copy, delete. One menu for
  the page, opened where it was asked for. A card's tools (pins, Fork, ⋯) are one toolbar with
  tooltips.
- **Pinned cards.** A thread's conversation or diff, or a terminal, can be pinned onto a view
  (the pin buttons over a card or More in the conversation) as a live card
  beside its thread: a pinned conversation shows its newest runs as they stream, answers its
  requests in place (they leave the canvas beside the thread) and has its composer, so a view can
  show several agents working side by side without the side panel. Pinned cards are children in
  the tidy layout (a conversation and diff first under their thread, a terminal in its own card's
  place), so they never overlap; the header drags them among their siblings, the corner resizes
  them (arrows on the focused corner too). They always show on their view whatever its filter,
  at most 12 per view, sizes remembered per view.
- **Automations.** ⚡ in the header, A on the canvas, or ⌘K "Automations" slides the automations
  sheet in beside the canvas, in the conversation's frame (one right sheet: opening a conversation
  from the canvas replaces it). It is a stack, kept in the URL (`/dashboard/agents/automations/<id>/runs/<run>/<thread>`,
  lib/automations-nav.ts): the list, an automation's overview, its builder (which can maximize over
  the canvas) or runs, one run (its threads' cards highlighted on the canvas), and a conversation
  that run started, with Back to the run. Back and Escape go up one level, from the list Escape,
  ⚡ and A close it. docs/code/automations-ui.md has the details.
- **A conversation.** A thread opens in the resizable right panel beside the canvas. The
  canvas and header stay available. Drag the panel’s left edge to change its width. The device
  remembers the width. On a phone the conversation fills the working area. Resizing keeps
  the draft, pasted files and queue editor intact.
  A machine's or project's settings open in the right panel (`/dashboard/agents/settings/<key>`, from its card), and so do the owner's (`/dashboard/agents/settings/owner`, the header's gear or ⌘,; "Machine settings", "Owner settings"). Unsaved project settings hold the panel: closing it, or opening anything else (a card, a row, ⌘K, Back or a dashboard link), says "Save or discard your changes first" and keeps the edit; Discard throws the edit away and goes on (where the held move was going, else the panel closes), with focus back on what opened the settings. Finished subagents (a done provider subagent, a delegated thread that's done) leave the canvas; their results stay in the parent's transcript, and an orchestrator's chip (on its card and in its header) is a menu of every agent it started, each opening its conversation. The conversation is T3's chat
  view (`session.tsx`, `transcript.tsx`, `work-log.tsx`, `composer.tsx`; the grouping is
  `lib/agents-worklog.ts`): a header that is a breadcrumb (the project, the title, T3's status
  pill) with Diff, Terminal, Share and More. On desktop, More includes Pin to canvas.
  The latest turn sits above the composer. Scroll up to pause following new work. The user's turn sits on
  the right. The agent's reply names the model that answered, even after a switch. A live
  work log shows the current step and approvals. A finished run folds its steps into
  "Worked for 2m 13s". Open it to see the steps, grouped when there are many. Click a changed
  file for its diff. Under the answer are copy, fork and roll back. The time opens that run's
  duration, model, input, output, cached tokens and cost when available.
  A message to a running agent steers it, ⌘/Ctrl queues it and the send button says which.
  The composer keeps short replies on one line. The controls move underneath for longer
  messages or attachments. Open **Run settings** beside Send to change permissions or
  switch between Build and Plan. Shift+Tab switches modes from the prompt.
  Questions sit on top of the composer and what's typed is your own answer. See "Turns" for
  queued messages, a ready plan, compaction and subagents. Below the composer, open the machine
  or branch to see the full working directory and whether the thread uses a worktree. Thread
  totals and the context meter sit beside it. Terminals open in a resizable drawer underneath
  and leave the canvas while open. The diff opens beside the chat when both fit, or over it
  in a narrow panel. From here you can fork, roll back, publish, share, rename, archive,
  delete and take a work item. The title is a switcher to the
  other conversations (the ones waiting on you first; type to find one, ↑↓ and Enter), so there's no need to go back to the
  canvas. Escape closes one layer at a time, starting with the last open confirmation,
  form, diff or terminal. The canvas stays mounted underneath.
- **New agent** (`new-agent.tsx`). A command bar opens in the centre of the window over a dimmed
  canvas. Choose **Agents settings → New threads → New agent layout** to switch to Single line.
  Both layouts stay still on short prompts and widen in steps as a line fills up. The model
  menu keeps its own width below the bar. The launcher restores the draft for the requested or last used project. The project picker also
  offers Add a project. Click **Worktree on** or **Worktree off** beside the machine to change
  where the thread runs. Selecting multiple models keeps worktrees on until you return to one
  model. Run settings has the same switch alongside permissions and Build or Plan.
  The send key starts the agent, closes the launcher and opens the conversation. It opens from "New agent" (the surface's header and the
  header pill), ⌘N or ⌘⇧O (T3's `chat.new` bindings; not in a terminal), `/dashboard/agents/new`, the + on
  a machine card (preset to that machine) or a project card (preset to that project). **Drag to
  launch:** the same + is a handle: dragged out of the card it draws a calm dashed accent line
  to the pointer ("New agent here"), and dropped on empty canvas it opens the launcher there for
  that project or machine (on a card nothing starts; Escape cancels). A thread card's fork
  handle does the same with `thread.fork` (T3's fork from the latest point): click or drop, and
  the fork opens in the same layout. The canvas keeps its own card drag (reordering siblings);
  launch handles are buttons, so the two never mix. The line has no animation, so reduced
  motion changes nothing.
- **The model picker** (`model-picker.tsx`, T3's `ProviderModelPicker`, `ModelPickerContent`,
  `ModelListRow`, `ModelPickerSidebar` and the option rows of `ComposerModelEffort`; its look is
  in agents-design.md, "New agent and the model picker").
  The picker opens below New agent and above the conversation's composer. Provider marks sit on
  the left, search and models in the middle and reasoning levels on the right. In New agent,
  speed and permissions share the bottom row. On a phone,
  reasoning moves under the list. Only the options the selected model declares appear.
  Search spans all providers and ranks exact names before prefixes, word starts, substrings and
  fuzzy matches from three letters, with a boost for favourites. The picker opens on
  Favorites when there are some, else on the provider in use. Keyboard as T3's: type to search,
  arrows and Enter, ← or Shift+Tab to the providers, Tab to the options, ⌘/Ctrl+Shift+↑/↓ to switch
  providers. Picking a model with options moves to them. Picking a level closes the picker.
  Favourites and the last five picked models follow the owner and are cached in this browser
  (`lib/agents-models.ts`, `modelPrefs`).
- **Controls.** The agents surface uses T3's own controls, never native `<select>`s or
  checkboxes: `components/agents/ui/` ports T3's `components/ui` (Base UI) to roll's colours —
  `Select`, `Menu`, `Popover`, `Combobox`, `Switch` and `Segmented`. The small action menus (`menu.tsx`: a
  view tab's, More, ⋯, cards') are that `Menu` too, portalled, so nothing clips them. Popups float in a
  translucent panel with a soft shadow, grow out of their trigger (scale 0.98 and a fade, 150 ms)
  and honour reduced motion; highlights are a neutral fill and only an "on" state is accent.
- **The command palette** (T3's CommandPalette; `components/agents/command-palette.tsx`, its
  logic in `command-palette.logic.ts`, T3's ranking in `lib/palette-search.ts`). ⌘K (Ctrl+K)
  while the agents are showing, at `/dashboard/agents` and in the desktop app's
  Agents window, or the search button in their bar. It comes before the dashboard's own ⌘K ("Ask
  roll"), which stays on every page while the agents are closed (⌘J opens them, then ⌘K); a
  terminal keeps Ctrl+K. Before typing: actions ("Orchestrate…", new agent, new agent in a
  project, what's waiting, stop, fork or archive the open conversation, add a project (the
  add-project dialog), add a machine, project and machine settings, archived conversations, fit the
  canvas) and recent conversations. Typing searches all of that, every submenu's options ("New
  agent in web"), conversations, projects and machines, ranked like T3 (word starts, joined
  words, typos only when nothing matches, recent use and what was picked for a query, kept per
  device); `>` searches actions only. A conversation opens beside the canvas; a project or
  machine is shown on the canvas. ↑↓, Enter, Backspace to go back, Esc.
- **Prompting from outside.** Anything typed in the palette is also a goal: "Orchestrate: …"
  starts an orchestrator (docs above, "Delegation") that plans it and spins up agents, which
  appear on the canvas under it as they start and leave it as they finish; "New agent: …" starts
  one agent with it as its prompt. Both go to the last project used (on a machine that can take
  it; "Somewhere else…" picks another), with its new-thread defaults and full access unless they
  say otherwise, and the conversation opens beside the canvas. They lead the list only when the
  query names nothing (no row matches every word, even with a typo: a sentence); a query that
  names a row runs it on Enter, a leading verb ("open the shelf", "go to settings", "show roll")
  optional, and the goal rows come last under "Ask agents", which ⌘Enter (Ctrl+Enter) runs from any
  row (the footer says so). One word alone is never a goal on Enter. A conflicting change's
  conversation has "Ask to rebase #N" (the header's message to its agent), and the open
  conversation has its publish ("Publish as a change", "Publish again (#N)"). The same goal can be typed in the prompt bar at the bottom of the canvas ("What should
  the agents get done?", Orchestrate or One agent). A goal
  asked in the palette (⌘K, `palette-ask.tsx`) goes in the prompt
  bar as its draft and opens the agents (`composeGoal` in `lib/agents-compose.ts`; the bar takes
  it at once when it's on screen, reads it from the saved draft when it isn't, and from the
  draft changing when it's in another window). Nothing starts until it's sent from the bar, where
  the project and the model show.
- **An orchestrator knows its project.** Its goal goes with one last line (`lib/here.ts`): the
  project, its machine, repository and branch, and the conversations at work or waiting there now
  (`where.ts`; never one that's a person's alone), so it neither asks which project nor starts what's
  under way. The conversation shows the goal without the line, and its title is the goal's.
- **The prompt bar** (`prompt-bar.tsx`) and the launcher (`new-agent.tsx`) share one set of rules
  (`new-thread.ts`): the default project is the last one a thread was started in, else the one
  with the thread a person opened last (so an automation's threads nobody looked at don't pull
  it), else the one with the newest thread, preferring machines that can take one; the model and modes are the
  project's, then the machine's, then the owner's new-thread defaults. Once something is drafted
  the bar pins its project: thread updates never move it, only its project chip (a picker of
  every project, "Add a project…" last) does, and an offline machine says so instead of the draft
  moving elsewhere. The draft (text, Orchestrate or One agent, project, model) is kept per owner
  in this browser, so it survives the conversation that opens on Enter, a reload and the phone's
  panels; after a start the text goes and the kind and model stay (T3's sticky model). A start's
  command id is kept with the draft: sending again after a timeout replays instead of starting a
  second one, while a refusal (shown whole, above the toolbar) gets a new id. Starting… can be
  cancelled (Esc). The bar stays while a conversation is open beside the canvas: centred over a
  wide canvas, across a narrow one above the zoom controls, and on a phone under "Waiting for you".
  Fitting, focusing and revealing cards keep them above it. Keyboard: Enter starts, Shift+Enter is
  a new line, arrows switch Orchestrate and One agent, Esc leaves. It opens on focus or a press
  and closes on a press outside it and its popups, Esc, or focus moving to something else, never
  on a blur alone (Safari and Firefox on macOS don't focus a clicked button, so using its pickers
  there used to close it). The pill and the open bar are one shape: the text stays put while the
  toolbar grows in under it (docs/code/agents-design.md, "Motion").

- **Getting started.** An owner with no machines sees the canvas as it always is, with one tile on
  it where the first machine's card will be ("Add a machine: your computer, or a sandbox"; no page
  of its own, no demo link). It opens "Add a machine", the same dialog as the header's button, with
  renting a sandbox first (ready in about a minute; sizes and prices from `GET …/sandboxes`; its
  name and provider keys folded under "Name and API keys") and connecting your computer beside it
  (install, `roll agent login`, `roll agent up`). Under the tile, the three steps to a first agent:
  a machine, a project on it, an agent. A new sandbox is on the canvas at once and pulses
  while it boots. A sandbox's card shows its size, status and price (and this month's usage,
  once it has run a while), its ⋯ has its actions ("A machine's actions"), and its settings have
  them as buttons (Wake it now or Start, Stop, Delete sandbox, which asks first). The card puts signing a provider in first (in the card, its terminal shown
  only when asked for). The daemon probes its providers again whenever a terminal exits while one is
  logged out, so a finished login moves the card on by itself ("Check again" is there for a login
  done elsewhere). A machine with no projects offers adding one: one searchable list of the
  owner's roll code repos (cloned), the person's own GitHub repos (through their own authorization
  of roll's GitHub App, docs/code/http-api.md "GitHub": imported as a roll repo, then cloned; the
  dialog opens again after GitHub's page), a new repo by the name typed, and a folder already on a
  computer (never on a sandbox), with auto-pull offered right there: on for a clone, off for a
  folder; a project's card has "Settings" in its menu (in the side panel beside the canvas: auto-pull and
  its last result, new-thread defaults, scripts); a project with no threads offers starting one. Offline
  machines are dimmed with when they were last seen. A sandbox that isn't connected is never
  "offline": it's asleep ("Asleep · wakes when an agent needs it", no Stop), stopped, or waking
  (pulsing, on every open canvas), and its threads' composers, approvals and actions stay usable
  (what's sent wakes it; `machineState` in `agents-api.ts`).
- **roll code.** Thread cards and sessions show `Thread.change` (a chip linking to the change)
  and `Thread.work`. Publishing shows what landing did as a result, never an error; a thread
  outside a worktree is offered a fork into one first, and new threads in a roll code project
  start in a worktree (a repository with no commits yet has nothing to branch from: its threads work
  in the project folder until there's a commit).
- **Phones.** Below 640 px a conversation's actions fold into its
  menu and the diff or a terminal takes the transcript's place; the oldest waiting request sits at
  the bottom of the canvas, answerable with one tap (it folds to one line; the zoom bar moves to the
  top while it shows); a tapped card shows its tools at a finger's size; fitting the canvas keeps cards readable (at
  least 55 %) and starts on the first machine (centred on it when the top left wouldn't show it);
  the canvas grows top-down unless the owner turned it on a phone.
- **Remembered on every device.** How the owner arranged the canvas is kept by roll
  (`GET`/`PUT /v1/code/agents/{owner}/canvas`; `agents/docs.rs`), so the laptop, the phone and
  the desktop app show the same arrangement. The document is the canvas's own (at most 64 KiB of
  JSON) and opaque to roll; the dashboard reaches it through `AgentsServices.canvas`. It is
  `{ order, pins?, display?, views? }`: `order`, `pins` and `display` are All's, `views` the
  owner's views (`{ id, name, filter, order?, pins?, display? }`, at most 16). `display` is how a
  view is shown (`direction`, `phoneDirection`, `density`, `group`, `hide`; absent means the
  default). A document from before
  views (`{ order }`) still parses and shows the built-in views, one without `display` the
  defaults; `views: []` means the owner deleted them all. Saves
  wait 350 ms (typing a filter, resizing a card is one save) and stay under the limit by
  dropping the least recently made arrangements first. A save names
  the revision it was made over: over a stale one it's refused with what is there now (409,
  `CanvasConflict`), for the canvas to merge and save again. Each save goes out on the event stream
  as `canvas` with its revision, and an open device showing an older one loads it again
  (`AgentsData.canvas`). Agent tokens read it but never arrange it. The demo keeps it in memory
  for as long as the page is open.

## Desktop app

`apps/desktop` (`@roll/desktop`) is a thin Electron shell, like T3 Code's desktop app around its
web app: the backend stays the Rust daemon, and the UI stays the dashboard. It does three things:

- **Two windows.** The main window shows roll: it loads `https://roll.sh/dashboard` (the `url`
  in `settings.json` in the app's data directory, or `ROLL_DESKTOP_URL` for development against
  a local dashboard). The Agents window shows the canvas at `<origin>/dashboard/agents`. There
  is one of it, opened from the dashboard header's agents control (`openAgents`), `roll://`
  links, notifications, the tray and the menu ("Open agents", "Open roll"). The dock icon shows
  the main window. Closing the Agents window only closes it; the agents keep running. Closing
  the main window keeps roll in the tray. On macOS neither window has a title bar: the pages are
  it (see "The frame"). Each window remembers its own bounds. In
  both windows a trackpad pinch reaches the page as ctrl+wheel, so the canvas zooms itself and
  the page doesn't. Both renderers are sandboxed and context-isolated, with no Node and no
  webviews. Only the app's origin (plus `extraOrigins`, for a sign-in provider) loads in them.
  Other web links open in the system browser, a page never opens a window itself, and every
  web permission is denied except notifications, clipboard writes and fullscreen for the app's
  own top frame. A right click shows the system's menu (editing, spelling, a link's address)
  where the page has none of its own.
- **The frame.** The page's first script marks the document (`html[data-desktop]`, `data-window`;
  `DESKTOP_MARK` in `lib/desktop-frame.ts`), and `globals.css`, "The desktop app's windows", does the
  rest, so it's native from the first paint. Bars marked `data-titlebar` move the window and leave
  room for the traffic lights (`env(titlebar-area-x)`: right at any zoom, none in full screen).
  Beside the lights are the sidebar's toggle (⌘B), Back and Forward (`window-controls.tsx`). The
  main window's sidebar is macOS's own translucent material under the base colour, and the
  dashboard's page scrolls inside its panel, never the window. What opens over a bar must be
  `no-drag`, or a click on it moves the window: dialogs, menus and `pop` already are. On Windows
  and Linux the windows keep the system's title bar, with the same controls in the page.
- **Trips.** Signing in with GitHub or a company's provider, installing the GitHub App and
  connecting Linear or Slack leave roll and come back, and roll ties each to a cookie of the
  browser that started it, so they can't finish in the system browser. A page leaving for one
  (`isTrip` in `policy.ts`: a `state`, and a `redirect_uri` on roll's own origins or GitHub's App
  install) opens in a window over the one it left: the app's session, no bridge, its title always
  the site's host. Back at roll it closes, and the window it left goes where the trip came back to.
- **Leaving with something unsaved.** A page holds its unload (`beforeunload`) while something in it
  would be lost. Electron shows nothing for that and stays, so the app asks "Leave without saving?"
  (`leave.ts`), with Stay as Enter's and Escape's answer: on a reload, a closing window and a page
  that goes elsewhere. Quitting asks once for all windows, before the first one closes, and Stay
  leaves everything running. The daemon stops after the last window has closed, and none opens
  after that. An update installs once the app has quit, so it waits for the same answer. A signal
  (Linux shutting down) ends the app without a question.
- **Offline.** When roll can't be reached the window says so and loads the page once roll answers.
- **This machine.** It ships the `roll` CLI (`<resources>/bin/roll`; in development
  `target/release/roll` or `ROLL_BIN`) and supervises `roll agent up`, which takes the API and
  token from `agent.json`. If the daemon exits, the app restarts it after 1 s, doubling up to
  30 s, and the delay resets after a minute of uptime. Output goes to `agent.log` in the app's
  logs directory, rotated at 10 MiB. On quit the app sends SIGTERM and then SIGKILL after 5 s. The
  child gets the login shell's PATH, so `codex`, `claude` and `git` are found when the app is
  started from a launcher.
  **First run:** with no `agent.json` (where the CLI keeps it: `ROLL_AGENT_CONFIG`, else
  `~/.config/roll/agent.json`), the app runs `roll agent login --json --api <api>`. It reads the
  `verification_uri` (`/dashboard/agents/connect?code=…`) from the output and opens it in the
  main window, where the user is already signed in, so approving is one click. When the CLI exits
  with the token saved, the daemon starts. The API is `api` in settings (`ROLL_DESKTOP_API`). For development, `ROLL_DESKTOP_DATA=<dir>` is
  a profile of its own (settings, session, logs), which never takes over `roll://` links.
  Unset, it is api.roll.sh for roll.sh and the web origin anywhere else. If `agent.json`
  disappears (`roll agent logout`, a revoked machine), the app stops retrying and offers
  "Connect this machine…" again. "Pause agents" stops the daemon and stays paused across
  restarts. With `daemon: false` in settings, the app leaves the daemon to something else.
- **Tray, badge and notifications.** The tray shows the machine's state: connected, connecting,
  offline and reconnecting, "offline · retrying in N s" while the daemon is down, paused, not
  signed in, or waiting for approval (with the code). The daemon's own "connected to roll as …"
  and "…; retrying in N s" lines tell it whether the link is up. The tray also shows how many
  agents are running and how many requests are waiting, with "Open agents", "Open roll", "Pause
  agents" and "Quit". The dock or taskbar badge counts the waiting requests. Each new approval or
  question posts one native notification, except while the Agents window is focused. Requests
  already waiting at launch don't notify. Clicking a notification opens the thread in the Agents
  window.

**The bridge.** The preload exposes `window.rollDesktop` in both windows. The main process only
accepts its messages from the app's own top frame in one of its windows, so the bridge does
nothing on any other origin. The page reports its state (from either window; the latest wins);
the shell never talks to the relay itself:

```ts
rollDesktop.window                    // "main" | "agents": the window this page is in
rollDesktop.setStatus({ running, pending: [{ thread, title, request, kind, summary? }], machines? })
rollDesktop.notify({ title, body?, thread? })
rollDesktop.onDeepLink((link) => …)   // { kind: "agents" | "thread" | "new" | "settings" | "connect", … }; returns unsubscribe
rollDesktop.openAgents(target)        // { kind: "canvas" } | { kind: "thread", thread } | { kind: "new" } | { kind: "settings" }
```

`apps/dashboard/src/lib/desktop.ts` has the same types (a test keeps them identical). Its
`useDesktop(data, focus)` is the canvas's one call: it sends the status from the agents store
whenever the status changes, and opens thread links with `focus("t:<id>")`. Its
`openAgentsWindow(target)` opens the Agents window from the main window and returns true; in a
browser, in the Agents window or in an older app it returns false, so the control navigates
to the corresponding agents path. In a browser every helper does nothing.

**Deep links.** `roll://agents`, `roll://agents/thread/<id>`, `roll://agents/new` and
`roll://agents/connect?code=<user code>` are registered at install (macOS `Info.plist`, Linux
`x-scheme-handler/roll`, Windows NSIS) and at runtime. They reach the running instance (one
instance at a time). Agents, thread and new links (and `openAgents`) go to the Agents window. If
it is closed, it opens on `/dashboard/agents`, `/dashboard/agents/<id>`, `/dashboard/agents/settings/owner` or `/dashboard/agents/new`. If it is open, it comes
to the front and its page gets the link through `onDeepLink` without a reload. While the page is
still loading, the link waits until the page listens. A page that never listens (one that isn't
the canvas) gets the link's URL loaded 3 s after it finishes loading. Connect links load the
connect page in the main window.

**Packaging.** electron-builder (`apps/desktop/electron-builder.yml`) builds a dmg and zip for
macOS, NSIS for Windows, and an AppImage, deb, rpm and Arch package for Linux, with the CLI as an extra resource.
The release installs each Linux package on its own distribution before it publishes anything.
`pnpm --filter @roll/desktop build` bundles main and preload with esbuild and renders the icons
from `@roll/brand` (`horizonSvg`) to PNG, ICNS and ICO. `pnpm --filter @roll/desktop dist`
packages for the host platform. The CLI it brings is the released one `rollCli` names in
`apps/desktop/package.json`, checked against its release's checksums (`scripts/stage-cli.ts`), or
your own build in `ROLL_BIN`.

**Releases.** To release, set `version` in `apps/desktop/package.json`, merge, and push the tag
`desktop-v<version>`. `.github/workflows/release-desktop.yml` packages every system for x64 and
arm64, signs and notarizes the Mac app (Mindroot Ltd's Developer ID; the credentials are secrets of
the environment `desktop-release`) and publishes `desktop-v<version>`, whose files are never
replaced. Last it points the rolling release `desktop-latest` at it: `latest*.yml`, which installed
apps read to update themselves (electron-updater; `autoUpdate` in settings turns it off or names
another feed), and `latest.json`, which https://roll.sh/download reads. The Windows installer isn't
signed yet, so Windows warns about it the first time. A pull request that touches the app packages
everything unsigned, as the run's artifacts. Either way each system's app is started before anything
is published (`scripts/check-start.ts`): it has to open its window and look for updates. Everything
the app needs is bundled into `dist/main.cjs`: electron-builder leaves out what a dependency needs
when pnpm keeps it in its shared store.
