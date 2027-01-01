# roll bots

Status: design. Nothing here is built yet. When a part is built, its routes move into
`http-api.md`, its tests into `test-coverage.md`, and this file keeps only the design.

A bot is a named teammate made of a provider CLI, instructions and memory. People mention it,
delegate issues to it, ask it to review, or chat with it. It plans, writes code, opens changes,
answers review and fixes failed checks. A lead bot owns a goal for days: it breaks the goal into
issues, delegates them to other bots, checks the pieces and reports.

Bots are built on what roll code already has:
- agent tokens (`agent:<name>`),
- the agents harness (daemons, the relay, sandboxes, endpoints),
- automations' durable runs,
- reviews, work items and the merge queue.

§12 says exactly what is reused and what is new.

Contents:

1. A page for newcomers
2. The model
3. Settings: who decides which credential
4. Authority
5. Flows
6. Credentials: modes, the pool, pacing, rules
7. Safety
8. The HTTP contract
9. Events, MCP tools, the access catalogue
10. The dashboard
11. The CLI
12. One engine: reused and new
13. Build slices
14. Open questions
15. Where I'd change the brief
16. AGENTS.md amendments

Appendices:
- Appendix A: what the providers say
- Appendix B: CLIProxyAPI, as confirmed

---

## 1. A page for newcomers

You make a bot in a minute. Give it:
- a handle (`rev`),
- a name and an avatar,
- a few lines of instructions,
- a home: your computer, or a private sandbox roll runs for you,
- a model.

It runs the real `claude` or `codex` CLI on that home, signed in as you, so it uses your plan.
Or it can use an API key.

You talk to it where you work:
- `@rev can you fix the flaky test?` in a change or an issue,
- **Delegate** on an issue,
- **Request review** from it,
- a chat in the agents page,
- the command palette, a schedule, a webhook, or Slack and Discord.

It answers in under two seconds with an acknowledgement. Then it keeps one comment up to date
while it works, and it ends every run with an answer or an error you can see.

It can't do everything a person can:
- It pushes only to its own branches.
- It never approves, never lands, and never resolves anyone else's thread.
- A change it wrote needs a person's approval before it lands.
- It can do only what both it and the person who asked can do, checked every time.

An organisation can also give its bots a **pool**: its members' own subscription sign-ins,
gathered in a proxy that runs on the org's own sandbox or machine. roll never holds those
sign-ins.

### Words

These words mean one thing each, everywhere: the code, the API, the dashboard and the docs.

| Word | Meaning |
| --- | --- |
| **bot** | A named teammate under an owner (a person or an org). Record `bots`, id `bot_…`. |
| **handle** | The bot's name, unique within its owner: `rev`. Written `@rev` in the owner's repos and `@owner/rev` elsewhere. |
| **personal bot** / **org bot** | A bot whose owner is a person, or an org. |
| **lead** | A manager (`can_lead`) planning a goal or delegating. It can also work directly for a person in chat. |
| **worker** | Any bot doing a piece of work. Every bot that isn't leading is a worker. |
| **subject** | What a session is about: a change, an issue (work item), a chat, or a test. |
| **session** | One bot working on one subject. It lasts as long as the subject: `bot_sessions`, `bss_…`. |
| **turn** | One unit of work in a session, started by one message or event: `bot_turns`, `btn_…`. |
| **asker** | The person whose message started a turn. |
| **principal** | The person whose rights a turn acts within. It's the asker, or for unattended turns the person who set the work up. |
| **home** | Where a turn runs: a machine (a computer running `roll agent up`), a sandbox, or a machine role (`{"kind":"role","role":"management"}`: whichever machine has it at each turn; docs/code/agents.md, "Roles"). A new bot with no home of its own gets the Management role when a machine has it. |
| **credential** | What pays for a turn's model calls: a plan sign-in, the pool, or a key or endpoint. |
| **plan** | A person's own subscription (Claude Pro/Max, ChatGPT Plus/Pro, …), used through the official CLI signed in as them. |
| **pool** | An org's CLIProxyAPI instance holding its members' plan sign-ins. Bots run on it. |
| **runs on** | The chip on every turn that says which credential and home it used, and which setting decided it. |
| **tracking comment** | The one comment a bot keeps editing on a change or issue while it works. |
| **request** | Something a bot needs from a person: an answer, an approval, a plan sign-off. It is "Needs you". |
| **hold** | A turn waiting on something that isn't a person: a plan limit, a budget, an offline home. It is "Blocked". |
| **stop** | Cancel a session's running and queued turns. **Emergency stop** does that for every session of a bot or an owner. |

The six states a person sees are one vocabulary everywhere:

| State | Glyph (lucide, 14px, 1.5 stroke) | Means |
| --- | --- | --- |
| Thinking | `LoaderCircle`, turning once every 1.6 s | A turn started and is reading or reasoning. |
| Working | `CircleDot`, accent | A turn is running tools: editing, running commands, pushing. |
| Needs you | `MessageCircleQuestion`, accent | A request is open for a person. |
| Blocked | `CirclePause`, muted | A turn is on hold (a limit, a budget, an offline home, a blocker, a pause), or the last was refused for something a person can fix (no plan set up, no access, no key chosen…). |
| Done | `CircleCheck`, muted | The last turn finished and nothing is queued. |
| Failed | `CircleX`, danger | The last turn failed (or was refused for something no one can fix) and nothing newer is queued. |

With reduced motion, `LoaderCircle` doesn't turn. Every glyph has its word next to it, or as
its `aria-label` when the word doesn't fit.

---

## 2. The model

### 2.1 Tables

The tables are in SQLite's dialect, in control.db through `code-sql`, like every roll code table
(AGENTS.md, "control.db"). Timestamps are Unix seconds, as in roll code's API
(`docs/code/feed.md`). The one exception is `bot_reservations.expires_at`, which is in
milliseconds like `ai_reservations` (`crates/code-control/src/ai/store.rs:49-130`).

```sql
-- A bot. Owner is a person's or an org's owner row (db.rs:17-35).
CREATE TABLE bots (
  id            TEXT PRIMARY KEY,            -- bot_<ulid>
  owner_id      TEXT NOT NULL,
  handle        TEXT NOT NULL,               -- as typed: [a-z0-9][a-z0-9-]{0,38}
  handle_lower  TEXT NOT NULL,
  display_name  TEXT NOT NULL,
  role          TEXT NOT NULL DEFAULT '',    -- one line, shown under the name
  avatar        TEXT NOT NULL DEFAULT '{"kind":"generated"}', -- or {"kind":"image","key":"…"}
  visibility    TEXT NOT NULL DEFAULT 'public',  -- public | members
  state         TEXT NOT NULL DEFAULT 'active',  -- active | paused | stopped
  can_lead      INTEGER NOT NULL DEFAULT 0,
  provider      TEXT NOT NULL,               -- claude | codex | …, from the home's ProviderInfo
  model         TEXT,                        -- NULL = the provider's default
  effort        TEXT,                        -- NULL = the provider's default
  credential    TEXT NOT NULL DEFAULT 'inherit', -- inherit | owner_plan | pool | asker_plan | endpoint | gateway
  endpoint_id   TEXT,                        -- when credential = endpoint
  teammates     TEXT NOT NULL DEFAULT 'ask_owner', -- personal bots: owner_plan | ask_owner | asker_plan
  home          TEXT NOT NULL,               -- {"kind":"machine","id":"…"} | {"kind":"sandbox","size":"…"} | {"kind":"role","role":"…"}
  owner_user    TEXT,                        -- the person, for a personal bot; NULL for an org bot
  full_access   INTEGER NOT NULL DEFAULT 0,   -- set at creation or by an admin. Existing selections stay intact.
  allow         TEXT NOT NULL DEFAULT '[]',  -- bots and apps whose text may start its turns
  fix_checks    INTEGER NOT NULL DEFAULT 1,
  github_signin INTEGER NOT NULL DEFAULT 1,   -- it may use its owner's GitHub connection (§4.6)
  budget        TEXT NOT NULL DEFAULT '{}',  -- {"monthly_usd":…, "session_usd":…, "turn_minutes":…}
  created_by    TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  UNIQUE (owner_id, handle_lower)
);

-- Per-repository limits in selected mode, which someone chose (a bot starts with Full access,
-- §4.1). An empty selection grants nothing.
CREATE TABLE bot_access (
  bot_id   TEXT NOT NULL,
  repo_id  TEXT NOT NULL,
  level    TEXT NOT NULL,                    -- read | write
  granted_by TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (bot_id, repo_id)
);

-- Instructions: people edit, every edit a revision.
CREATE TABLE bot_instructions (
  bot_id    TEXT NOT NULL,
  rev       INTEGER NOT NULL,
  text      TEXT NOT NULL,                   -- at most 16 KiB
  edited_by TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (bot_id, rev)
);

-- Memory: the bot writes; people list, edit and delete.
CREATE TABLE bot_memory (
  id         TEXT PRIMARY KEY,               -- bmm_<ulid>
  bot_id     TEXT NOT NULL,
  repo_id    TEXT,                           -- NULL = about the owner as a whole
  text       TEXT NOT NULL,                  -- at most 2 KiB
  private    INTEGER NOT NULL,               -- 1 when learned in a private repo or a members-only chat
  source     TEXT NOT NULL,                  -- {"kind":"turn","turn":"btn_…"} | {"kind":"person","user":"usr_…"}
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  edited_by  TEXT,                           -- last person to edit it, if any
  untrusted  INTEGER NOT NULL DEFAULT 0,     -- 1 when a turn wrote it while it held untrusted text, or a token added it (§7.8)
  confirmed_by TEXT                          -- the admin who confirmed it, if any
);

-- One session per (bot, subject) while it is open. A chat's subject is its person: one chat
-- per (bot, person), always open (see "A chat", below).
CREATE TABLE bot_sessions (
  id            TEXT PRIMARY KEY,            -- bss_<ulid>
  bot_id        TEXT NOT NULL,
  subject_kind  TEXT NOT NULL,               -- change | work | chat
  subject_id    TEXT NOT NULL,               -- chg_… | wrk_… | own_… (a chat's person, or a bot that asks)
  repo_id       TEXT,                        -- a chat's: the repo its next turn runs in, chosen again each turn; NULL: none
  open          INTEGER NOT NULL DEFAULT 1,
  ended         TEXT,                        -- done | stopped | failed | closed (subject closed)
  tracking      TEXT,                        -- the tracking comment's id, on a change or an issue
  branch        TEXT,                        -- bot/<handle>/<short id>, or the change's own branch
  change_id     TEXT,                        -- the change the bot opened, if it did
  machine_id    TEXT,                        -- where the latest turn ran
  thread_id     TEXT,                        -- the daemon thread of the latest turn
  started_by    TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  fresh         TEXT NOT NULL DEFAULT '[]',  -- a chat's fresh starts: [{"at":…, "after": <seq>}], the latest 50
  read_at       INTEGER,                     -- when its person last read the chat
  read_seq      INTEGER NOT NULL DEFAULT 0,  -- the newest turn that had ended then (a reply in the same second)
  space         TEXT                         -- a chat's: where its new things go, as its person answered (§4.5); own_…
);
CREATE UNIQUE INDEX bot_sessions_open ON bot_sessions (bot_id, subject_kind, subject_id) WHERE open = 1;

-- A turn: one message or event, one credential decision, one run.
CREATE TABLE bot_turns (
  id            TEXT PRIMARY KEY,            -- btn_<ulid>
  session_id    TEXT NOT NULL,
  seq           INTEGER NOT NULL,            -- 1, 2, … within the session
  key           TEXT NOT NULL UNIQUE,        -- idempotency: the source's id (comment, event, command)
  origin        TEXT NOT NULL,               -- mention | delegate | review | check | chat | palette
                                             -- | schedule | webhook | slack | discord | lead | sweep | carry_on
  asked_by      TEXT,                        -- the asker (usr_…), NULL when unattended
  principal     TEXT NOT NULL,               -- whose rights it acts within (usr_…)
  attended      INTEGER NOT NULL,            -- 1 when a person's message started it
  direct_chat   INTEGER NOT NULL DEFAULT 0,  -- 1 for a signed-in person's own chat request or reply (§7.5)
  message       TEXT NOT NULL,               -- what was asked, fenced as §7.1 says
  model         TEXT,                        -- a per-turn override, if any
  state         TEXT NOT NULL,               -- §2.2
  reason        TEXT,                        -- why held, refused or failed: a code from §6.6
  resume_at     INTEGER,                     -- for a hold that ends on a clock (a plan's reset)
  credential    TEXT,                        -- §3.4: {"mode":…, "decided_by":…, "label":…, …}
  home          TEXT,                        -- {"kind":"machine","id":…} | {"kind":"sandbox","id":…}
  automation_run TEXT,                       -- the automation run that carries it (§12)
  thread_id     TEXT,
  run_id        TEXT,
  loaded        TEXT NOT NULL DEFAULT '{}',  -- what it loaded: instructions rev, memory ids, repo files
  usage         TEXT NOT NULL DEFAULT '{}',  -- tokens, minutes, usd (keys only)
  reserved_usd  REAL NOT NULL DEFAULT 0,
  created_at    INTEGER NOT NULL,
  started_at    INTEGER,
  ended_at      INTEGER,
  chat_thread   TEXT,                        -- the Slack or Discord thread it was asked from (chat_bot_threads.id): its report goes there
  UNIQUE (session_id, seq)
);

-- "Needs you": a request from a bot to a person.
CREATE TABLE bot_requests (
  id          TEXT PRIMARY KEY,              -- brq_<ulid>
  session_id  TEXT NOT NULL,
  turn_id     TEXT,
  kind        TEXT NOT NULL,                 -- question | plan | approve_run | access | credential
                                             -- | review_ready | budget | blocked
  for_user    TEXT,                          -- one person, or NULL for "any writer on the subject"
  payload     TEXT NOT NULL,                 -- the question, the options, the plan revision, …
  state       TEXT NOT NULL DEFAULT 'open',  -- open | answered | expired | withdrawn
  answer      TEXT,
  answered_by TEXT,
  deadline    INTEGER,                       -- NULL = no deadline
  on_deadline TEXT,                          -- what happens then: expire | default:<option>
  created_at  INTEGER NOT NULL,
  answered_at INTEGER
);

-- Money reserved before a turn on a key is dispatched (the ai_reservations pattern).
CREATE TABLE bot_reservations (
  id         TEXT PRIMARY KEY,
  owner_id   TEXT NOT NULL,
  bot_id     TEXT NOT NULL,
  turn_id    TEXT NOT NULL,
  goal_id    TEXT,                           -- the lead goal it counts against, if any
  month      TEXT NOT NULL,                  -- 2026-12
  usd        REAL NOT NULL,
  expires_at INTEGER NOT NULL,               -- ms; renewed while the turn runs, lapses otherwise
  created_at INTEGER NOT NULL
);

-- Durable wake-ups. Written in the same write as what caused them; consumed after a cursor.
CREATE TABLE bot_inbox (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  owner_id   TEXT NOT NULL,                  -- the bot's owner: whose agents node consumes it
  bot_id     TEXT NOT NULL,
  key        TEXT NOT NULL UNIQUE,           -- the source's id, so a re-run write adds nothing
  kind       TEXT NOT NULL,                  -- mention | delegate | review | check | chat | lead | stop
  payload    TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE bot_inbox_cursor (owner_id TEXT PRIMARY KEY, last_id INTEGER NOT NULL);

-- Everything a bot or a person did to a bot, without content.
CREATE TABLE bot_audit (
  id       INTEGER PRIMARY KEY AUTOINCREMENT,
  owner_id TEXT NOT NULL,
  bot_id   TEXT,
  actor    TEXT NOT NULL,                    -- usr_… | bot_… | roll
  action   TEXT NOT NULL,                    -- created | edited | instructions | memory.add | memory.edit
                                             -- | memory.confirm | memory.delete | access | credential | turn.refused
                                             -- | stop | estop | pool.account.add | pool.account.remove
                                             -- | pool.settings | settings
  detail   TEXT NOT NULL,                    -- ids and setting names; never text, keys or sign-ins
  at       INTEGER NOT NULL
);
```

The general conversation on a change and comments on an issue don't exist today. `work_items`
has no comments (`crates/code-control/src/db.rs:140-162`), and a change's threads are review
threads (`/v1/code/changes/{id}/threads`, `review/api.rs`). Both get one small table:

```sql
CREATE TABLE comments (
  id           TEXT PRIMARY KEY,             -- cmt_<ulid>
  subject_kind TEXT NOT NULL,                -- change | work
  subject_id   TEXT NOT NULL,
  repo_id      TEXT NOT NULL,
  author       TEXT NOT NULL,                -- usr_… or bot_…
  body         TEXT NOT NULL,                -- markdown, at most 64 KiB
  tracking     INTEGER NOT NULL DEFAULT 0,   -- 1 = a bot's tracking comment, edited in place
  acks         TEXT NOT NULL DEFAULT '[]',   -- [{"bot":"bot_…","at":…}]
  created_at   INTEGER NOT NULL,
  edited_at    INTEGER,
  deleted_at   INTEGER
);
CREATE INDEX comments_subject ON comments (subject_kind, subject_id, created_at);
```

Work items gain what delegation and leads need:

```sql
ALTER TABLE work_items ADD COLUMN assignee   TEXT;  -- a person (usr_…): who answers for it
ALTER TABLE work_items ADD COLUMN delegate   TEXT;  -- a bot (bot_…): who does it
ALTER TABLE work_items ADD COLUMN parent_id  TEXT;  -- the goal it is part of
ALTER TABLE work_items ADD COLUMN acceptance TEXT NOT NULL DEFAULT '[]';
  -- [{"id":"a1","text":"…","check":"test"|null}]

CREATE TABLE work_blockers (
  work_id    TEXT NOT NULL,
  blocked_by TEXT NOT NULL,
  created_by TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (work_id, blocked_by)
);

CREATE TABLE work_plans (
  work_id     TEXT NOT NULL,
  rev         INTEGER NOT NULL,
  text        TEXT NOT NULL,                 -- markdown, at most 32 KiB
  children    TEXT NOT NULL,                 -- [{"title":…,"bot":"bot_…","acceptance":[…],"after":[…]}]
  budget_usd  REAL,                          -- the plan's estimate, reserved on approval
  written_by  TEXT NOT NULL,
  approved_by TEXT,
  approved_at INTEGER,
  created_at  INTEGER NOT NULL,
  PRIMARY KEY (work_id, rev)
);

-- A lead's goal: what the sweep reads.
CREATE TABLE bot_goals (
  work_id      TEXT PRIMARY KEY,
  bot_id       TEXT NOT NULL,
  session_id   TEXT NOT NULL,
  plan_rev     INTEGER,                      -- the approved revision
  principal    TEXT,                         -- who approved: children act within their rights
  state        TEXT NOT NULL,                -- planning | approved | running | done | stopped
  children     INTEGER NOT NULL DEFAULT 0,   -- made so far (the cap reads it)
  fingerprint  TEXT,                         -- the subtree's state when the lead was last woken
  woke_at      INTEGER,
  quiet_since  INTEGER
);
```

Owner tokens learn which bot and turn they belong to (§4.1):

```sql
ALTER TABLE owner_tokens ADD COLUMN bot_id     TEXT;
ALTER TABLE owner_tokens ADD COLUMN turn_id    TEXT;
ALTER TABLE owner_tokens ADD COLUMN expires_at INTEGER;
```

A person's own profile (§7.9) is keyed by the person, never by an owner:

```sql
CREATE TABLE person_profile (
  id           TEXT PRIMARY KEY,             -- ppf_<ulid>
  person       TEXT NOT NULL,                -- own_… (their roll code owner)
  kind         TEXT NOT NULL,                -- preference | note
  text         TEXT NOT NULL,                -- at most 2 KiB
  source       TEXT NOT NULL,                -- {"kind":"person"} | {"kind":"turn","bot":"bot_…","turn":"btn_…"}
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL,
  forgotten_at INTEGER                       -- a bot's forget, undoable for 7 days, then gone
);
CREATE TABLE person_profile_settings (
  person     TEXT PRIMARY KEY,
  other_bots INTEGER NOT NULL DEFAULT 1,     -- bots that aren't theirs read their preferences in their turns
  updated_at INTEGER NOT NULL
);
```

The settings tables are in §3. The pool tables are in §6.3.

### 2.2 States and transitions

**Turn** (stored in `bot_turns.state`):

```
queued ──▶ dispatching ──▶ running ⇄ waiting ──▶ done
  │  ▲          │            │                    failed
  │  │          ▼            ▼
  │  └──── held ◀────────  stopping ──▶ stopped
  ▼
refused | stopped
```

| From | To | When |
| --- | --- | --- |
| queued | dispatching | `bot.prepare` takes it. One turn per session dispatches at a time. |
| dispatching | running | The daemon accepts `thread.create`/`message.send` and the mirror shows the run. |
| dispatching | held | A credential, budget, limit, home or blocker check says wait (§6.6). |
| dispatching | refused | A check says no: rights, a stopped bot, a refused mode (§6.6). Ends with a visible reply. |
| held | queued | The thing it waited for changed: a reset passed, a home came online, a budget freed. |
| running | waiting | The thread opened a request, or the bot opened a `bot_request`. |
| waiting | running | It was answered. |
| running / waiting | done | The bot's report came (§7.6): the turn ends at it, whatever its run does after. |
| running | failed | The run failed, or ended without the terminal report (§7.6). Ends with a visible error. |
| running / waiting | stopping | Stop was asked. |
| stopping | stopped | The mirror shows the run interrupted, or the home has been offline for 10 minutes (the run is abandoned and the session says so). |
| queued / held | stopped | Stop was asked. |

**Session**: `open = 1` until the subject closes (a change landed or closed, an issue
closed), a person stops it, or it fails three turns running. A new mention on a closed
subject's bot opens a new session.

**A chat** is the exception, like a direct message: one per (bot, person), and it never ends.
It needs no repo. A bot with access to none still answers (§8.6). If an allowed repo cannot
be cloned on the selected machine, the chat can still use the permitted API tools without a
local checkout. Stop ends
the turn under way and what's queued behind it, never the chat; a failed or refused turn doesn't
close it, and `session_closed` can't happen to one. Its turns run one at a time, in
order; a message from its person while their turn runs steers it (not once its report is in:
that turn is over, §7.6, so the message is the next turn). Everything else writing into
someone's chat writes into theirs: a scheduled ask into its maker's (origin `schedule`, so it never
reads as their own words), ⌘K and Slack or Discord into the asker's (a thread's turns remember it
in `chat_thread`, so each report goes back to the thread it came from), and a request a turn
raises belongs to that turn there. A chat's conversation with the bot goes on: each turn continues
the provider thread of the last one that ran (`bot.start` with `thread`) when it's still the same
home, the thread is still in the mirror, the provider and the repo's project are the same, and no
fresh start came after it. Otherwise the turn quietly starts a new conversation, told the chat's
last six exchanges since the latest fresh start (each side bounded, fenced as `chat_recap`).
"Start fresh" (`…/chat/fresh`) marks where the next turn begins one told nothing; the transcript
stays. A chat is its person's only: nobody else reads it, an admin neither, and it's never in the
bot's work, its stats or its public activity. Old chats (one a message, and the `test` chats the
bot page used to open) were folded into each person's newest, their turns in order ahead of its
own (`bot_chats_one_per_person`).

How long a chat's conversation can grow is the provider CLI's own business: roll's idle compaction
(docs/code/agents.md) runs only on machines set to `before_cache_expires`, not by default, and a
bot's turn never takes the composer's "Compact and send". A conversation the CLI can't continue
fails the turn like any other failure, and the next one goes on (or starts again, with a recap).

**Request**: `open → answered | expired | withdrawn`. A request is withdrawn when its turn
stops.

**Goal**: `planning → approved → running → done | stopped`. A new plan revision while
`running` goes back to `planning` for the children not yet made.

### 2.3 Derived, not stored

The display state of a session is computed from stored rows and the daemon's mirror. It is
never stored, so it can't go stale:

1. **Needs you**: an open `bot_requests` row, or the mirror's thread has an open request.
2. **Blocked**: the active turn is `held`.
3. **Working**: the active turn is `running` and the mirror's latest activity is a tool call.
4. **Thinking**: the active turn is `dispatching`/`running` with no activity yet, or the
   latest activity is reasoning or text.
5. With no active turn, the latest turn decides (a chat reads its last turn's end until the next
   message: stopped, failed; it counts toward the bot's own display only while a turn of it is
   under way):
   - `refused` for a reason a person can fix (`asker_no_plan`, `no_access`, `no_endpoint`,
     `no_pool`, `no_home`, `estop`, `cap`): **Blocked**. Its `reason_text` says who and how.
   - `refused` because a person decided (`declined`, `bot_stopped`, `personal_bots_off`): **Stopped**.
   - `failed`, or `refused` for anything else (`no_repo`): **Failed**. A refusal isn't the bot
     failing, so Failed is kept for what can't be fixed.
   - `stopped`: **Stopped**.
6. **Done**: anything else.

These are derived too:
- the "runs on" text (from `bot_turns.credential` and `home`),
- who a session is waiting for,
- a bot's busy count,
- seat usage (§6.7),
- a goal's progress (from the children's states).

Live state, meaning activities, plans and tool calls, is always the daemon's mirror, as
everywhere in agents (AGENTS.md, "The daemon owns the truth"). The control plane stores only:
- the binding (session ↔ subject ↔ thread),
- the intent (turns, requests),
- what it promised (tracking comments, events).

### 2.4 A copy in another owner

Whoever manages two owners (their personal space and an org, or two orgs) copies a bot from one to
the other: **Copy to** in its menu, one yes. It's a new bot there, and the original stays as it is.

- **Along go** its name, face, colour and role, whether it's a manager, its instructions, its model,
  what it remembers that isn't about one repo (as private and as trusted as it was), and its
  repeating routines, turned off so nothing runs twice, as the routines of whoever copied it. A
  routine about a repo, one that waits for a condition and one that waits to be confirmed stay.
- **It starts fresh in** what belongs to an owner: its computer (the other owner's default), its
  credential, its repositories (Full access there), its manager, and its chats.
- A model or provider the other owner's computer doesn't have becomes that computer's own.
- It's a person's, in their session: what the bot remembers goes to other people.

A move is a copy and then deleting the original: its chats are about the old owner's work, with the
people there, so they never go along.

---

## 3. Settings: who decides which credential

Which credential a turn uses is a setting, read at dispatch on every turn and never cached.
Every turn records the setting that decided it (`bot_turns.credential.decided_by`). The
"runs on" chip and the audit log can then say why.

### 3.1 Owner level (org settings → Bots)

The settings live in `owner_bot_settings`. A person's own owner has the same row, and the
pool fields only apply to orgs.

```sql
CREATE TABLE owner_bot_settings (
  owner_id            TEXT PRIMARY KEY,
  default_credential  TEXT NOT NULL DEFAULT 'auto',   -- auto | pool | gateway | asker_plan | endpoint | owner_plan
  default_endpoint    TEXT,
  unattended          TEXT NOT NULL DEFAULT 'auto',   -- auto | pool | gateway | endpoint
  unattended_endpoint TEXT,
  asker_fallback      TEXT,                           -- an endpoint offered (never used unasked) to an asker with no plan set up
  personal_bots       INTEGER NOT NULL DEFAULT 1,     -- orgs: may members' personal bots act in this org's repos and space
  personal_work       INTEGER NOT NULL DEFAULT 0,     -- orgs: may the org's bots make things in a member's own space (§4.5)
  second_person       INTEGER NOT NULL DEFAULT 0,     -- a bot's change needs a writer other than its asker
  estop               INTEGER NOT NULL DEFAULT 0,
  estop_by            TEXT,
  estop_at            INTEGER,
  digest_hour         INTEGER NOT NULL DEFAULT 9,
  tz                  TEXT NOT NULL DEFAULT 'UTC',
  updated_by          TEXT,
  updated_at          INTEGER
);
```

| Setting | API field | Default | Who may change it | Where in the dashboard |
| --- | --- | --- | --- | --- |
| Default credential for the owner's bots | `default_credential`, `default_endpoint` | `auto`: an org with a pool uses `pool`; else an owner running a model gateway uses `gateway`; else an org uses `asker_plan` and a person `owner_plan` | owner admins (`Code::manages`) | Owner page → Settings → Bots → "How bots pay" ("Auto: the model gateway") |
| Credential for unattended work | `unattended`, `unattended_endpoint` | `auto`: the pool, else the model gateway (an org's bot only with a monthly budget of its own), else `default_endpoint`, else hold | owner admins | the same section, "When no one is waiting" |
| A key offered to an asker with no plan set up | `asker_fallback` | none | owner admins | the same section |
| Whether the org has a pool at all | a `bot_pools` row exists | no pool | org admins | Settings → Bots → "Pool" → Create pool |
| Who may use the pool | `bot_pools.pool_for` | `bots` | org admins | Pool → "Who can use it" |
| How accounts join | `bot_pools.join_policy` | `own_choice` | org admins | Pool → "Accounts" |
| Routing order | `bot_pools.strategy`, `pool_accounts.priority`/`weight` | `round_robin`, all priority 0 | org admins | Pool → "Routing" (a list you drag) |
| When every account is limited | `bot_pools.when_limited`, `fallback_endpoint` | `hold` | org admins | Pool → "When every account is limited" |
| Pool caps | `bot_pools.max_live`, `monthly_usd` | 2 live turns per account in good standing; no money cap (subscriptions cost nothing per turn) | org admins | Pool → "Limits" |
| Members' personal bots in org repos | `personal_bots` | on | org admins | Settings → Bots → "Members' bots" |
| The org's bots in members' own spaces | `personal_work` | off | org admins | Settings → Bots → "Members' bots" ("Let our bots do members' own work") |
| A bot's change needs a second person | `second_person` | off | owner admins | Settings → Bots → "Approval" |
| Emergency stop | `estop` | off | owner admins, and any writer can turn it **on** | Settings → Bots (a red switch) and the owner's bots settings (`/dashboard/bots/settings`) |

`join_policy`:
- `own_choice`: only a member adds their own account, and only they or an admin can take it
  out.
- `org_accounts`: admins may also sign in accounts the org itself owns, such as a Team seat
  bought for bots.

A member's own account can always be removed by that member, at any time. That isn't a
setting (§15.5).

**Why `auto` reads pool, then gateway, then plans.** An org that made a pool made it for its
bots, so the pool stays first. The owner's model gateway (docs/code/gateway.md) comes next: the
owner chose to put its machines' model access there, and its accounts are the owner's to share,
where a person's plan is theirs alone. "Running" is read fresh every turn
(`bots::gateway::running`): a plan whose host is still the owner's and whose gateway is on, as
the host last said. `effective_default` in `…/bots/settings` says what `auto` comes to now, and
the dashboard's "Auto: the model gateway" reads it.

### 3.2 Bot level (bot → Settings)

| Setting | API field | Default | Who may change it | Where |
| --- | --- | --- | --- | --- |
| Credential override | `credential`, `endpoint_id` | `inherit` (the owner's default) | owner admins; for a personal bot, the person | Bot → Settings → "How it pays" |
| Provider, model, effort | `provider`, `model`, `effort` | the home's first ready provider and its defaults | the same | Bot → Settings → "Model" |
| Teammates on a personal bot | `teammates` | `ask_owner` | the bot's person only | Bot → Settings → "When teammates ask" |
| Fix failed checks unasked | `fix_checks` | on | the same | Bot → Settings → "Checks" |
| Budget | `budget` | none on plans; $50 a month on a key | the same | Bot → Budget |
| Uses its owner's GitHub connection (§4.6) | `github_signin` | on: the connection of the owner it lists or imports for, within its person's rights | the same (never a bot) | Bot → Settings → "GitHub" |

`teammates`, for a personal bot that someone other than its person asks:
- `owner_plan`: the turn runs on the person's plan straight away.
- `ask_owner` (the default): the person gets a request, "Ana asked @rev to fix the flaky
  test. Run it on your plan?", with "Run on mine", "Run on Ana's plan" (shown only when Ana
  has set up a plan for bots) and "Decline".
- `asker_plan`: the turn runs on the asker's own plan, or doesn't run.

I recommend `ask_owner` as the default. It's one tap, it keeps a person's plan in their own
hands, and the person can switch to `owner_plan` once they trust the arrangement. Running a
teammate's work on your own plan is the "make your account available to anyone else" case in
the consumer terms (Appendix A).

A per-turn model override comes from the session composer's model picker, or `model` in the
API. A mention can't set it, because a mention is text and text never configures a bot.

### 3.3 Member level (org settings → Bots → "You")

| Setting | API field | Default | Who may change it | Where |
| --- | --- | --- | --- | --- |
| My plan for bots: the home my turns run on and its providers | `bot_member_homes` row | none | the member only | Settings → Bots → "You" → "Your plan for bots" |
| My accounts in the pool | `pool_accounts` rows with `member` = me | none | the member: add, remove, pause; an admin can remove | Pool → "Your accounts" |
| How much of my plan the pool may use | `pool_accounts.cap_percent` | 50 | the member only | the same card, a slider (10–100, step 10) |

```sql
CREATE TABLE bot_member_homes (
  owner_id   TEXT NOT NULL,                  -- the org
  member     TEXT NOT NULL,                  -- usr_…
  home       TEXT NOT NULL,                  -- {"kind":"machine","id":…} | {"kind":"sandbox","id":…}
  providers  TEXT NOT NULL DEFAULT '[]',     -- the providers they offer: ["claude"]
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (owner_id, member)
);
```

### 3.4 How a turn's credential is decided

`bot.prepare` (new, §12) runs this on every turn, reading every row fresh:

1. **Stops.** If `owner_bot_settings.estop` or `bots.state = 'stopped'` is set, the turn is
   refused (`estop` or `bot_stopped`). If `paused`, it's held (`paused`).
2. **Explicit choice.** A person answered a request that picked the credential ("Run on
   mine", "Run on the org's key"). `decided_by: "request:<brq_…>"`.
3. **Unattended.** If no person is waiting (`attended = 0`), the owner's `unattended`
   setting decides. `decided_by: "owner.unattended"`.
4. **A personal bot asked by someone else.** `bots.teammates` decides.
   `decided_by: "bot.teammates"`.
5. **The bot's override.** `bots.credential` when it isn't `inherit`.
   `decided_by: "bot.credential"`.
6. **The owner's default.** `owner_bot_settings.default_credential`, `auto` read as above (the
   pool, the model gateway, then plans). `decided_by: "owner.default_credential"`.
7. **The mode's own checks** (§6.6) may hold the turn, or switch it to the pool's fallback key
   when `bot_pools.when_limited = 'fallback'`. `decided_by: "pool.when_limited"`.

Unattended turns (step 3) take the model gateway too: `unattended: auto` is the pool, else the
gateway, else the default key. The gateway's accounts are the owner's, never an asker's, so this
keeps "unattended work never runs on an asker's plan". On an org's gateway, `auto` takes it only
for a bot with a monthly budget of its own (`budget.monthly_usd`): the org's paid accounts never
run unattended unbounded unless an admin chose `unattended: gateway`. Without either the turn holds
(`no_unattended`, "@rev has no monthly budget for work no one is waiting for on the model gateway.
…"). A person's own bots on their own gateway take it as their default. A turn on the gateway is
labelled "the model gateway", and its chip says "Model gateway".

What's stored:

```json
{
  "mode": "pool",
  "decided_by": "owner.default_credential",
  "label": "the org's pool",
  "provider": "claude",
  "endpoint_id": null,
  "plan_of": null,
  "pool_account": null
}
```

`pool_account` is never set: roll doesn't know which account the proxy picked (§6.3). The
label for non-admins is always "the org's pool".

---

## 4. Authority

### 4.1 A bot's caller

Today, an owner token named `agent:<name>` makes the caller an agent
(`Caller::agent`, `crates/code-control/src/lib.rs:466-472`). `manages` is false for it
(`crates/code-control/src/service.rs:164`). Two things are wrong for bots:

- **An org's agent token is the org.** `owns` compares the caller's owner id with the
  owner's (`service.rs:148`), so every repo of the org is the agent's at the top level.
- **A person's agent token reaches nothing of their orgs.** Owner tokens carry no orgs (only
  `session_caller` fills them, `lib.rs:868-877`).

Neither is "the bot's rights ∩ the person's rights".

New: `Caller::Owner` gains `bot: Option<Arc<BotCaller>>`, filled when the token has a
`bot_id`:

```rust
pub struct BotCaller {
    pub bot: BotRow,               // read on this request, never cached
    pub turn: Option<TurnRef>,     // the turn this token was minted for
    pub principal: Option<UserId>, // the turn's principal
    pub owner_user: Option<UserId>,// a personal bot's person
}
```

`Code::permission_on` checks the bot caller's current rights, using the least of these on each request.

1. the bot's mode. **Full access** covers its owner's current and future repositories up to
   write. A personal bot also follows its person's orgs. **Selected repositories** uses
   `bot_access.level` for that repo, with no grant for an absent repo,
2. the principal's permission on the repo (`repo_permission` as that person, with their orgs
   from `bot_orgs_of_owner`, which is `orgs_of_owner` plus, for roll's admin, roll's own orgs:
   roll's reserved names and the orgs the operator's token made, which their session reaches only
   as the operator. An org a person made, an admin or not, is never one, so a customer's org stays
   its members'. Read on every request, so losing admin ends it. Only a bot's repo access reads
   it (`Code::bot_person`); every other later act of a person's keeps memberships alone),
3. for a personal bot, its person's permission on the repo,
4. for a personal bot in an org's repo, nothing unless that org's
   `owner_bot_settings.personal_bots` is on.

**A bot works without a grant** (the user's request: "every permission by default so I don't
have to grant and grant"). Every bot starts with Full access: a new one from a person, the
dashboard, the CLI, and one a Full-access bot makes in any owner its waiting person manages, its own
or another (a narrowed bot passes on only its current repos; that bot's admins turn Full access on). Bots from before that nobody narrowed took Full access once, with an
`access` audit row (`access::full_by_default`): narrowed is a selected repo, a `PUT …/access`, a
selection at creation (`"mode":"selected"` in the `created` row, since #2961) or being made by a
narrowed bot; only an empty selection from before #2961 (a `created` row with no mode) counts as
never set. Selected repositories are only a way to narrow it, never a step
anyone must take. Full access never exceeds the rules below: each request is still the least
of the bot's own access, its asker's rights and its person's.

`PUT …/access` saves only what a turn could use: a personal bot's repo must be one its person
reaches now with that level (403 `beyond_your_rights`, or `personal_bots_off` when the org opted
out), whoever grants it, and Repository access offers exactly those (`settings::repo_options`:
the bot's person, within the caller's rights). A grant its turns would drop is refused, never
saved.

`owns` and `manages` are false for every bot caller. A bot manages nothing: an org bot's
token no longer makes it the org.

Tokens:

- Every turn gets its own token: an owner token named `agent:<handle>` with `bot_id`,
  `turn_id` and `expires_at` = the turn's end + 10 minutes (`TURN_TOKEN_GRACE_S`: its report
  and the run's last calls), and the row is deleted a day after that. It is the bot's MCP and API credential for that turn, through
  `Code::automation_api` (`agents/automations/context.rs:302`). That already mints
  `agent:<run_as>` tokens, and it now also sets `bot_id` and `turn_id`.
- A token named `agent:<x>` is refused when no bot `x` exists under the owner:
  - when a token is made: `400 no_bot` "There's no bot named x. Make it first: Bots → New bot."
  - when a token is used: `401` "This token's bot was deleted."
- The bare `agent:` token with no bot record goes away. There are no shims, because roll
  isn't public. The migration deletes such tokens. Automations whose `run_as` names no bot
  are paused with the reason "run_as names no bot: make @x or clear run_as".

### 4.2 What a bot can't do

Each limit is enforced in one place, and each refusal is a result the bot reads, with the
message the person also sees.

| Rule | Where | Refusal |
| --- | --- | --- |
| Pushes only to `refs/heads/bot/<handle>/…`, or the branch of the change it was summoned on when that branch is in the same repo | the git adapter's receive authorization: new `BotCaller::may_push(ref)`; and the `rlg_` grant's one ref (docs/code/agents.md, "agents in roll code") | `403 bot_ref` "Bots push only to bot/rev/… or the change they were asked on." |
| Never approves | the review submit route: an `approve` verdict from a bot caller | `403 bot_approve` "Bots don't approve. Leave a comment or request changes." |
| Never lands, enqueues or bypasses | land, enqueue and bypass routes | `403 bot_land` "Bots don't land. A person lands this change." |
| Never resolves another's thread | `/v1/code/threads/{id}/resolve` when the thread's author isn't this bot | `403 bot_resolve` "Bots resolve only their own threads." |
| Never manages the owner, except changing bots in a turn as §4.4 says | `check_manage` (`service.rs:170`), unchanged: `manages` is false; owner settings, credentials, endpoints, the pool, members, tokens and billing take `admin_owner`, which refuses a bot; bots only through `bots/manage.rs` | existing; `not_yours_to_change`, `beyond_your_rights` |
| Agent commands it may send | `agents/policy.rs` `agent_may`, unchanged: no full access, terminals, file writes, request answers, projects, endpoints or gateway | existing |

What a person decides for a bot or a goal is decided in their signed-in session, or by the
operator's own token: approving a goal's plan, answering a bot's request (whose plan pays, a
question, a plan), undoing a bot's action, their own plan for bots (`PUT …/bots/me`), and editing
or confirming a bot's memory (§7.8). No token
decides them, whoever holds it: not a bot's, an agent's (`agent:<name>`), an automation's, a review
app's, an owner's `rlc_…` or a person's own scoped or OAuth one (an agent working a goal would
approve its own lead's plan and set its budget aside). A chat button a person pressed (docs/code/chatops.md)
is their session (rolld's gate acts for them). Each route refuses a bot first with its own code,
then any other token with `403 needs_session`, "… needs your signed-in session: <page>", after it
found what it acts on (who can't see it still gets its 404): `Code::person_decides`, reading
`api::Via`. A call through roll's MCP server (`/v1/mcp` or `/v1/code/mcp`, or either's on the
repo's owner after a fleet's forward) is never the person, on their session or the operator's
token too (`Via::McpServer`): an agent may be driving the open session. rolld's gate refuses the
same rows first (`session_only` in roll-access's catalogue,
docs/permissions.md). The emergency stops stay any writer's, tokens too: stopping is the safe
direction.

### 4.3 A bot's change needs a person

There's a new rule in `Code::blockers` (`crates/code-control/src/queue.rs:225`), next to
`untrusted`:

- **`bot_authored`**: a bot opened the change or gave it the head it has, or any of its own
  commits (those the branch it's into doesn't have, by whichever parent) was brought by a bot
  caller. All the commits a push brings are noted before they're stored. A commit somebody else
  brought first stays theirs, whoever names it or pushes it again; "Update branch" carries the
  note over to the commits it makes. A bot's suggestion that a person applies is the person's. Past 5,000 commits of its own, in a repo bots write in, a
  change waits too. It is lifted by an approving review from a person with write access.
  With `owner_bot_settings.second_person`, that person can't be the session's asker.
- Message: "Written by @rev: a person with write access must approve it." With
  `second_person`: "…must approve it, and not @ana, who asked for it."

Rules and repo instructions come from the default branch's head, never from the change (AGENTS.md,
"Landing rules are blockers").

### 4.4 A bot changes bots, within its person's rights

The one exception to "a bot manages nothing", all of it in `crates/code-control/src/bots/manage.rs`:
a bot's turn changes the owner's bots through the same routes a person uses (`make_bot`,
`change_bot`, `set_bot_instructions`, `pause_bot`, `resume_bot`, `delete_bot`, `set_bot_access`),
and only when the turn's person (`principal`) manages the owner now (`Code::manages`, read on every
request) and is waiting on it (`attended`): 403 `beyond_your_rights` otherwise. An agent token
outside a turn manages nothing (403 `not_a_turn`).

- **Itself:** its name, look (seed, colour), one-line description (`role`), instructions (a new
  revision) and model and effort (`SELF_FIELDS`). Never its access, budget, caps, credential
  settings, `can_lead`, visibility, home, allow list or lead: 403 `not_yours_to_change`.
- **Other bots of the owner:** the same fields and whom one reports to (`OTHERS_FIELDS`, §5.11);
  make one (the input of `POST …/bots`, every unsaid choice defaulted on the server as the
  dashboard's popup does, never a credential, endpoint, allow list, budget or `can_lead`; its access
  at most the making bot's within the person's; plan limits count it; at most `CREATES_PER_TURN` =
  5 per ask, 429 `too_many_bots`); pause and resume one.
- **Another owner's bots** (its person's org for a personal bot): it only makes one there, always as
  its person's placement card (§4.5), made as them on their yes. The rest is a 403 `not_its_owner`
  that says so when its person is one of that owner's people, and a 404 when they aren't.
- **Never direct:** deleting a bot, changing its access, or making it lead (or stop leading) raises
  an `approval` request to the person, in their chat with the bot wherever the turn is (§5.12, "only
  ever in the person's chat"; "@lead wants to delete @ivy", 202 with it), done on their yes
  through the same route, as them; a decline changes nothing, and neither answer starts a turn
  (the card is the record; the bot has nothing to do with "approve"). The request says what it is in
  `BotRequest.manage` (`{action, bot, by, lead, error}`: handles, the ones it was asked with once a bot
  is gone, and for `can_lead` which way), never the asked body.
- **A name.** A bot made with no display name (a bot's turn, an API caller) is named from its
  handle, capitalised ("doc-writer" → "Doc writer"), as the dashboard's popup names a bot and makes
  its handle from that name.
- **Receipts.** Each change is a row on the turn (`Turn.actions`, `bot_actions`: `{id, kind, target,
  text, at, undone_at, undoable}`, kinds `bot.created`, `self.updated`, `bot.updated`,
  `bot.paused`, `bot.resumed`, `routine.created`, `routine.updated`, `routine.removed`, `repo.created`
  (§4.5), `profile.saved`, `profile.forgotten` (§7.9), `turn.lowered` ("Its own sandbox": the
  turn read outside text and its threads in `full_access` dropped to `auto_edit`; not undoable),
  `steer.held`, `home.moved` (or its sandbox was updated, §5.14) and `fresh.needed` (the same section; not undoable)) and an audit row naming the person and the bot
  (none for the profile's: it's the person's, never the owner's record). `POST …/bots/{handle}/actions/{id}/undo` is the person's or
  the owner's admins' (never a bot's): a bot it made that never worked is deleted (409 `in_use`
  once it has), a field goes back to what it was, a pause or resume flips back, a routine goes or
  comes back as it was (409 `undone`, `not_undoable`).

### 4.5 Where things go: a person's own space and an org's

A person often works in an org (their job) and has their own space too. A bot puts what it makes
in the right one without being told every time, and never moves anything across the line on its
own. All of it is `crates/code-control/src/bots/place.rs`.

**A turn's space**, worked out on every request from the turn (never stored on it):

| The turn | Its space | `why` |
| --- | --- | --- |
| on a change or an issue | the subject's repo's owner (an org's change: the org; a person's repo: that person) | `subject` |
| a chat whose person answered a "where" card | what they answered (`bot_sessions.space`; Start fresh clears it, and a "where" card from before a fresh start doesn't set it) | `chosen` |
| a personal bot's chat | the person it works for: their own space | `personal_bot` |
| an org bot's unattended work (a routine) | the org | `unattended` |
| an org bot's chat, where only one place is allowed | that place (with `personal_work` off: the org) | `only_place` |
| an org bot's chat, both allowed | nothing: the first thing it makes asks | `ask` |

**The space first, then the repo.** A chat's repo never decides its space. Its checkout is picked
within its space (`sessions::chat_repo`: the chosen place, else a personal bot's person's own space,
else the org bot's own org), and a chat whose space has no repo the bot reaches runs with none,
never in a repo of another owner's. A bot with Full access (the default since #2961) reaches its
person's orgs too, so without this a personal bot's chat would quietly move into an org's space. An
org's repo comes into a person's chat only through a placement card or a subject (a change or an
issue); a repo pinned on one turn (a carry-on after a GitHub import) is that turn's only and never
moves the chat's space.

**Where a bot may make anything at all**: the person's own space, an org bot's own org, or for a
personal bot an org its person is in now. Never another org (403 `not_your_space`), whoever says so.

**Making something.** A make with no owner goes to the turn's space, within the person's rights now
(made as them: `Code::owns` decides, as it would for them). A make that names the other space, a
chat with no place yet, or **any make from a turn that holds outside text** (its row, or its
token's live flow-guard mark) is a **card** to the person (`approval` with `place: {what, ask,
visibility}`, options `space:<owner>` and `decline`), done as them through the same route on their
answer. The card keeps what its answer came to (`answer.place`: what was made, or the refusal), and
a "where" card's answer is the chat's place from then on only when something was made. A make
answering a card is a result the bot reports ("waiting on you"), never an error and never retried.
A repo a bot makes is private unless it asks for `"public"`, and the card says which: a
`visibility` that isn't `"private"` or `"public"` is a 400, from a bot and from anyone's
`POST /v1/code/repos` alike, so the card never shows one thing while another is made. A "where"
card sets the chat's place only when it came from a turn after the chat's last fresh start.

**Access to what it made.** A bot keeps write access to a repo it made only where `PUT …/access`
would allow it: an org's bot only in its own org's repos, a personal bot wherever its person can
write. Every request reads it again (`bot_caller_with`, `bots/access.rs`): an org's bot never
reaches a repo outside its org whatever a row says, and a member's own bot reaches an org's repos
only while that org's `personal_bots` is on. `GET …/access` lists only what the caller reaches.

**Who pays across the line** is the org's, and is refused before any card (a card the person can't
make work would only waste their yes):
- a member's own bot in the org's space: only while the org takes members' bots (`personal_bots`,
  the same switch that already decides its repos; 403 `personal_bots_off`);
- the org's bot in a member's own space: only while the org lets its bots do members' own work
  (`personal_work`, off by default; 403 `personal_work_off`).

**A bot in another owner** (`POST …/bots` naming an owner that isn't the bot's own;
`api::ask_to_make`): always a card, whatever the turn's space, with who sees the bot (`visibility`,
only the owner's people unless it asks for `public`) and what it's told (the first 400 characters of
its instructions). What a yes couldn't make work is refused before the card: a person who doesn't
manage the owner or isn't waiting (`beyond_your_rights`), a taken or bad handle, a choice that's a
person's (§4.4). A narrowed bot's new bot has only the maker's own repos there. `answer.place.made`
is `{bot: "owner/handle"}`.

**Built now:** repos (`POST /v1/code/repos` from a bot's turn: an empty repo, the bot given write
access to it, a `repo.created` receipt). Connecting or importing one stays the person's call (the
GitHub import thread adds it through the same rule). Platform resources (projects, services,
databases, secrets) follow the same rule through the per-turn grant (`feat/bots-platform-reach`):
its rules are the person's rights in the turn's space only, and a create in the other space is the
same card. `place::of_turn`, `place::decide` and `place::may_work_in` are the one place both ask.

The prompt says where the turn is, where new things go, and that anything else is the person's
yes ("## Where you are").

Decisions (2026-12-17):
- **The subject decides first.** A change or an issue already belongs to someone; what a bot makes
  for it belongs with it. A person working an org's issue with their own bot still makes the org's
  things.
- **An org bot's chat with no repo asks, once.** The brief proposed that a person's direct chat
  always defaults to their own space. For an org's bot that would make every chat an org-paid
  personal workspace, and the other default would put a person's private things in the org. It's
  the one case that's really two places, so it asks in one card, and the answer sticks to the chat.
  A personal bot's chat is its person's own space, as the brief says.
- **Crossing is always a card, even when the person said so.** Text in a turn is never authority
  (§7.1): "put it in my personal space" could be a teammate's comment or an issue's body. The card
  is one tap, and it's the person's yes in that turn.
- **`personal_work` is off by default.** An org pays for its bots' work (its pool, gateway or keys)
  and can't see a member's own space: doing members' own work on that is the org's choice to make.
  The person's profile (§7.9) is exempt: it's the person's own data, not work.
- **Unattended work never asks.** No one is waiting: a routine of an org bot makes things in the
  org; anything else is a card in the person's inbox, like any request.

### 4.6 A bot uses its owner's GitHub connection

The person's goal: bots that work without them, bringing GitHub repos into roll. The user's
request (2026-12-18): "I want one GitHub connection for the whole roll app to be enough." So a bot
uses the one connection its owner has (docs/code/http-api.md "GitHub", `github/bindings.rs`): an
installation of roll's GitHub App bound to a roll owner, once, by one of its admins. Nobody connects
GitHub as themselves for a bot, and there is no Connect card per person or per bot. All of it is
in `crates/code-control/src/bots/github.rs`.

**What changed from #2963.** The first version used the turn's person's own GitHub sign-in
(`github_people`), so every member of an org connected GitHub before its bots could import for
them, and the list of a person's repositories was theirs alone (a picker card, the whole list only
in their own chat). With the owner's connection, the list is the owner's own data, which its members
see anyway; the per-person cards, the picker and the sign-in trip from a card are gone.

**Whose connection.** The owner the list or import is about:
- an org's bot: its org (`403 outside_its_org` when it names another owner);
- a personal bot: the turn's space (§4.5), else its person's own space; `into` names another the
  person is in;
- the installation named on an import: the owner it's bound to (an installation binds to one).

The installation's token is read inside roll on each call and never reaches the bot, the turn, a
log, an error, an answer or the model. The operator (`roll`) as the turn's principal has no person
to say yes (`403 no_person`). The bot's `github_signin` switch (§3.2; its name kept, it now means
"uses GitHub") must be on (`403 github_off`).

**Rights.** The least of the bot's (its switch, its org) and the person's now on that owner: in it
at all to list (`403 beyond_your_rights` otherwise), write on its repos to import (read on the
request and again on the yes). Who pays across the line is §4.5's (`place::decide`,
`place::may_work_in`: `403 not_your_space`, `personal_bots_off`, `personal_work_off`).

**Listing** (`GET …/bots/{handle}/github/repos?q=&into=`, `list_github_repos`): any turn, attended
or not, holding outside text or not: `{status: "ok", owner, installations, repos, truncated}`, the
owner's `GET /owners/{owner}/github/repos` with a row's `connected_repo` only when the person reads
that roll repo.

**What's bound before anyone connects.** Only what the migration could prove is a person's own
(docs/code/http-api.md "GitHub"): their user account's installation, in their own space. An org's
installation is never bound for it, so an org's bots ask its admins (below) until one connects it.

**Nothing bound is a status, and one ask per owner.** `{status: "install_app", reason:
"not_installed", owner, text}`; the bot's chat (or change's, or issue's session) is kept as waiting
on the owner (`github_install_waits`, one row per owner and session). Its admins see the ask once,
wherever the owner's GitHub shows (`GET /owners/{owner}/github` → `waiting: [{bot, bot_owner,
since}]`): "Install roll's GitHub App for acme", not a card per person or per bot. Binding an
installation (`bindings::bind`, from any of its ways) wakes every waiting bot with a turn in the
session it asked from (key `github-bound:{owner}:{session}:{at}`, not the person's direct turn:
roll made it), and the waits go.

**Nothing probes across tenants.** An installation the owner isn't bound to (another owner's that
the person isn't in, or nobody's), or a repository its token doesn't reach, is the same `{status:
"not_in_connection", repo}`. GitHub or roll failing is `{status: "unavailable"}` with nothing of the
cause (the log has it).

**Importing is the person's one yes** (`POST …/bots/{handle}/github/import {repo, installation_id?,
into?, name?, level?, visibility?: "private"}`, `import_github_repo`). The installation's token
shows the repository first (nothing, not even "already imported", is answered before it), then the
rights, then one card (202 `{status: "awaiting_approval", request}`): into the turn's own space an
`approval` card "Import acme/app as acme/app (private) and give @rev write" (`Import`, `Decline`);
anywhere else, or a turn holding outside text, §4.5's placement card for "app (private), imported
from acme/app on GitHub" (its `space:` yes imports there). `installation_id` left out: the owner's
binding for the repository's account (else its first). One roll has connected already is
`{status: "already_imported", repo}` (the bot asks for access with `set_bot_access`).

**Visibility is on the card.** A bot keeps it private (`visibility: "private"`) or leaves it out
("as on GitHub"); `"public"` is `400 bad_visibility`. What it'll get is in the card's title,
`GithubCard.visibility` (and `place.visibility`) and its bound data: the yes imports exactly that,
and never more open than GitHub has it then.

On "Import", in the person's signed-in session and only theirs (`403 not_your_card` to anyone
else; a teammate doesn't see the card at all, 404):
1. Everything is read again before anything is made: the switch, where it goes
   (`may_import_into`), the person's rights, the binding (`409 not_connected` in `answer.github`
   when the installation isn't bound to that owner any more) and the installation's reach
   (`not_in_connection`). Nothing is imported then, and the bot's next turn says why.
2. The repo is imported through `Code::create_repo` as the person (write on the owner, through the
   owner's own installation).
3. The bot gets `bot_access` at the least of what it asked (`write` by default) and the person's
   permission there (never admin); a bot with Full access gets no row.
4. A receipt (`bot_actions`, `repo.imported`) and an audit row naming the bot and the person.
5. The bot's next turn is queued (`answer:<card>`, the person's own direct turn) in the card's
   session, working in the new repo. A failure is on the card (`answer.github.error`, with its
   `code` for roll's refusals; roll's own failures as "Couldn't import it just now", the cause in the
   log only).
6. **Live.** The card (`answer.github.import`) and the receipt (`import`) carry the repo's import
   as it is; the sessions holding them are sent again on the agents stream when it starts or ends.

Cards are opened in one write with a key of their own (starting `github:{session}:{turn}:{hash of
data}`), so asking again in a turn shows the same open card, and a new one once it's answered.

**Other hosts.** GitLab, Bitbucket, Gitea and Azure DevOps (`crates/code-forge`) have no per-person
sign-in: a connection is an owner's pasted token, managed by its admins (docs/code/hosts.md,
"Connections"). A bot importing from them is a follow-up: either a person's own OAuth for each
host (kept and used as GitHub's is here) or a connection an admin lets the owner's bots use.

### 4.7 A person's own bot in their org

The user's request (2026-12-20): "I want to be able to tell [my bot] to create an org for the company
I work at and use personal bot there that others don't see … as easy as possible." Two parts, both
without a setting on the happy path: the org is made from the chat, and the person's own bot then
works there as their assistant, never as a bot of the org.

**An org from a chat** (`crates/code-control/src/bots/orgs.rs`). In a person's own chat with their
own bot, "make an org for Acme" is one card: "Create org **acme** (Acme Inc.) with you as its
admin", its handle editable on the card.

- The bot asks with `make_org` (`POST …/bots/{handle}/orgs {display_name, name?}` → 202
  `{status: "awaiting_approval", request}`). Only a personal bot's own turn in its person's own
  chat, asked by them (403 `not_a_bot`, `not_yours`, `not_a_turn`, `not_your_chat`). The handle is
  the bot's suggestion or the name's (`Acme Inc.` → `acme-inc`), else the first free of a few like
  it (`-hq`, `-team`, `-inc`, `2`…`9`; 409 `name_taken` when none is). Asking again in a turn shows
  the same open card.
- **Only the person's yes makes it.** Making an org is owner management: a bot never does it on
  its own, and roll's platform grant asks for `POST /v1/orgs` whatever its rules say (§5.14). The
  card (`approval`, `data.for = "org"`, `BotRequest.org = {name, display_name}`, options `create` and
  `decline`) is answered by its person alone (403 `not_your_card`), in their signed-in session
  (`person_decides`: never a token). `create` takes the handle they typed (`{option: "create",
  name}`), checked before anything is kept (400 `bad_name`, 409 `name_taken`, the card still open).
- **Made as them.** `OrgReach::make_org` (rolld: the workspace's `create_org` with their account as
  its actor and maker) is the same write as their own `POST /v1/orgs`: the org, its roll code owner
  under the same name, them its owner, `org.create` in roll's audit log. A disabled account makes
  nothing. The turn gets a receipt (`org.created`, not undoable: deleting an org is its owner's in
  its settings), and the bot's next turn is queued in the chat either way (`answer:<card>`), worded as
  the person's line in the chat as an import's answer is ("I created the org acme (Acme Inc.): I'm
  its owner…", or "Not now…"). What came of it is `answer.org`
  (`{name, display_name}` or `{error, code}`).
- **What's next is optional.** Under the made card the dashboard offers the org's next steps, each
  through the flow that already does it: connect the company's GitHub (the owner's one connection,
  §4.6), invite colleagues by email (the org's invites), and whether the person's bot works there
  (`personal_bots`, on in a new org). None is needed to start.

**Unseen by the org's members** (`crates/code-control/src/bots/assistant.rs`). A personal bot is a
record of its person's own owner, so the org's bot lists (`GET …/agents/{org}/bots`,
`GET …/owners/{org}/bots`, the sidebar's roster, mentionable) never held it. What it does in an org's
repo is masked by one rule, `assistant::masked_in`: a personal bot shown in a space that isn't its
person's own, unless its person made it `public` (then it's shown as itself and teammates may ask
it, §5.6). A personal bot is `members` (its person alone) unless they choose otherwise:

| Where | Its person | The org's members (and admins) |
| --- | --- | --- |
| A change it opened (`Change.bot`) | `{via: "ana"}` | `{via: "ana"}`: "@ana's bot" with the chip, nothing to open |
| `bot_authored` (§4.3) | "Written by @ana's bot" | the same: still blocks until a person approves |
| Its comments, tracking comments | `{kind: "bot", via: "ana"}` (their own session shows it in full) | `{kind: "bot", bot: "", handle: "", owner: "", via: "ana"}` |
| A mention's ack | `{via: "ana", session: null}` | the same |
| `GET /changes/{id}/bot-sessions`, `/work/{id}/bot-sessions` | its sessions (turns, requests, logs) | none |
| A teammate's `@ana/helper` | — | summons nothing unless its person made it `public` (§5.6 is for public personal bots) |
| Its threads in the agents mirror (a pool host is the org's machine) | theirs | `private_to` its person unless it's public |
| Inbox rows and mails naming it | "@ana's bot" | "@ana's bot" |
| Seats (`…/bots/seats`, admins) | — | "@ana's bot" among the member's bots |
| The org's audit log (`…/agents/{org}/bots/audit`, admins only) | — | `personal_bot.turn` (a turn started on its repo), `personal_bot.change_opened`, `personal_bot.pushed`: the person, the repo, when; bot "@ana's bot"; never what it was asked |

Its chats, turns, receipts and settings were already its person's alone (a chat is `private_to`
them; `GET …/agents/{person}/bots/…` is the person's owner's). It still acts within its person's
rights in the org, read on every request (§4.1): a member taken out of the org (or the org's
`personal_bots` turned off) stops their bot there on its next request. Who pays is §4.5's.

Decisions (2026-12-20):
- **Masked for everyone in the org's space, the person included.** A change's or comment's author
  is read without a caller in several places (events, mails, webhooks); one rule by space can't leak
  where a per-caller one could be forgotten. The person sees their own bot's sessions in full where
  the caller is known (its sessions, its chat).
- **Public is the person's way to show it.** A public personal bot is shown as itself everywhere,
  as before: the person chose that. Masking keys on the same setting rather than a new one.
- **Teammates' mentions need a public bot.** §5.6 let a teammate summon a person's bot by guessing
  `@ana/helper`; its ack ("asking @ana") then showed it to them. A private personal bot (the default,
  `members`) now answers only its person in another owner's repo; its person makes it public to be
  asked by teammates.
- **The audit row names the person, the act and the repo, never the ask.** It's the org's record
  of who did what in its repos, not the person's conversation.
- **"with you as its admin".** The maker is its `owner` (docs/orgs.md); the card says admin, the
  word the user chose: an owner administers it.

---

## 5. Flows

Each flow names existing functions with their file, and new ones as **new**.

### 5.1 Create a bot

1. A person opens `/dashboard/bots/new` (or `roll code bot create`). It asks for:
   - owner: me, or an org I administer,
   - handle,
   - name,
   - role,
   - home: one of my online machines, or "a private sandbox",
   - provider and model, from that home's `ProviderInfo.models` (`crates/agent-proto/src/lib.rs:1645-1829`),
   - instructions,
   - Full access, on by default (§4.1). The maker can turn it off to start with no repositories.
2. `POST /v1/code/agents/{owner}/bots` (**new**) checks, in one `db.write`:
   - the caller `manages` the owner,
   - the handle is free (`UNIQUE (owner_id, handle_lower)`),
   - the handle isn't a reserved owner name (`names.rs`) and isn't the name of a person with
     access to the owner's repos.

   It inserts `bots`, `bot_instructions` rev 1, any selected `bot_access` rows, the bot's automation (§12) and
   `bot_audit created`.
3. For a sandbox home, it sends `sandbox.create` through the existing sandbox path
   (docs/code/agents.md, "Sandboxes") for the owner, sized `small`. That happens after the write
   returns. The bot shows "Setting up its home…" until the sandbox's daemon says hello.
4. If the home's provider isn't signed in (`AuthStatus::Missing`), the bot's page shows the
   machine card's sign-in. It's the same component as the machine card (`components/agents/sign-in.tsx`).
5. **Test chat** (`POST …/bots/{handle}/sessions` with `subject: {kind: "test"}`) runs one turn
   so the person sees it answer before anyone else does.

### 5.2 A mention on a change

1. Ana (write access) posts `@rev the retry test is flaky, can you look?` with
   `POST /v1/code/changes/{id}/comments` (**new**). One `db.write` does all of this:
   - inserts the comment,
   - runs `bots::mentions(body)` (**new**; it generalises `chatops/github.rs:48 mention`: matches
     `@handle` and `@owner/handle` outside code, quotes and links),
   - for each bot found that Ana may summon (§7.2): appends to the comment's `acks`, inserts the
     bot's tracking comment ("Thinking…") if the session has none, inserts
     `bot_sessions`/`bot_turns` (queued) and a `bot_inbox` row keyed by the comment id,
   - promises the `comment` and `bot` events (`webhooks::Promises`).
2. The response carries the comment with its `acks`. The page shows the ack row at once
   ("@rev · on it" with a mono timer), which is well under 2 s, because it's the same request.
3. After `write` returns, it notifies the bot's owner's agents node. The inbox consumer
   (**new**, `bots::inbox`) runs there, takes rows after `bot_inbox_cursor`, and starts the
   turn's automation run (§12).
4. `bot.prepare` (**new** step):
   - re-checks rights (§4.1),
   - decides the credential (§3.4),
   - picks the home (§6.2),
   - reserves budget (§7.4),
   - loads instructions, memory and the default branch's repo instructions, and records them in
     `loaded`,
   - asks the relay for an `rlg_` grant for the session's branch.
5. `agent.start` (existing step) creates the daemon thread. On a later turn of the same
   session on the same home, `message` (existing) sends the message.
6. The mirror streams the run. `bot.report` (**new** step) edits the tracking comment as steps
   finish (debounced to once per 5 s), and posts the answer as a new comment when the bot reports
   (or the error, when the run ends without a report).
7. If Ana posts again while it runs:
   - another message from Ana goes to the thread as a steer (`message.send` with `mode: steer`) on the next
     step;
   - Bo's message on the same session is a new queued turn, run on Bo's credential after the
     current one (§5.6, §6.2).

Another product asks a bot the same way, never beside it: roll previews' "Ask a bot" on a note
or a failed preview (docs/previews.md) calls `Code::ask_bot_on_change`, which posts the person's
comment through this route's own write, `@bot` first, after checking that the comment would
summon that bot (a person who can write the repo, a bot their mention summons: 403 and 404
before anything is written). The product chooses the comment's words, which the turn reads as
its asker's (§7.1), so it never quotes an outsider's text or a fork's output there.

### 5.3 Delegate an issue

1. Ana sets the delegate on issue #12: `PATCH /v1/code/work/{id}` with `{"delegate": "bot_…"}`.
   The PATCH route already exists (`api.rs:145-169`) and gains the fields. Ana stays
   `assignee`. In the same write: a session on `(bot, work)`, a turn with origin `delegate`,
   and an inbox row.
2. The bot reads the issue and its comments. Writers' text is instructions; everyone else's is
   fenced (§7.1).
3. It works on `bot/<handle>/<short>`:
   - publishes with `thread.publish` (existing), which opens a change linked to the issue
     through `agent_links` (existing; docs/code/agents.md),
   - requests review from the issue's assignee (`request_review`, existing MCP tool).
4. The tracking comment on the issue links the change. The answer comment says what changed and
   what's left.
5. Clearing `delegate` stops the session, as §5.9 describes.

### 5.4 A review request

1. Ana requests a review from @rev: `POST /v1/code/changes/{id}/review-requests` with
   `{"kind":"agent","name":"rev"}` (existing route; `ReviewerKind::Agent`, `review/mod.rs:57`).
2. `request_review` (`review/mod.rs:1048`) delivers only to apps today. It now also inserts a
   session, turn and inbox row for a bot, in the same write.
3. The turn reads the diff through the API, never a checkout of the head:
   - for a trusted change, it may check the head out to run tests, under §7.3's rules;
   - for an untrusted change (a fork, `trusted: false`), it gets the diff only and runs nothing.
4. It submits a review with `comment` or `request_changes`, never `approve` (§4.2), plus line
   threads. The review's `Reviewer` is `{kind: Agent, name: "rev"}`.

### 5.5 A failed check

1. A check fails on the head of a change a bot authored. The `check` webhook event's promise
   (`webhooks.rs:91`) already lands in the outbox. A new consumer of the land and check
   cursor, `bots::checks`, inserts an inbox row when:
   - `bots.fix_checks` is on,
   - the session is open,
   - this check has failed fewer than 3 times in a row on this session's heads.
2. The turn is unattended (no person asked). Its credential follows `owner.unattended` (§3.4),
   and its principal is the session's last asker.
3. The bot gets the check's name, its log tail (16 KiB, fenced as data) and the head. It pushes
   a fix to the same branch.
4. On the third failure in a row it stops trying and opens a `blocked` request: "I couldn't
   get `test` green after 3 tries. Last error: … ."

### 5.6 A teammate mentions a personal bot that runs on a plan

A **public** personal bot (its person chose `public`): a private one answers only its person in
another owner's repo, and a teammate's mention of it summons nothing (§4.7).

1. Bo (writer in `acme/web`) writes `@ana/rev fix the lint` on a change. The checks are:
   - Bo has write access,
   - Ana (the bot's person) has write access to `acme/web`,
   - `acme`'s `personal_bots` is on,
   - @rev has Full access or its selection includes `acme/web`.
2. @rev's `teammates` is `ask_owner`. The ack row says "@rev · asking @ana". A `credential`
   request goes to Ana with "Run on mine", "Run on Bo's plan" (only if Bo has set up a plan for bots)
   and "Decline", with a 4-hour deadline that expires the request.
3. The answer decides `decided_by: "request:brq_…"`:
   - **Run on mine**: the turn runs on Ana's home and plan. The chip says "runs on @ana's
     Claude plan, @ana's Mac".
   - **Run on Bo's plan**: it runs on Bo's home. The chip says "runs on @bo's Claude plan,
     @bo's sandbox".
   - **Decline**, or the deadline passes: the turn is refused, and the tracking comment says
     "@ana didn't run this. Mention an @acme bot instead."

### 5.7 A lead's goal, from plan approval to the last landing

1. Ana delegates goal issue #40 ("Add SSO") to @lead (`can_lead = 1`). A session opens, and so
   does `bot_goals` in `planning`.
2. **Plan.** The lead's turn has read-only tools only (§7.5):
   - it reads the issue, the code (search and file reads through the API) and the issues,
   - it writes the plan with `PUT /v1/code/work/{id}/plan` (**new**; rev 1, the children with
     their bots, acceptance criteria, order and `budget_usd`),
   - it opens a `plan` request for Ana.

   The goal's tracking comment becomes the living status comment, with the plan card on top.
3. **Approval.** Ana approves rev 1 (`POST /v1/code/work/{id}/plan/approve`). In one write:
   - `work_plans.approved_by`,
   - `bot_goals.state = approved`, `principal = Ana`,
   - a `bot_reservations` row for `budget_usd` when any child runs on a key,
   - an inbox row `lead` (`plan_approved`).
4. **Breaking it down.** The lead's next turn:
   - creates each child issue with `create_work` (existing MCP tool) carrying `parent_id` and
     `acceptance`,
   - links blockers with `set_work_blockers` (**new**),
   - delegates each unblocked child (`delegate_work` → `PATCH /v1/code/work/{id}`).

   Each delegation is §5.3: its own session, on the worker bot's own home and credential
   settings, with principal Ana. A child created past the caps (§7.5) is refused with a reason
   the lead reads.
5. **Waking.** The lead runs only when one of these lands in its inbox:
   - a durable event about its subtree: a child's state changed, a child's change landed (the
     land log, `Store::land_log`), a child opened a request, a check failed 3 times,
   - the sweep.

   The sweep, `bots::sweep` (**new**, plain code, no model), runs every 5 minutes on the owner's
   agents node. For each running goal it hashes the subtree's state: children's states, their
   changes' heads, their check states, open requests. It wakes the lead only when that
   fingerprint differs from `bot_goals.fingerprint`, or when a child has been quiet for 30
   minutes ("Quiet for 30m"; once per child until it changes). The same fingerprint never
   wakes it twice.
6. **Unblocking.** When a child is done, the lead's turn delegates the children it unblocked.
7. **A child is done** when all three of these hold, and the sweep checks them in code before
   the lead hears of it:
   - its change landed through the merge queue (a land-log entry from the queue, not a bypass),
   - every required check is green at exactly the landed head,
   - a review that shared no context with the worker passed. That's roll's own reviewer
     (`crates/code-review`) or a different bot's fresh session given only the diff and the
     acceptance criteria, never the worker's transcript.
8. **The last landing.** When every child is done, the lead's final turn:
   - checks each acceptance criterion of the goal (a criterion with `check` is met by that
     check at the head; the others by the reviews),
   - posts the report,
   - opens a `review_ready` request for Ana: "Every piece landed. Close #40?"

   The lead doesn't close the goal; Ana does (§15.9).
9. The **daily digest** (`GET /v1/code/bots/digest`, and a feed item at `digest_hour`) lists:
   - each running goal: done/total, what's blocked, what needs whom, spend,
   - each bot's sessions that changed state.

### 5.8 Hitting a plan limit

1. **Before a turn.** `bot.prepare` reads the home's `ProviderInfo.usage_limits` (reported in
   band by the CLI, never from the credential):
   - An **unattended** turn on `owner_plan` or `asker_plan` with any window at ≥ 80% is held
     (`plan_paced`, `resume_at` = that window's `resets_at`). The tracking comment says:
     "Waiting until 14:20: your Claude plan is at 82% of its 5-hour window, and work no one is
     waiting for stops at 80%."
   - An attended turn runs.
2. **During a turn.** The CLI reports a limit (a rate-limit error, or a window at 100%):
   - The turn fails with reason `plan_limit`.
   - `bot.report` posts: "I hit your Claude plan's limit. It resets at 14:20, and I'll carry
     on then."
   - A continuation turn is queued and held until `resets_at`.

   If the person has chosen a different billing path for this bot, the comment offers
   "Continue on key 'acme-anthropic'". It's a button, never automatic.
3. **On the pool.** The proxy moves to another account by itself (Appendix B). Only when every
   account is limited or capped does it answer 429:
   - With `when_limited = hold`, the turn is held (`pool_limited`): "Every account in the org's
     pool is limited. The first frees up at 14:20."
   - With `fallback`, the turn continues on the org's chosen key:
     `decided_by: "pool.when_limited"`, and the chip says "runs on key 'acme-anthropic'
     (the pool was limited)".

### 5.9 Stop

1. Stop comes from:
   - the Stop button on the tracking comment, the session or the bot,
   - `@rev stop` from a writer,
   - `POST /v1/code/agents/{owner}/bots/{handle}/sessions/{id}/stop`,
   - clearing the delegate,
   - closing the subject.

   One write:
   - marks queued and held turns `stopped`,
   - marks the active turn `stopping`,
   - withdraws its requests,
   - releases its reservations,
   - inserts an inbox row `stop`.
2. The consumer sends `run.interrupt` (existing relay command) to the turn's thread. The daemon
   interrupts its tasks too.
3. When the mirror shows the run interrupted, the turn is `stopped`, and the tracking comment
   ends with: "Stopped by @ana at 14:02. Kept: bot/rev/a1b2 (3 commits, pushed). Not done:
   the migration test."
4. If the home is offline, the comment says "Stop sent. @rev's home is offline, so it stops when
   the home reconnects. Nothing new starts." After 10 minutes the turn is `stopped` anyway, and
   the daemon drops the run on reconnect, because the command id is idempotent.
5. **Emergency stop** (`POST …/bots/{handle}/estop`, or `POST /v1/code/agents/{owner}/bots/estop`
   for the owner) does all of this for every open session of the bot or owner, and refuses new
   turns until it's turned off.

### 5.10 Bots talking to each other

A bot, in one of its turns, sends another bot of an owner it can see a message
(`message_teammate`, `POST …/bots/{handle}/exchanges` with `{to, mode, message}`, its turn's own
token): `ask` (it wants the answer), `work` (it hands work over and wants the report) or `tell`
(no reply). `crates/code-control/src/bots/exchanges.rs` holds all of it.

- **Whose work it is.** The receiving turn is a turn in the root person's own chat with the
  receiver: the person the chain started from (`principal`, or a routine's maker) reads it there,
  and every request it raises (a question, an approval, a credential ask) goes to them in
  `bot_requests`, never to the bot that sent it. Its `asked_by` and `principal` are that person's,
  `attended` is the root turn's, and `relayed_by` names the sending bot. Its rights are the least of
  the receiver's and the person's (`BotCaller`), and its credential is what §3.4 decides for "this
  person asked this bot", attended or not: no new path. A chat with the root person is better than
  a conversation between two bots: the person already reads it, nobody else can, and the receiver
  works there as if they'd asked it themselves.
- **The sender's record.** `Turn.exchanges` lists what a turn sent: `{id, bot, mode, message,
  state (sent, running, answered, stopped, stalled, failed), reply (the report's first lines, at
  most 4,000 characters), turn, at, ended_at}`.
- **Who reads it.** The person in whose chats it was said, and the bots that said it. A change or
  an issue is read by others, on a public repo by anybody, so there the turn that asked has no
  `exchanges`, the turn that brings the answers says only that they came, and the step's line is at
  most "asked @rev" (no name for a bot of another owner). What the bot then writes there is its own.
  `exchanges::unsaid` is the one rule: for sessions, events, webhook deliveries and automations'
  events, ones kept from before too, as they're read.
- **The answer comes back durably.** When a receiving turn ends, its exchange records how, in the
  same write. Once the sending turn has ended (done) and every `ask` and `work` it sent has ended,
  roll queues one turn in the sender's session (origin `bot`, the same provider conversation)
  carrying every answer at once, each under a roll-written label ("[From @rev · what you asked
  (answered) · information only]"), any such label inside the text escaped.
- **In the roster.** While another bot's words are a chat's last line, `ChatSummary.last` says
  whose: `from` "asked" (an `exchange` turn: `by` the bot that sent it) or "answered" (a `bot`
  turn: the first answer's words, not roll's label, and `by` the bot that gave it); the dashboard
  reads "@rev asked: …" and "@fixer answered: …". Once the chat's own bot has replied it's
  `bot` again. A turn still
  under way reads them with `teammate_replies` (`GET …/exchanges`), and those aren't brought back
  again.
- **Limits** (`exchanges.rs`, each refusal a sentence the bot reads):
  - a chain passes through at most `MAX_CHAIN` = 3 bots (409 `too_deep`), never back to one on
    the way (409 `ancestor`);
  - at most `MAX_PER_ROOT` = 12 messages for one person's ask (429 `too_many_messages`);
  - the same message to the same bot in one ask is answered once (200 with the first exchange);
  - a receiving turn with no step and no end for `STALL_S` = 4 hours ends `stalled`, and its
    sender is told;
  - stopping the root turn stops everything under it (`cascade`), and so do pausing a bot and the
    emergency stops (`cascade_from_bot`).
- A turn whose person couldn't ask the receiver themselves can't reach it through another bot:
  403 `cannot_summon` (`may_summon`).

### 5.11 A manager and its team

A manager is a lead (`can_lead`, §5.7) with bots that report to it.

- **`Bot.reports_to`** is a lead's handle or null, and **`Bot.team`** the handles of the bots
  that report to it (`GET …/bots` groups them). It's set by whoever manages the owner (`POST` and
  `PATCH …/bots`), or by a bot's turn within its person's rights (§4.4, never on itself); a bot a
  lead's turn makes reports to that lead unless the input says otherwise. Only a lead has a team
  (400 otherwise), never in a cycle (400 `cycle`), at most `REPORTS_DEPTH` = 8 leads up
  (`bots/api.rs`). A bot that stops leading, or is deleted, leaves its reports with none.
- **No setup.** A report takes its lead's work (a session on a change or an issue, a mention in a
  comment) without its allow list naming the lead (`bots::reports_to`, read on every request),
  still within its own access and the person's rights. Messages (§5.10) need no setup for any bot.
- **A goal from the chat.** A lead's prompt names its team. Asked in its chat ("ship SSO"), it
  writes the issue (`create_work`) and delegates it to itself (`delegate_work`): the issue is a goal
  (§5.7) that the person waiting on the turn answers for (its assignee) and approves the plan of.
  Only attended, only when that person writes the repo, and never an issue another bot has (409
  `taken`; `Code::lead_takes_goal`). The goal runs in its own planning session. A manager can
  still code in its direct chat while it plans and delegates in the goal session (§7.5).
- **Progress in the chat.** The person who answers for a goal hears in their chat with its lead,
  with no model turn (`goals::tell_person`: a turn of origin `progress`, done at once, unread as
  usual): when a plan is ready to approve, and at each sweep when an issue is newly done or stuck
  (it needs someone, or it's gone quiet), once per change (`bot_goals.told`).

### 5.12 Routines from a chat

A bot's turn makes, changes, pauses and removes routines (`make_routine`, `change_routine`,
`remove_routine`, `list_routines` on the schedules routes) for the person waiting on it, as that
person: only when they manage the owner and are attended (§4.4), and only their own routines (any
other is a 404). Each is a receipt on the turn with Undo (`routine.created` drops it,
`routine.updated` puts it back, only while the routine is as that change left it: one changed
since is a 409 `stale`). A routine runs as its maker, unattended, on the credential §3.4
decides for unattended work. A routine acts as whoever wrote its current words: an edit makes
its editor its maker, within the grant they edited it with, and an Undo puts back the previous
words with the previous maker and what they were asked within, never the undoer's.

- **Still admins'.** A member doesn't make routines: an unattended run spends the owner's
  unattended credential (§3.4, §6.6), whose use is the admins' to decide, and nothing would cap a
  member's own routines against it. A bot makes them only for a person who manages the owner.
- **At most** 20 a bot, 5 of them one person's (`MAX_PER_PERSON`, 409 `too_many`), runs at least 15
  minutes apart.
- **Once.** `at` (Unix seconds, at least a minute ahead) in place of `cron` makes a routine that
  runs at that minute (`once`; a cron of that minute in UTC on the automations engine, no second
  scheduler) and then turns itself off with the note "Ran once."
- **A check before the model.** `only_if` is `default_branch_moved` (the repo's default branch
  moved since the last run) or `open_changes` (it has open changes). When it fails nothing runs
  and the routine's note says why ("Skipped: acme/web's main hasn't moved since the last run.").
  Run now skips the check.

#### Unattended to the end

A routine like "every night, check staging's logs; if it's failing, open a fix and redeploy
staging" has to finish without anyone there. Six things make that work.

- **Its commands wait for no one.** On the bot's own sandbox they run at once, sealed from the
  network, and whatever else would ask is refused at once, so the run always goes on (§7.3, "Sealed
  commands").
- **Its repo.** `repo` (`owner/name`, optional) is the repo the routine's turns check out, in
  place of the chat's best repo (§2.1). Making or changing a routine with one is refused (400
  `no_access`) unless the bot reaches the repo within its maker's rights then. A run checks again
  at its rights then: a routine whose bot lost the repo turns itself off and says why, as a
  routine whose maker no longer manages the bot does. The turn keeps it (`bot_turns.routine`), so a
  carry-on works in the same checkout. `only_if`'s repo checks read this repo when it's set.
- **A real condition.** `only_if` can also be
  `{"kind": "service_failing", "service": "svc_…", "environment": "staging"}`. Before the model
  runs, roll reads that environment as the maker (`GET /v1/apps/services/{id}/environments/{env}`
  in process, through rolld's gate as their session would be). It asks the bot only when the
  environment's `attention` holds `crash_loop` or `deploy_failed`. A healthy night is one read
  and no turn ("Skipped: web's staging is healthy."). An environment the maker can no longer
  read skips the run and says so. It's checked when the routine is made too: 400 when the maker
  can't read the environment.
- **Standing approvals.** A routine can carry its maker's yes, given in advance, to one thing:
  the service's own deploy to one environment. `standing: [{action: "deploy", service,
  environment}]`, at most `STANDING_MAX` = 5 a routine (decided 2026-12-18, review of #2971).
  - **Not a rule.** A rule names an action on a resource (roll-access's `write` on a service in
    staging), and that would let the run change staging's variables, start command or branch,
    and then deploy them. So a standing approval is set on each run's platform grant as what it
    is (`Store::set_standing`, roll-access's `flow::Standing`). It answers a rule's ask about
    exactly the service's own deploy (docs/mcp.md, "A service's own deploy"), and nothing else
    the run might do there. For the service's own deploy it also answers the flow guard's hold on
    acting after outside text (the run read an issue, then deploys people's code with people's
    settings). It never answers data going out, unusual behaviour or a quota. The
    grant still acts within the maker's rights, decided again on every request (docs/permissions.md,
    "Within").
  - **A person's yes, in their session.** Only its person, signed in, adds one (403
    `needs_session` for any token, their own included). A bot's turn that asks for one gets a
    card for its person instead (`data.for = "manage"`, action `routine.standing`). Their yes adds
    it through `PATCH` in their session, with a receipt on the turn that asked
    (`routine.approved`); Undo takes it away. Taking one away is anyone's who may change the
    routine.
  - **Its maker's own.** Whoever edits a routine becomes its maker (its runs act within their
    rights), and the standing approvals another person gave go. The receipt and the answer's
    `dropped` say which.
  - **Never in advance:** production, an environment that asks for approvals (apps'
    `approvals`, roll's "protected"), a preview's environment, a delete, revealing a credential,
    and anything that isn't a service's deploy. Each is refused when the routine is made (400
    `not_standing`, saying which). At each run every standing approval is checked again, as its
    maker reads the environment and as roll-access decides it for them (`POST /v1/access/check`
    with its rule, `unprotected`). One whose environment is production or protected now, or one
    the maker may no longer give, is left out of the grant, and the routine's note says so.
- **A routine an untrusted turn changed waits for its person.** A routine made or changed by a
  token that read outside text in the last hour (the flow guard's mark: a bot's turn that read an
  issue, a person's agent) is kept, with what was read (`untrusted.what`). It's paused, though,
  and its standing approvals don't apply. It runs again only once its person confirms it in their
  session: `PATCH {confirm: true}`, or their yes on the card a bot's turn opens for them
  (`routine.confirm`). Otherwise the words it read would run every night once the mark's hour
  was over. Run now on it is 409 `schedule_off`.
  A bot's turn keeps what it read for as long as its conversation goes on (`bot_turns.read_outside`:
  what), by a tool or by route: a record by someone who can't push, an event stream, a public repo of
  people the bot doesn't work for, and what git serves of a repo that has work from outside which
  hasn't landed. What it makes, and what it asks another bot for, has it too, and a routine keeps it
  for its runs. So a chat that read such a text asks its person about every routine, and says why,
  until they start fresh.
- **A yes to a routine's card is for what the card showed.** `routine.standing` and
  `routine.confirm` say the routine's words, when it runs, its repo, its check and what it may do
  without asking, and keep a digest of the first four (`data.body.shown`). A change of any of them
  closes the open cards, and a bot's turn opens new ones with what they are now (an approval in
  advance a closed card asked for is asked again). A yes compares the digest with the routine in the
  write that changes it: anything else is 409 `stale` ("It changed since you were asked. Read it
  again.") and changes nothing, and the chat says it wasn't done and why (`manage.error`).
- **A routine that waits for its person always has one open card for them**, for what it says now
  (`routine.confirm`, `schedules::ask_to_confirm`). Every change of a paused routine opens it when
  there's none: a bot's turn in its own chat, anything else (their token, the page, an Undo, a yes
  that was refused) in theirs with the bot, begun if they have none (`data.by_roll`: no turn
  carries on from it, and it's never put on a parked turn, whose routine would wait for it).
  Whoever edits a routine is its person from then on, so the card is theirs. Stop leaves it open:
  the routine waits on its person, not on the turn. Removing the routine (or its bot) closes every
  open card about it. After their no it stays paused with no card, and turning it on asks again. Two
  things end the wait without the card: its person saves words of their own in their session over
  the ones they were shown (`rev`, which the routine's form sends), or an Undo puts back a routine
  that wasn't waiting. Then it goes on as it was before the pause: one that was off stays off
  (`bot_schedules.resumes`).
- **These cards are only ever in the person's chat.** They say a routine's words or a repo's name,
  and a session on a change or an issue is read by everyone who reads its repo. A turn there that
  asks (these, and §4.4's) opens the card in the person's chat with the bot instead. The card is what
  that turn asks: one that ends needing an answer opens no question beside it. No turn of the chat
  asked for it, so a Stop there leaves it open, as it leaves a routine's (`requests::withdraw`).
- **Parked asks.** A call that asks during a turn no one waits on (a routine's, a goal's, a
  teammate's message) doesn't die. Since 2026-12-20 a chat turn its person waits on parks the same
  way (§5.14, "Parked steps", which says what's common to both); this is the routine's side. The
  turn's grant parks (roll-access `Store::set_parks`, set on every turn's grant as it's minted),
  so its approval waits `PARKED_WAIT_MS` = 24 h for the
  person, not the policy's 10 minutes (an approval rule's own shorter wait still wins). Once
  approved, it runs within `PARKED_RUN_MS` = 1 h, not 10 minutes (docs/permissions.md, "Parked
  asks").
  1. The ask is a card in the person's chat with the bot: a `bot_requests` row of kind
     `approval`, `data.for = "platform"`, `data.approval = "apr_…"`. Its deadline is the
     approval's. It's in their Needs you inbox, and on their stream. roll-access tells roll code
     of each ask as it's made. The turn's end asks roll-access for every approval its grants
     still hold pending (`Platform::pending`) and makes any missing card first, so a turn that
     ends right after asking still parks.
  2. In the write that ends the turn (its report, or its run ending without one), with such a
     card open, it ends `done` with reason `parked`, and its reply is "Waiting on @ana: <what>."
     (every open card's, `; ` between them)
     The decision is made in that same write, so it can't race the card. The report goes to a
     Slack or Discord thread only when the turn itself was asked from one (its own `chat_thread`;
     never the chat's latest thread: a private report would land in a shared channel). The turn holds nothing while it waits: no run, no plan slot, no budget
     reservation (§6.6). The routine's next firing skips while the card is open ("Skipped: the
     last run waits on @ana."), and the routine's `waiting` says whom on, and what. Only its
     maker and the bot's admins see `waiting`: the card's words are the maker's.
  3. A turn that ended on a card carries on only once roll-access says its approval is
     `approved`. Under a policy that wants two people's yes, the first yes leaves it `pending`.
     Then one carry-on turn (origin `carry_on`, key `resume:<request>`; one for every card answered
     since, "Parked steps" in §5.14) is queued in the chat with
     its `bot_inbox` row: the durable wake-up, never the broadcast channel. That happens in the
     write that answers the card, or in the one that follows a decision made elsewhere (the
     approvals page, chat, the CLI). Its words are roll's: "@ana approved <what> (approval apr_…).
     Make the <tool> call again now with exactly the same arguments as before and approval apr_…,
     then finish the task and report." A flow guard's approval is bound to the call's arguments,
     so a reworded call (another comment's text) gets `approval_mismatch` and asks again. It continues
     the parked turn's conversation (same thread, same checkout, same routine), and carries its
     flow marks.
  4. A yes that came while the turn still ran, and that the turn never used (roll-access still
     says `approved`, not `used`), carries it on the same way once it ends.
  5. On a no, nothing runs: the card says it was declined, and the routine's note says "@ana
     declined what it was waiting for." Its maker and the bot's admins see what (a card's title
     is its person's, as `waiting` is): "@ana declined: <what>." A card past its deadline expires as any other does, and the carry-on
     never comes.
- **Not yet: event triggers.** A routine fires on its cron line only. Firing on roll apps'
  `deploy.failed` or an alert would need apps' events delivered to roll code durably (its
  notification outbox to a roll code target, claimed once). Until then, `service_failing` on a
  short cron (at most every 15 minutes, `MIN_GAP_S`) costs one read per firing and no model.

### 5.13 Agents a bot starts

A worker bot's turn starts agents with roll's agents feature: besides roll code's MCP server
(`roll`), it gets the daemon's orchestrator tools as a second server, `agents` (`delegate_task`,
`task_status`, `task_wait`, `task_cancel`, `task_send`, `list_tasks`). The turn's `roll` header
never reaches a child.

- **The same credential.** A child runs on the bot's provider (another is refused
  `provider_unavailable`), with the bot's isolation and the same plan, pool endpoint or key as the
  turn: nothing new is minted.
- **The same runtime mode.** A child inherits the turn's: `full_access` for a trusted turn on the
  bot's own sandbox (§7.3, "Its own sandbox"), `auto_edit` otherwise; it can only narrow it.
- **Depth 1, no roll tools.** A child is given no MCP servers at all (configuration, not isolation:
  it runs as the same OS user as the turn, so what holds the turn's credentials is their own limits,
  §5.14): it reads and edits the checkout and
  reports to the bot, and the bot comments, pushes and opens changes. It can't delegate further.
- **At most** `agents_per_turn` live at once (an owner setting, 0 to 4, default 2; 0 turns it off;
  `AGENTS_MAX`, `AGENTS_DEFAULT` in `bots/credential.rs`, the daemon's own cap `BOT_AGENTS_MAX` =
  4). A lead gets none. Each live child counts where §6.6's pacing (row 8, `PLAN_LIVE` = 2) counts
  live sessions on a plan, so a bot with agents never runs more at once on one subscription than that allows.
- **They end with the turn.** When the bot's run ends, is stopped, paused or emergency-stopped,
  the daemon stops its children (`Tasks::stop_later` from `finish_run`). A child's result never
  wakes the bot's thread: the bot waits for it in its turn (`task_wait`).
- **Shown live.** `SessionLive.agents` is `{thread, title, state}` for each child of the running
  turn, from the mirror; the agents canvas shows them under the bot's thread.
- **Kept after.** When the turn ends, the same list is written on it (`Turn.agents`, at most
  `KEPT_AGENTS` = 16; one still going then is `stopped`, since it ends with the turn), so a
  finished turn says "2 agents ran" after a reload. It's in the turn, so it's as private as the
  chat.
- **Private as the chat.** A chat's thread and its children carry their person
  (`Thread.private_to`, set by the daemon from `bot.start`'s `private_to`). The relay keeps it per
  mirrored record (`agent_entities.private_to`), and the agents API, its snapshot, records, events
  and shares give them only to that person and the operator; an org's own token, its other admins
  and every bot get nothing, and a command or share naming one is a 404. The machine is still the
  org's: anyone with a shell on it can read the provider's files on its disk.

### 5.14 roll's platform in a turn

A bot works without its person doing things by hand: it makes the project, the service and the
Redis its work needs. Beside roll code's MCP server (`roll`), a turn gets roll's platform MCP
(`platform`, `{api}/v1/mcp`, every product's tools) with a grant of its own. The code is
`crates/code-control/src/bots/platform.rs` (the turn's side), `crates/roll-access/src/turns.rs`
(the grant's) and `crates/rolld/src/platform.rs` (between them).

**The grant.** As the turn starts, after its token and the token's flow guard marks exist,
`bot.prepare` mints a roll-access grant for it (`Access::mint_turn`):

- **It's the turn's person's own** (`Grant::user` = their `usr_…`; `None` for the operator's
  turn). rolld's gate already holds a person's token within their session as it is on that
  request (docs/permissions.md, "People's sessions"): their memberships now, never cached, a project
  they aren't in a 404, a product that isn't open to members (Postgres, Redis, apps today) a 403
  that says so in words a bot can pass on ("redis isn't open to members on this roll yet … An admin
  of this roll can do this for you"). An admin's turn acts as the operator would, narrowed by the
  rules, as an admin's own token does. Nothing here is a second permission system: the rules below
  are roll-access's, decided by its one evaluator, and products never see a scope.
- **A personal bot's turn gets one only when its person asked** (the turn's principal is the bot's
  person). A grant acts within one person; a teammate's ask of someone's personal bot would need
  both, so that turn has roll code alone.
- **None for a lead planning a goal** (`planning_only`: it makes nothing), when the bot's setting
  is off, when the deployment runs none of its products, or when the person has no roll account.
- **Always a person's, never the operator's by default.** Whoever asks, never the bot's maker
  (`sessions::asker`). One helper says who a request acts as with bots, for reads and writes
  alike (`bots::acting_person`: whose chat, turn, card answer and profile it is): a person's own
  owner, and for `Caller::Admin` a signed-in admin's own owner when their session decided the
  caller (read as `Caller`'s extractor does: with a gate's grant, or no `Authorization` header;
  `mcp_flow::handing` puts it in every request's scope). So an admin with a roll code owner asks
  as that person: their own chat with any bot, their own person's rights, their own grant. The
  operator's own token, a scoped operator token (`rlt_…` with no person) and an admin with no
  owner ask as the operator (`roll`): its chat, and the operator's own token alone records `roll`
  as the turn's person (`bot_turn_people`, written only in the write that makes the new turn,
  `mcp_flow::hand`, when the caller resolved to it with no one signed in:
  `mcp_flow::operator_asks`), which acts only while it waits on the turn (never a failed check's).
  The other two record nothing and get no platform, and an admin with no owner can't answer a card.
  The row is copied in the same write to an exchange's turn, a reply's and a carry-on's
  (`mcp_flow::copy_person`); a failed check's turn is its last asker's principal, unattended, so
  never the operator's (`ways::on_check`); a steer only hands its marks
  (`mcp_flow::hand_marks`), and a routine has no row. The grant acts as that row, else as the
  turn's principal when that's a person: a person's ask, and a routine's turn (its `made_by`,
  whoever runs it now or undoes a change to it; a routine a bot's turn makes is for that turn's
  person, never the operator's). It's re-checked on every request (an admin demoted is decided as
  a member from then on). **Never wider than what asked it:** the write that makes a turn also
  records the grant it was asked with (`bot_turn_within`, `mcp_flow::hand`): a person's token or
  connection (`rlt_`, `rlo_`: any grant but a session), or `code` for their roll code token (`rlc_`).
  It's copied as the person row is (an exchange's, a reply's and a carry-on's turn), to a failed
  check's turn from its last asker's, and to a routine from what made or last edited it (its
  maker's token, or the turn of theirs that made it). The turn's grant is minted within that grant
  (`TurnGrant::within`, roll-access's `asked_within`: weighed on every request, so a revoked token
  ends its turns' reach at once); `code` gets no platform; a session's or the operator's ask, none
  of either. Words steer a running turn only when they record the same person and the same grant
  (`sessions::steer_on`, a mention's steer): in the operator's chat, its own token's turn and a
  scoped token's stay apart, and a narrow token's words never steer a turn asked in person. A
  platform card is decided only by its person (`requests::may_answer`; any admin only for the
  operator's). A failed check's turn starts with outside text (its check output may be another
  writer's push): every change it'd make asks.
- **A workload grant**: out of the token list, the checkup and the tokens' caps (a turn's grant
  isn't a token anyone keeps), it makes no token, exchanges none, asks for no access of its own and
  can't be changed except narrowed by roll code (`Store::narrow_turn`, only ever within what it
  had). Its name says whose it is (`bot @rev · btn_…`) and `created_by` names the bot (`bot:<id>`),
  so the audit log shows every request it made, as any token's.
- **roll's MCP server's only.** Its secret has the MCP audience (`store::AUDIENCE_MCP`, RFC 8707):
  on the API directly it's a 401 `invalid_token`. Whatever reads it off the provider's config (the
  bot's own shell can) can't step around the server's guards, the flow guard first.
- **It lives as the turn's token does**: until the turn's longest end plus the grace, and it's
  retired when the turn ends or stops (`platform::end` from `end_turn`): its secret goes at once,
  so the bearer is a 401 on its next use. While a card of it still waits on its person, the grant
  row stays, unusable, until the last such approval ends; with none it's revoked. Every other way a
  turn ends (a stop, a session closed after its failures, a sender's stop reaching its exchanges, a
  deleted bot, a retirement roll-access couldn't do then) is caught by `platform::sweep`: it
  retires every live grant whose turn has ended, after every session push and with roll code's
  minute sweep, and a grant is marked retired only once roll-access did it.
- **A dispatch tried again keeps the try before's grant.** A try that timed out may have reached
  the home, whose provider then holds that grant; it stays live until the turn ends, and the next
  try mints its own. (Reusing one grant across tries would mean keeping its secret in roll code's
  database; at most a few grants with the same rules and the same end is the cheaper risk.)
- **It never reaches a child agent through roll** (§5.13): the daemon gives a bot's children no
  MCP server at all, and `bot.start`'s `more_mcp` is the turn's alone. That's configuration, not
  isolation: a child runs as the same OS user and could read the provider's config. What holds it
  is the grant itself (MCP only, within the person, ended with the turn).

**Its rules** (`platform::rules`), per product the bot's setting reaches, in its projects:

| Action | Default | Why |
| --- | --- | --- |
| `read`, `scan` | allow | Looking is how it works out what to make. |
| `write` (making, changing) | allow | The user's ask: "spin up Redis or whatever they need", without them. A product makes a change to a protected environment ask on its own (roll secrets' change requests; roll apps' production deploys are `deploy`). |
| `deploy` | allow where the product says the environment isn't protected (`unprotected`, never `production`), else ask | Shipping a preview or staging all day shouldn't ask; production is the person's yes. Only apps and previews deploy. |
| `delete` | ask | The hardest to undo. |
| `admin` | ask | Rotating credentials, policies: rare, and the person's call. |
| `reveal` | ask while the turn holds no outside text; none after | Linking a database to a service hands its password to the service's code (`apps_link`, "lend redis rds_1 to service svc_x (value not shown)"): the person says yes, the bot never sees the value. A turn that read outside text gets no `reveal` at all: it can't hand out a credential, asked or not. |

A turn's grant holds no rule for roll code. A repo it lends (a service built from it, a plan or an
import of it, even behind a route any grant may call) is roll code's answer for that bot on every
request (roll-access's `Resolvers::turn_reach`, `Code::turn_reads_repo`: its access now, within its
person and asker, an org's `personal_bots`), never a list kept on the grant; and the token that
asked the turn must reach the repo too (2026-12-20: "this token can't read code ada/shop" refused
every service a bot made from its own repo); an approved request is decided again the same way. A
new project in an org is in that org's space: from a turn in any other, the person's card. Whether
the bot may work in a space at all (an org's `personal_bots`, an owner's `personal_work`) is decided
at the gate at every crossing (`Resolvers::turn_space`, `Code::turn_may_work_in`), whoever approved
it and wherever; a failure to look holds the request. `apps_plan` and `apps_import` answer what the
code's authors wrote (outside text), and one naming a Git URL is data going out (its catalogue row's
`fetches`). A turn's grant never gets a URL
elicitation for an approval, whatever its CLI declares (roll-mcp): it gets `approval_pending`, and
its person answers the card in the chat. In an org's repo, a person's masked bot pushes to
`bot/<its id>/…`, never a branch with its handle.

**A credential never reaches the bot.** Whatever its grant may reveal, every answer a turn's grant
gets has its credential fields (the catalogue's per row: a Postgres project's `connection_uri`,
`app_connection_uri` and `password`, a Redis database's `redis_url`, `rest_token` and `password`,
and the rest) replaced whole with `"<held by roll: use apps_link>"` (`redact::HELD`), at the gate,
where answers already pass the catalogue (`evaluate.rs`, `redact::held`); no product does it on its
own. A turn's answers are kept in its work log and the mirror, so a value it saw would be kept
too. `reveal` stays what lets a link lend a credential to a service in process: the service gets
`REDIS_URL`, the bot gets the marker.
| making an org (`POST /v1/orgs`) | ask, whatever the rules say (`turns::ASKS`) | A new owner and new billing: a person's own act. |

**Once the turn holds outside text** (its prompt did, or either credential read some since: an
outsider's issue, an upstream's answer, a customer's rows), only `read` and `scan` stay allowed:
`write`, `deploy`, `delete` and `admin` ask, and `reveal` is refused (`platform::rules` with
`trusted` false, set by `narrow_turn`, never widened again for the turn). An outsider's issue that
says "point staging at this image and deploy it" gets a card, not a deploy. The evaluator also
holds every change of a turn's grant while its `untrusted` mark is live, whatever the policy's
`flow_guard_acts` (`turns::FLOW_ACTS`: write, deploy, admin, delete), so the hold doesn't wait on
the narrowing's write.

**A routine's own deploy still goes through** (decided 2026-12-18). A routine that reads its
service's logs (customer data: the turn holds outside text from then on) and then deploys that
service's landed code to staging mustn't turn back into an ask. A routine's standing approvals
(§5.12) aren't rules: they're the grant's own, so the narrowing (which rewrites rules) never takes
them away. A standing `deploy` approval for a service and environment answers both holds on
exactly that deploy (the narrowed rule's `ask`, and `FLOW_ACTS`' hold on acting after outside
text), and the flow guard's own-deploy rule decides the rest: not production, a body of only
`no_traffic`/`no_cache`/`closed`, an environment that follows its repo's default branch, whose
head roll landed, no preview, and every private source the turn read that same service's. Data
going out is never answered by one, and everything else a turn holding outside text does still
asks. Nor does it answer what the admin's policy asks (`agents_ask`, an approval rule's approvers,
`flow_guard: refuse`), what the grant the routine was made with asks or refuses on its own, a
change in another space, or an admin's override (`X-Roll-Override`, past a freeze: never a
service's own deploy, and a freeze that's on makes no deploy one). It answers only a plain `write`,
and it's given only for a deploy its maker may make without asking.

**Unattended writes don't ask by default** (decided 2026-12-18). A trusted unattended turn's
creates and changes stay `allow`, as an attended one's: the user asked for bots that work without
them, and the narrowing after outside text is what stops an injection.

Products are `DEFAULT_PRODUCTS` (apps, nosql, observability, postgres, previews, queues, redis,
search, secrets, storage, streams, tasks, workspace) as far as the deployment runs them. Never
`code` and `agents` (they're the `roll` server's, under their own policy), `access` (a bot would
make tokens and decide approvals), `mcp` (the gateway's upstreams hold people's own sign-ins) or
`packages` (the registry decides its own callers). The one exception is the person's own
connections, below.

**The person's own connections** (their Linear, their Notion: docs/mcp.md, "A person's own
connections"; decided 2026-12-20). A personal bot's turn acting as its own person (`acting_person`,
the grant's user) gets a rule for the gateway's upstreams they're connected to now (their own, and
the deployment's that take a person's sign-in; never a project's): `read` and `write` allowed,
`delete` asked, and `write` asked too once the turn holds outside text (`platform::rules`,
`bot_platform_grants.connections`). None for a turn whose prompt held outside text, an org's bot, or
the bot asked by anyone else; in an org's space their own bot still works as them, with their
connections. The gateway asks roll code on every call whether the turn's bot is its person's own
(`Code::personal_bot_of`, never cached), so a rule alone never carries anyone's sign-in to another
bot. The prompt names them (`linear__…` on the `platform` server), never a token. Projects are every project the person reaches,
and new ones (`"*"`), unless the setting names some: then only those, and no new project.
A routine's turn gets its routine's standing approvals (§5.12, `unattended::standing_for_turn`,
checked again as the grant is made, still within the person) on the grant itself
(`Platform::set_standing`), never as rules, so the narrowing after outside text leaves them be.
Every turn's grant parks (`Store::set_parks`, docs/permissions.md "Parked asks"; "Parked steps"
below).

**Its space** (§4.5, `bots::place`). A turn works in one space, its person's own or an org's, and
its grant is held to it: it records the space's workspace namespace (a person's `usr_…`, an org's
`org_…`; `grants.space`), and the evaluator turns a change (anything but `read` and `scan`) that
lands outside it into an ask (`Access::turn_crossing`): a resource none of whose projects is the
space's, a create in another space's project, or a new project (which is its person's own) from a
turn in an org's space. Its approval's summary starts `other space (<namespace>): `, and roll code
shows it as the placement card (`@rev wants to … in your own space`, options `space:<owner>` and
`decline`), not a card of its own kind; the answer decides the approval as the person, and the org's
rules are asked again first (`place::may_work_in`: a member's own bot in an org's space only while
the org's `personal_bots` is on, an org's bot in a person's own space only while its
`personal_work` is, 403 `personal_bots_off` / `personal_work_off` otherwise). A turn whose space
the bot may not work in at all gets no platform. An org bot's chat with no place yet holds an empty
namespace: everything it'd change asks where first. Reading isn't held by the space (the person's
rights and the rules decide it). The operator's own turn has no space.

**Where new things go.** The platform server's `X-Roll-Project` header is the turn's home project
(`Platform::home_project`: a workspace project that holds the turn's repo and its person reaches;
the setting's first project when it names some and that isn't one), only when it's in the turn's
space. roll's MCP server takes a
connection's `X-Roll-Project` as the `workspace_project` of a tool that makes something when the
call names none (docs/mcp.md, "Finding a resource"), so what the bot makes lands on that canvas.
Personal vs org placement (feat/bots-personal-space) changes only `home_project`.

**The flow guard carries over** (docs/mcp.md, "Flow guard"). The turn's two credentials hold one
set of marks:

- The grant starts with the token's marks (`mcp_flow::start_turn` set them: the turn's prompt,
  what started or messaged it, the turns it goes on from).
- A mark either side sets is set on the other: roll code's guard marking the token marks the grant
  (`Guard::mark` → `platform::token_marked`); roll-access marking the grant (roll-mcp's
  `mark_flow`) tells roll code (`GrantEvents::marked` → `Code::platform_marked`), which marks the
  token; marks handed to a running turn's token (a steer) reach the grant after their write
  (`platform::handed`, `flush_marks`).
- roll code's guard also reads the grant's live marks when a call starts, so neither side waits on
  the other's write.
- A turn whose grant or token reads outside text has every change asked and no `reveal` at once
  (`narrow_turn`).
- Marks handed to a running turn's token (a steer by a marked token) reach its grant as soon as
  that request's write is in (`mcp_flow::handing` flushes after it). One race is inherent: a roll
  code read and a platform call the bot makes at the same moment are each checked against the marks
  as they were when the call started; the next call sees both.

That's the smallest bridge that keeps both guards' own state: roll-access keeps grants' marks on
the grant's row, roll code keeps tokens' marks in control.db, and neither reads the other's
database. Each write is idempotent (a mark only moves later), so a mark written twice changes
nothing.

**An `ask` is a card.** roll-access's `ask` is unchanged: the request waits up to its wait, then
answers `approval_pending` with the approval. The card shows what the call is bound to: its summary,
its method and path (which branch or topic it is, where the summary has only the route), why a guard
asked and what else its yes lets through (when one did), and the request's body as an approval leaves roll
(`roll_access::outward`, as a chat card's: secrets redacted, and a field that can hold a value only
as its length), fenced as the bot's words. `data.outside` (`BotRequest.platform.outside`) says
the turn holds outside text (the approval's `flow`, a narrowed grant, or its live `untrusted`
mark), so the card can say a stranger's words may be behind the ask. It names what the call makes or
changes, from what the gate resolved (`roll_access::turns::named`): `creates` (the route's catalogue
row makes something), `name` (the body's `name`, never a field the row hides or that names a
secret, nor a name holding one of roll's secrets; at most 64 characters), `project` (by name) and
`environment`, so the dashboard reads "Create a Redis database cache in project Shop · production". `call` is the call
itself: what it does in its tool's words (`does`, only when the tool calls the very route the approval
is for), its path, what it sends, everything one yes covers and why a guard asks. The dashboard's card
shows all of it, a row a field, saying where roll hid a value or cut one. A card that shows less than
the call does (`partial`, `roll_access::partial`'s answer, as a chat card's; or over 4,096 characters
sent) offers `decline` alone and leads to the approvals page, and a yes to one is refused there and
then (409 `see_it_in_roll`, read off the approval as it's answered). roll-access tells roll code of every new approval
(`GrantEvents::asked`, beside the mail and the chat post); the one whose grant is a turn's opens a
request in the turn's session (`bot_requests`, kind `approval`, `data.for = "platform"`,
`data.approval = "apr_…"`, for the turn's person, its deadline the approval's own, `decline` on
it). The card's options are `approve` (a whole one's) and `decline`. The person's answer, in their signed-in session
only (§4.2), decides the approval in roll-access as them (`Access::decide`: two-person rules and a
fresh second factor hold as on the approvals page, whose refusals the answer returns). A signed-in
admin answering decides as themselves (their `usr_…`), never as the operator, so the audit log and
two-person rules see who it was. So:

- Approved while the call still waits, it runs at once, as the grant within the person.
- Approved after, the bot sends it again with `approval` and it runs once.
- When the turn ended first (it parked the step and went on, "Parked steps" below), the session's next
  turn of the same person takes over the approvals still waiting or just approved of that person's
  earlier grants in the session (`Store::rebind_turn`, which refuses another person's grant whatever
  it's asked), so the call sent again in that turn runs. The routines thread's parked asks queue
  that turn.
- Declined, nothing changes, and the call answers `denied`.
- Decided anywhere else (the approvals page, chat, `roll mcp approve`), the card follows at once
  (`GrantEvents::decided` → `Code::platform_decided`), answered as that person decided.

No turn starts from the card itself while its turn runs. Cards and receipts are the session's records: they reach the
dashboard live on the owner's agents stream (`bot_session` and `bot_request`, newest `seq` wins),
never on the lossy broadcast channel. What a resource does after it's made (placed on its canvas,
creating → ready) is the workspace's and its product's, on their own live paths.

**Parked steps** (the user's request, 2026-12-20: bots finish jobs without them;
`bots/parked.rs`). A step that needs the person's yes never stops the rest of the turn: a call on
the platform that asks (a crossing between spaces too), and a change to bots that waits for them
(§4.4). The person's yes is still what makes it happen; only the waiting moves.

1. **The bot parks it and goes on.** The asking call answers `approval_pending` at once (a turn's
   grant parks, and a parking grant's call isn't held: docs/permissions.md, "Parked asks"). The
   prompt's "Steps that wait on a yes" says to go on with every step that doesn't depend on it,
   and, when nothing else is left and the person is waiting in the chat, to check each card once
   with `access_wait_approval`, so they can still answer inline while they watch. A yes then is sent
   again with its `approval` in the same turn.
2. **One report.** The turn ends with one message: what it did, what waits on the yes (each card by
   what it asks, linked by its approval's `url`), and what it'll do once they answer. In the write
   that ends it, every card of it still open (`data.for` `platform`, `manage` or `place`) is marked
   `parked` and the turn ends `done`, reason `parked`, "Waiting on @ana: <what>; <what>." The cards
   are the existing cards, still open in the chat and in Needs you; under the report, the chat
   links each ("Waits on your yes: …"). An attended turn parks only in a chat: on a change or an
   issue, the person's next mention goes on, as before.
3. **A yes wakes it.** Whenever one of an ended turn's cards resolves, every card of it answered
   since is weighed again (`parked::carry_on`), and one follow-up (`resume:<first card>`, origin
   `carry_on`) takes all that are ready: a platform ask roll-access calls `approved` (read again
   then), and a change to bots roll made, or couldn't. Each card it takes says so
   (`data.resumed`), so none is carried twice and none is stranded behind another still open. It's
   queued in the chat with its `bot_inbox` row: in the write that answers a platform card, or in
   the one that follows a decision made elsewhere; for a change to bots, in **the change's own
   write** (`parked::ride_along` in each route's write: deleting, access, leading, a routine's),
   with the card's outcome (`data.change`); for a placement card (§4.5: a repo it makes in the other
   space), right after roll made it as the person on their yes, the line naming what was made ("…,
   and roll made the repo acme/site as them") or why it couldn't be. A change that can't be made (its bot or routine gone:
   409 `gone`; the person's rights changed) says why on the card and in the follow-up ("…, but it
   didn't happen: …"), and to the person. Its words are roll's, a line per card: the platform call
   again with its approval, or "roll made that change as them", then "Then finish what depended on
   it and report." Its prompt says why it runs ("a step parked on a person's yes, and the yes
   came"). It reports once more. A no runs nothing; a card past its deadline expires.
4. **No one waits on the follow-up.** It's unattended for every rule a waiting person decides: it
   changes no bots (§4.4) and takes no goal. It's paid as the turn it follows was
   (`bot_turns.pays_attended`: the credential, caps and pacing of a person's ask, §3.4, §6.6, §7.5),
   for the same asker (their plan, their gateway limits), in the same exchange root (one ask's
   limits, §5.10, never a fresh count), and it reports to a Slack or Discord thread only when the
   turn it follows itself did.
5. **What it read holds.** A turn that reads outside text keeps that for good on the turn
   (`bot_turns.untrusted`, set when its token is marked or its grant narrows), not only while the
   flow guard's hour-long marks live. A follow-up starts from it: untrusted rules (every change
   asks), no `reveal`, none of the person's own connections, however long the yes took.
6. **A stopped turn's cards are gone.** Stopping a turn withdraws its cards. A withdrawn or expired
   card is no one's to decide: an answer is 409, a decision made elsewhere changes nothing, and no
   follow-up comes for a stopped turn.
7. **Nothing else moves.** What asks today still asks; standing approvals cover what they did
   (§5.12); grants are looked up on every request; the follow-up acts within the person's rights
   then.

**Receipts.** A create route a turn's grant called that answers its new resource's id is a receipt
on the turn (`GrantEvents::created` → `Code::platform_created`): `Turn.actions` row
`resource.created`, `target` `<product>:<id>`, "Made redis rds_1 in Shop", and `link` to its card
on the project's canvas (`/dashboard/projects/{project}?resource={kind}:{id}`). Undo is offered
only while it's safe (`platform::undoable`): within 24 hours of the create, where the product has a
delete route for it (the create's path plus the id, which the catalogue calls a `delete`), and while
nothing uses it (no service links it by its id or name, a project holds nothing on its canvas;
`Platform::in_use`, in use when it can't be told, a product roll can't ask about included). Products delete what's linked without asking, so
roll asks first. Undo is then the person's own delete as them (`Code::as_person`): their rights
decide, and a gone one is undone. The dashboard asks before it sends.

**The bot knows.** The prompt gets one block when the turn has the platform (`platform::prompt_block`,
the same words for the same setting and project): the products this roll runs (anything else
"isn't on here"), the projects it may touch, where new things go, what asks and how a card is
reported (pending, never a second yes), that a refusal is final for the turn, and roll's playbooks
by name (ship a service, debug a failing service, review a preview).

**The setting** (`bot_platform`; §8.1's `PATCH …/bots/{handle}` `platform`, `Bot.platform`):
`{enabled, products, projects}`, an admin's or the person's (a bot's own turn can't change it:
`not_yours_to_change`). On by default, because the experience the user asked for is a bot that
needs nothing set up.

**An older home** (`bots/home_update.rs`; found 2026-12-19: @rollie's sandbox ran the 12-12 image's
`roll`, took `bot.start`, dropped `more_mcp` and told its person the platform "didn't load"). A
daemon names what it does in its hello's `features` (agent-proto `feature`: `bot.more_mcp`,
`bot.runtime_mode`, `bot.lower`, `thread.agent_ceiling`, `bot.no_project_config`; docs/code/agents.md,
"Features"), and an older one silently drops a field it doesn't know. So before `bot.start` the turn
checks what it would use (the platform server; its own sandbox's `full_access`; the threads it may
start) against the home's last hello, and never sends it to a home that
didn't name it:

- **Its own sandbox** (`bots::own_sandbox`) moves to the server's current sandbox image
  (`sandbox::api::update_image`, the same move as **Update**, in `bot_audit` as `sandbox.updated`
  by `roll`) when nothing runs on it, or once its threads are done and it hosts no pool turn:
  never under work. A terminal open on it, or in a sleeping one's saved memory, isn't cut off: the
  update waits until it's closed, and turns run without the feature and say so until then.
  An asleep sandbox is woken as a command wakes it (`sandbox/wake.rs`): it boots
  the new image only then and never says hello on its own (found 2026-12-20: @rollie's asleep
  sandbox waited the whole 10 minutes, then said hello 3 s after its turn's command woke it). The
  turn is held meanwhile (`home_updating`): "Updating @rollie's sandbox to roll's current version.
  The turn starts once it's back.", and starts once the new daemon's hello names the feature.
- **While it sleeps**, its own sandbox also moves once its daemon doesn't name `bot.no_memory` or
  `bot.sealed`, without a turn and without being woken (docs/code/agents.md, "A gateway's sandbox
  updates itself"). Only an unattended turn waits for `bot.sealed`: without it, it would stop at its
  first command.
- **What a move loses.** Its home stays. The new image boots from nothing, so programs left running
  and files outside the home (`/tmp`) go, which an ordinary wake keeps. The next turn of each
  conversation is told so ("Your sandbox was updated"), and its chat says it in one line. So it is
  after a person's **Update** of a bot's own sandbox (`sandbox.updated` by that person).
- **A person's machine** (or another sandbox) is theirs: the turn runs without the feature, and its
  prompt says the one line to pass on ("…runs an older roll without roll's platform tools: once a
  newer roll is out, run its install line there again, then restart the agent: …"), with no
  platform block.
- **No newer image to move to** (the server's `ROLL_MACHINES_IMAGE` is that old too), or a move
  that doesn't come back within 10 minutes: it runs without, says so the same way, and roll logs
  a warning for the operator.

---

## 6. Credentials: modes, the pool, pacing, rules

### 6.1 The five modes

| Mode | `credential` | What runs | Where | For |
| --- | --- | --- | --- | --- |
| The owner's own plan | `owner_plan` | the unmodified `claude`/`codex` CLI, signed in as the bot's person | the bot's home: their machine, or their private sandbox | personal bots |
| The org's pool | `pool` | the same CLIs, pointed at the org's CLIProxyAPI with a client key | the pool's host (§6.3) | org bots, by default when the org has a pool |
| Each asker's own plan | `asker_plan` | the same CLIs, signed in as the asker | the asker's own home (`bot_member_homes`) | org bots whose org chose it; personal bots' teammates |
| A key or another endpoint | `endpoint` | the same CLIs with an endpoint profile: an API key, plan-included API credits | the bot's home | anyone; the usual choice for unattended work without a pool or a gateway |
| The owner's model gateway | `gateway` | the same CLIs, pointed at the owner's gateway (docs/code/gateway.md) with the bot's own client key | the bot's home | any owner that runs a gateway: `auto` after the pool |

Endpoints are as they are today: sealed to the daemon, opened only there, and given to the
provider processes that use them (docs/code/agents.md, "Endpoints"; AGENTS.md).

**On the model gateway** (`code-control/src/bots/gateway.rs`; the owner's own, or the one a person
who runs the org uses in it, gateway.md "In an organization"). The owner's gateway is the bot's
owner's: a person's bot runs on that person's, an org's on the org's. Once the home is known,
`bot.prepare` reads the gateway now (`gateway::dispatch`):
- **An account for the bot's provider.** The host's last `hello` must show an account of it
  (not signed out, not paused) or an upstream with a key that serves it (Claude: Anthropic,
  Bedrock, Vertex or a compatible one; Codex: OpenAI, Azure or a compatible one). With none the
  turn holds (`gateway_no_account`, "Connect Claude to the model gateway: …"). The dashboard's
  blocker says "Connect Claude to the gateway" and opens the gateway's Accounts.
- **Its address from the home.** On the gateway's own computer it's loopback. A home that's a
  member uses the URL it already reaches the gateway by. Otherwise it's one of the plan's URLs,
  or, where neither reaches (a sandbox), a port the home forwards over the relay
  (`forward.listen`, target `gateway`, no endpoint). The relay lets those streams through for a
  home holding a bot's key (`bot_gateway_clients`). This works whether or not the home is itself
  on the gateway.
- **Whose limits.** A turn a person asked who doesn't manage the bot's owner (an org's member)
  runs under the members' limits (`member_limits`, docs/code/gateway.md "Members' limits"), in
  that person's day. Before anything is issued (§6.6, 12c), a bot model outside the members'
  models is refused (`gateway_model`), and so is a day whose tokens they've used, counting their
  own keys and the bots' keys for their turns as the host counts them (`gateway_limit`). The
  gateway holds to both on every request as well. The owner's turns, its admins' turns and work
  no one waits for run under the bot's own key and are bounded by the bot's budget.
- **The bot's keys.** There's one client per bot, home and person whose limits it runs under
  (`bot_gateway_clients`: `person` is `''` for the bot's own). Each is named `@<handle>` (or
  `@<handle> for @<person>`) and made by the bot (`created_by` is its id, so the gateway popup's
  usage shows the bot, with its face). The host mints it with `gateway.client.issue` for no
  machine (a machine's own key on the gateway is never replaced) and seals it straight to the home
  as an endpoint key (`roll-endpoint:roll-gateway`).
  - **Their limits.** A member's key has the members' limits, its daily budget theirs:
    `KeyLimits.person` puts its tokens in their day, with their own keys, while its usage stays
    the bot's. The bot's own key has the members' models on an org's gateway, and, when the bot
    has a monthly budget, daily tokens of `monthly_usd × 10,000,000` (what the month buys at the
    cheapest listed token), counted across every key the bot made. Members' limits and the bot's
    budget change them on the host as they change (`gateway::sync_limits`, with the members' keys
    and at the host's next `hello`), and a turn reusing a key sets them first.
  - `bot.start {gateway: {base_url, client, sealed}}` carries the box once.
  - The home keeps it in `agent.db` (`bot_gateway_keys`, at most 64), and later turns name the
    client alone. `bot.start` answers `bot_started {id, dropped}`, naming the keys it stopped
    keeping to make room, and the relay revokes those.
  - A home that doesn't have it, or can't open it (its seal key changed), answers `key_gone`: the
    relay revokes it and the next try issues another. A key sealed to a seal key the home no
    longer has is replaced before it's sent.
  - The relay keeps the client's id, the seal key it went to, and the key's hash beside the
    gateway's other keys.
- **Ending them.** A key that stops being used is revoked like a person's: forgotten and marked
  (`agent_gateway_keys.revoked_at`, `revoke_pending`) in the same write, sent to the gateway's
  computer now, or with its next `hello` when it's away. That's deleting the bot; changing its
  credential or home; its e-stop or the owner's; pausing it; a member who asked it leaving the
  org (their keys); `key_gone`; and a key the home dropped.
- **Money.** A gateway turn reserves its estimate like a key's, before anything is issued for it
  (§7.4). The bot's month is the more of roll's turns and what the gateway counts for every key
  the bot made (its agents' requests too). A turn's cost is recorded as the CLI reports it.
- **The agents.** The turn's provider, and every agent it starts (§5.13, "Agents a bot
  starts"), run with the gateway as their endpoint and the bot's key, in place of the home's
  own endpoints and logins. They have no MCP server of their own. No provider login and no key
  in the clear goes anywhere but the home's daemon.

### 6.2 Which home a turn runs on

| Mode | Home | If it isn't available |
| --- | --- | --- |
| `owner_plan` | `bots.home` | A sandbox is woken (existing sleep and wake). A machine that's offline holds the turn (`home_offline`): "Waiting for @ana's Mac to come online." |
| `pool` | the pool's host, through a sandbox of the org (§6.3) | held (`pool_unreachable`): "The org's pool isn't reachable. An admin can check it in Settings → Bots → Pool." |
| `asker_plan` | the asker's `bot_member_homes.home` | none set up: refused with setup offered (§6.4); offline: held (`home_offline`) |
| `endpoint` | `bots.home` | as `owner_plan` |
| `gateway` | `bots.home` | as `owner_plan`; the gateway's computer offline or its gateway failed holds `gateway_unreachable` |

A session follows its turns from home to home. When turn N+1 runs on a different home from
turn N (a different asker, or a fallback):

1. At the end of every turn that changed files, the bot pushed its branch. `bot.report`
   refuses to call a turn done until the push is in.
2. The new turn starts a new thread on the new home, fetches the branch, and gets the
   session's portable summary: the existing handoff summary (docs/code/agents.md, "handoffs")
   plus the tracking comment's text.
3. The turn's principal is the person whose message started it. Bo's follow-up to Ana's session
   runs on Bo's plan and within Bo's rights. The tracking comment shows each turn with its own
   chip.

### 6.3 The org's pool

The owner has decided that an org can gather its members' subscriptions and run its bots on
them. The design makes that easy. It adds no gates, and it keeps three things absolute:
- the control plane never holds a provider credential,
- nothing is shared across owners (but a person's own model gateway with the orgs they run: keys,
  never a sign-in; gateway.md, "In an organization"),
- a key is sealed end to end.

**What it is.** One CLIProxyAPI instance per org (MIT; Appendix B), running on the org's own
host. It holds the members' sign-ins on that host's disk and answers the CLIs' requests,
choosing an account per request. Bots reach it as an endpoint of the existing `cliproxy` kind
(`crates/agent-proto/src/endpoint.rs:55`), with a client key the proxy issues.

**Where it runs.**
- The default is a dedicated private sandbox, "the org's pool sandbox".
- The other choice is a machine the org names.

I recommend the sandbox as the default:
- **Sign-ins never share a filesystem with an agent.** Providers and terminals in a sandbox run
  as the daemon's user, so "a sandbox is one trust domain" (docs/code/agents.md:1522-1523). A
  proxy in a bot's sandbox would put every member's sign-in where a prompt-injected agent can
  read it. In its own sandbox no agent runs at all.
- **It's reachable when it's needed.** A member's laptop sleeps. A sandbox wakes on demand.
- **No member's machine ends up holding the others' sign-ins.**

The pool sandbox runs `roll agent up` like every sandbox, so the relay reaches it with
forwarded commands. It runs the proxy as a third user (`pool`), with its sign-in directory
mode 0700. Its port is reachable only from the org's own sandboxes, on a network private to
the org (**new** for sandbox backends). It sleeps after 30 minutes without a pool turn and
wakes on the next one. A sign-in whose token expired during sleep is refreshed by the proxy on
wake (Appendix B, `renewal_state`).

As built (§8.6, "The pool"): roll's sandbox image carries a pinned CLIProxyAPI release, and a
sandbox hosts the pool once its daemon says it can run it. The org's private network for
sandboxes isn't built (roll's machines give sandboxes none); the org's other machines reach a
sandbox's pool through the relay instead, below.

**From the org's other machines: the relay-forwarded port** (slice 9b). A sandbox listens only on
itself, so the relay carries the bytes. Every daemon already holds one WebSocket to the relay;
a forwarded stream rides it.

- **The member's end.** `forward.listen {forward: "roll-pool", target: "pool", endpoint}` (a relay
  command; the commands route refuses it, 403) has the daemon listen on `127.0.0.1`, on a port it
  picks, and answers `forward {port}`. It keeps the forward in `agent.db` and listens on the same
  port after a restart (another port when that one's taken, rewriting the named endpoint's base
  URL to match). Each connection it accepts becomes a stream on its link; while the link is down
  it's closed at once. `forward.close` stops listening.
- **The wire.** Streams are binary WebSocket frames, beside the JSON ones: a kind byte, a 4-byte
  stream id, a payload (`agent_proto::tunnel`). `open {target: "pool"}` (from the member: the
  only target there is; it names no host and no port), `opened`, `data` (at most 16 KiB),
  `window` (credit, 4 bytes), `end` (this direction is done) and `close {reason}`. Each side
  starts with 256 KiB of credit per stream and sends data only within it, and gives credit back
  as it writes to its socket: nothing waits in memory past the window, on either daemon or the
  relay.
- **The relay** splices the two links' streams and reads nothing but the frame's header: it
  never parses, keeps or logs a payload (prompts, answers and the pool client key go through it).
  An `open` is checked, every time, against what's stored now: the opener's owner has a pool that
  isn't being removed; its host is another machine of the same owner (a stream joins two links of
  one owner, which one cluster node holds: docs/code/cluster.md); and the opener holds a client
  key of the pool (a machine joined below, or a bot home the pool gave one to). Anything else is a
  `close` with the reason. An asleep sandbox host is woken (`machine_command`'s wake) and the
  stream waits for its link (2 minutes); a host that's away is a `close`. Data past a stream's
  window, a frame over 16 KiB, more than 32 streams from one machine or 128 to one host closes
  that stream. Traffic keeps the host awake. When either link drops, every stream on it closes on
  the other side; leaving the pool, a client key revoked, or the pool removed closes the
  machine's.
- **The host's end** never dials an address it was sent: an `open` goes to the pool's front, a
  small HTTP server of the daemon's on loopback that passes requests to the proxy and answers
  403 to the proxy's management and control-panel paths (`/v0/management`, `/management`),
  so a forwarded connection can't reach what only `pool.*` commands may. No pool running here:
  `close`.

**Machines on the pool** (`pool_for = bots_and_members`, which only an admin sets). A machine of
the org joins (`POST …/bots/pool/machines {machine, providers?}`; who may set endpoints on the
org's machines may, its admins), modelled on the gateway's join (docs/code/gateway.md):
1. `forward.listen` on the machine: its port.
2. `pool.client {client: "machine:<id>", seal_key, endpoint: "roll-pool"}` on the host (woken when
   asleep): a client key of its own, sealed by the host straight to the machine, as an endpoint's
   key (`roll-endpoint:roll-pool`). The relay passes the box on and never stores it.
3. `endpoint.set` on the machine: `roll-pool`, kind `cliproxy`, base URL
   `http://127.0.0.1:<port>`, the providers it has that the pool serves (Claude Code, Codex).
A step that fails takes the earlier ones back (the key revoked, the forward closed) and is kept
as the machine's `error`. Leaving (`DELETE …/bots/pool/machines/{machine}`) removes the endpoint
and the forward (best effort: the machine may be gone) and revokes the key on the host (that has
to work). Turning `pool_for` back to `bots` is refused while machines are on it; removing the pool
takes every machine off first. A machine of another owner (a member's own laptop under their
own name) can't join: a stream only joins two links of one owner. Everywhere a machine uses the
pool, the dashboard says its requests go out through the pool's accounts on the host
(`PoolNotice`).

**Bots on other homes** get the same forward: a pool turn on a home that isn't the host sends
`forward.listen` (no endpoint) to the home and gives the session the forward's address with the
turn's key, so a sandbox host no longer holds them `pool_unreachable`.

**Tables.**

```sql
CREATE TABLE bot_pools (
  owner_id      TEXT PRIMARY KEY,            -- orgs only
  state         TEXT NOT NULL,               -- creating | ready | unreachable | removing
  host          TEXT NOT NULL,               -- {"kind":"sandbox","id":…} | {"kind":"machine","id":…}
  base_url      TEXT NOT NULL,               -- as bot homes reach it
  proxy_version TEXT NOT NULL,               -- the pinned CLIProxyAPI release
  pool_for      TEXT NOT NULL DEFAULT 'bots',        -- bots | bots_and_members
  join_policy   TEXT NOT NULL DEFAULT 'own_choice',  -- own_choice | org_accounts
  strategy      TEXT NOT NULL DEFAULT 'round_robin', -- round_robin | fill_first | weighted
  when_limited  TEXT NOT NULL DEFAULT 'hold',        -- hold | fallback
  fallback_endpoint TEXT,
  max_live      INTEGER,                     -- NULL = 2 per account in good standing
  monthly_usd   REAL,                        -- cap on fallback-key spend
  created_by    TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
);

-- An account in the pool. Only what the proxy reports as non-secret. Never a token.
CREATE TABLE pool_accounts (
  id          TEXT PRIMARY KEY,              -- pac_<ulid>
  owner_id    TEXT NOT NULL,
  member      TEXT,                          -- whose account; NULL = the org's own (org_accounts)
  added_by    TEXT NOT NULL,
  provider    TEXT NOT NULL,                 -- claude | codex | antigravity | …
  label       TEXT NOT NULL,                 -- the member's own name for it: "Ana's Max"
  proxy_name  TEXT NOT NULL,                 -- the proxy's credential id
  enabled     INTEGER NOT NULL DEFAULT 1,    -- the member's own switch
  priority    INTEGER NOT NULL DEFAULT 0,
  weight      INTEGER NOT NULL DEFAULT 1,
  cap_percent INTEGER NOT NULL DEFAULT 50,
  health      TEXT NOT NULL DEFAULT '{}',    -- §6.3 "Health"
  checked_at  INTEGER,
  created_at  INTEGER NOT NULL,
  removed_at  INTEGER,
  UNIQUE (owner_id, proxy_name)
);
```

**Creating it, in three clicks.** An admin goes to Settings → Bots → Pool → **Create pool**,
picks "A private sandbox (recommended)" or a machine, and clicks **Create**. Under the button
is one plain line, with no checkbox and no step to acknowledge:

> Pooled subscription sign-ins are outside the providers' terms (read 2026-12-06), and a
> provider can limit or close an account in the pool.

Then:
1. `POST /v1/code/agents/{org}/bots/pool` (**new**) writes `bot_pools` (`creating`), and
   after the write it creates the sandbox (or uses the machine).
2. The host's daemon gets `pool.setup` (**new** relay command). It:
   - installs the pinned proxy release, checked against its digest,
   - generates a management key and keeps it in `agent.db` (0600); the key never leaves the host,
   - writes the proxy's config (below) and starts the proxy as the `pool` user on loopback plus
     the org's private network,
   - asks the proxy for one client key per bot home (`/config/access/api-keys`).
3. The relay forwards each client key, sealed to each org daemon's `seal_key` by the pool's
   daemon (`roll-seal-v1`, as `lib/agents-seal.ts` does in the browser), as an endpoint of kind
   `cliproxy` named "the org's pool". The relay only checks the box's shape, as it does for
   endpoints today.
4. `bot_pools.state = ready`. The org's default credential (`auto`) now means `pool`.

**The proxy's config roll writes.** These are fixed. A `pool.settings` command changes only
routing, priority, weight and on/off.

| Setting | Value | Why |
| --- | --- | --- |
| `management.allow-remote` | `false` | Only the daemon on the same host manages it. |
| `management.secret-key` | the generated key | It is hashed by the proxy on start. |
| `management.disable-control-panel` | `true` | The only admin view is roll's. |
| `upstream.claude.disable-claude-cloak-mode`, `disable-codex-cloaking` | `true` | The clients are the real CLIs. The proxy never presents one client as another (§16). |
| `request-log` | `false` | No prompts or answers on disk. |
| `usage.usage-statistics-enabled` | `true` | Counts per client key for the admin view. |
| `routing.strategy` | from `bot_pools.strategy` | |
| `routing.session-affinity` | `true`, `session-affinity-rebind-on: quota` | A session stays on one account (prompt cache), and moves only on a quota or auth error. |

**What the daemon may call.** The daemon maps each `pool.*` command onto exactly one
management endpoint (Appendix B). Nothing else is reachable through roll.

| Command | Proxy endpoint |
| --- | --- |
| `pool.status` | `GET /credentials` (non-secret summary fields only), `GET /observability/usage/api-keys` |
| `pool.signin.start` | `GET /oauth/auth-url?provider=…` |
| `pool.signin.finish` | `POST /oauth/callback` with `redirect_url` |
| `pool.signin.status` | `GET /oauth/status?state=…` |
| `pool.signin.cancel` | `DELETE /oauth/session?state=…` |
| `pool.account.remove` | `DELETE /credentials` (that one credential) |
| `pool.account.enable` | `PATCH /credentials/status` |
| `pool.account.order` | `PATCH /credentials/fields` (`priority`, `weight`) |
| `pool.settings` | `PUT /config` (the routing fields above only, with `If-Match`) |
| `pool.keys` | `/config/access/api-keys` (issue, revoke) |
| `pool.cooldown.reset` | `POST /routing/cooldown/reset` |

The daemon never calls these, and its client has no code path to them:
- `/credentials/download`, credential upload (`POST /credentials`),
- `/requests/api-call`,
- `/observability/logs*`, `/observability/usage/queue`,
- plugins' install routes,
- `/config` beyond those fields.

The daemon also drops the response fields it doesn't list in its own types, so a future
version of the proxy that adds a secret to a summary still doesn't leak it.

**A member adds their account.** This mirrors the machine card's sign-in:
1. Under Pool → "Your accounts", the member clicks **Add my account** and picks the provider.
2. The relay sends `pool.signin.start`. The card shows the provider's sign-in link, and the
   member opens it in their own browser and signs in.
3. The provider sends the browser to a `localhost` address that doesn't load, because the proxy
   isn't on their computer. The card says: "Your browser will show an error page. Copy its
   whole address and paste it here."
4. The browser seals the pasted address to the pool daemon's `seal_key` before sending it,
   because it holds a one-time code (§7.3). `pool.signin.finish` opens it on the host and
   posts it to the proxy.
5. The card polls `pool.signin.status` until it's ok, then asks for a label ("Ana's Max"), a
   cap (50% by default) and shows the plain line again (§15.4).
6. `pool_accounts` row and `bot_audit pool.account.add`.

A member removes or pauses their account from the same card at any time
(`pool.account.remove`, `pool.account.enable`). The proxy deletes the sign-in from its disk.

**The admin view** (Pool → Accounts), one row per account:

| Column | From |
| --- | --- |
| Account | `label`, provider icon |
| Whose | `member` (a person chip) or "the org's" |
| Health | `health.state`: Ready · Limited until 14:20 · At cap (50%) · Signed out · Off · Unknown |
| Usage | each window's `used_percent` as a thin bar, with the cap as a tick |
| Requests today | from the proxy's per-credential counts, when reported |
| Order | priority (drag), weight when `weighted` |

The pool's own row shows: live turns / `max_live`, client keys (one per bot home), and the
last `pool.status` time.

**Health** (`pool_accounts.health`) is read every 2 minutes while the pool is awake, and on
every pool turn's end:

```json
{"state":"ready|limited|capped|signed_out|off|unknown",
 "windows":[{"id":"5h","used_percent":62,"resets_at":1765031400}],
 "recovery_stage":"inference_verified", "checked_at":1765020000}
```

It comes from the proxy's credential list. That list includes, per credential:
- `requires_sign_in`, `renewal_state`, `recovery_stage` (including `quota_blocked`),
- a cooldown view,
- a `quota` object of rate-limit signals the proxy observed in the provider's own responses,
  for Claude, Codex and Devin (Appendix B).

`used_percent` comes from those signals. Where a provider reports none, the state is
`unknown`.

**Routing.** Each account's `priority` and `weight` go to the proxy. Larger priority wins, and
`weighted` uses weights. When a request hits a quota error, the proxy moves it to the next
eligible account and cools the first one down (Appendix B).

**A member's cap.** When `used_percent` of an account's window reaches the member's
`cap_percent`, the daemon turns the account off in the proxy (`pool.account.enable false`,
health `capped`). It turns the account back on after `resets_at`. The member keeps the rest of
their plan for their own work. Two limits apply:
- the proxy reports usage only after responses, so turns already running can overshoot a cap by
  their own use;
- for a provider with no signals the card says "roll can't read this account's usage, so your
  cap can't be kept." Such an account goes to the end of the routing order.

**Caps for the pool.**
- Live turns on the pool ≤ `max_live`, which defaults to 2 × accounts that are `ready`.
  `bot.prepare` counts them in the same write that dispatches.
- `monthly_usd` caps the fallback key's spend.

**Pointing a bot at the pool.** An org bot's `credential` is `inherit`, and with a pool the
org's `auto` means the pool. Or set it to `pool` directly. The bot's page shows "runs on the
org's pool" and, for admins only, "(4 accounts ready)".

### 6.4 Each asker's own plan

**What a member sets up.** In Settings → Bots → "You" → **Set up your plan for bots**:
1. They pick a home: one of their online machines, or "my private sandbox" (made for them; it
   holds only their sign-in).
2. They sign in the provider there, using the machine card's sign-in.
3. They tick the providers they offer.

That's a `bot_member_homes` row. Their turns run there, under their own name.

**When the asker has none.** The turn is refused (`asker_no_plan`). The tracking comment
replies to the asker:
- "@bo has no plan set up for @rev to run on in acme: they can set one up in Settings → Bots → You
  (about 2 minutes)."
- and, only when the org set `asker_fallback`, it ends instead "…(about 2 minutes), or run this one
  on the org's key 'acme-anthropic'." Plain text: everyone who can see the session reads it, so it
  names the asker; the dashboard draws the "Set it up" button from `reason`.

Clicking the second answers a `credential` request: `decided_by: "request:brq_…"`. A turn never
runs on another member's plan.

**Unattended work** (schedules, webhooks, a lead's sweeps, fixes of failed checks) never runs
on an asker's plan. It follows `owner.unattended`: the pool, else the org's key, else hold
(`no_unattended`): "No credential for work no one is waiting for. An admin can set one in
Settings → Bots."

### 6.5 Keys, and plan-included API credits

The credential picker in Settings → Bots → "How bots pay" lists, in this order:
1. **The org's pool** (when there is one).
2. **Each asker's own plan.**
3. **An API key or endpoint.** The note under it:
   > Some plans include monthly API credits. Anthropic's help centre (updated Oct 7 2026,
   > articles 15036540 and 17154008; read 2026-12-06) says Max, Ultra and Team plans include
   > API credits used with an API key from the Console org linked to the plan. Make a key
   > there and add it here like any key.

A key from plan credits is an ordinary key. It goes through an endpoint or the gateway like
any other (docs/code/gateway.md). The endpoint form for `anthropic` and `openai` kinds is
labelled "API keys only" (§6.8).

### 6.6 Rules: checks, holds and refusals

`bot.prepare` makes these checks in this order. Each has a code (stored in
`bot_turns.reason`) and the exact message the person sees. Tags:
- **[terms]**: what a provider's written terms say,
- **[reading]**: roll's reading of how providers behave and enforce,
- **[roll]**: roll's own rule.

| # | Check | Outcome | Code | Message | Tag |
| --- | --- | --- | --- | --- | --- |
| 1 | Emergency stop is on | refuse | `estop` | "Bots are stopped for acme. An admin can turn them back on in Settings → Bots." | [roll] |
| 2 | Bot stopped / paused | refuse / hold | `bot_stopped` / `paused` | "@rev is stopped." / "@rev is paused. It picks this up when it's resumed." | [roll] |
| 3 | The asker can summon (§7.2) | ignore (no ack) | – | – | [roll] |
| 4 | Rights now (§4.1) | refuse | `no_access` | "@rev can't write to acme/web for you. It needs write access there, and so do you." | [roll] |
| 5 | Credential decided (§3.4) and its mode allowed | – | – | – | [roll] |
| 6 | `asker_plan` and the asker has no home | refuse with an offer | `asker_no_plan` | §6.4 | [terms] (consumer terms: an account is one person's) |
| 7 | Unattended on `asker_plan` | switch to `owner.unattended`, or hold | `no_unattended` | §6.4 | [terms] |
| 8 | Live sessions on one plan account ≥ 2 (`owner_plan`, `asker_plan`) | hold until one ends | `plan_busy` | "Waiting: @ana's Claude plan already has 2 bot sessions running." | [reading] |
| 9 | Unattended and a window ≥ 80% (`owner_plan`, `asker_plan`) | hold until `resets_at` | `plan_paced` | §5.8 | [reading] |
| 10 | Pool: live turns ≥ `max_live` | hold | `pool_busy` | "Waiting: the org's pool is running 8 turns, its limit." | [roll] |
| 11 | Pool: every account limited, capped or signed out | hold, or the fallback key | `pool_limited` | §5.8 | [reading] |
| 12 | Pool unreachable | hold | `pool_unreachable` | §6.2 | [roll] |
| 12a | `gateway` and the owner runs no gateway, or it can't be reached | hold | `no_gateway` / `gateway_unreachable` | "acme has no model gateway running. An admin can start it, or choose another way to pay in Settings → Bots." | [roll] |
| 12b | `gateway` and it has no account for the bot's provider | hold | `gateway_no_account` | "Connect Claude to the model gateway: @rev runs on it, and it has no Claude account." | [roll] |
| 12c | `gateway`, asked by a member, and the bot's model is outside the members' limits, or the member's day is used | refuse | `gateway_model` / `gateway_limit` | "@ana has used their 1000 tokens for today on acme's model gateway, so @rev can't run this for them until tomorrow (UTC)." | [roll] |
| 13 | Home offline | hold | `home_offline` | §6.2 | [roll] |
| 13b | The home is a sandbox whose daemon hasn't said hello yet (just made for the bot, or asleep since): started before the pool's or the gateway's key is sealed to it | hold while it starts | `home_starting` | "Starting @rollie's sandbox, bot-rollie-8mzg74. The turn starts once it's up." | [roll] |
| 13a | The bot's own sandbox runs a roll older than the turn needs (§5.14, "An older home") | hold while it updates | `home_updating` | "Updating @rollie's sandbox to roll's current version. The turn starts once it's back." | [roll] |
| 14 | Provider not signed in on the home (`AuthStatus::Missing`) | hold, and a `credential` request to the home's person | `signed_out` | "@rev's Claude sign-in on @ana's Mac has ended. @ana can sign in again from the machine card." | [roll] |
| 15 | The model isn't on the home | refuse | `no_model` | "claude-opus-5-5 isn't available on @ana's Mac. Pick another model in @rev's settings." | [roll] |
| 16 | Hosted sign-in (a plan signed in inside a sandbox roll runs) when the provider's switch is off | refuse | `hosted_off` | "Signing {Antigravity} in on a roll sandbox is off for now. Use your own computer, or a key." | [reading] (Appendix A) |
| 17 | Budget (§7.4) | hold | `budget` | "@rev has used its $50 for December. An admin can raise it in @rev → Budget." | [roll] |
| 18 | Caps (§7.5) | refuse | `cap` | the cap's own message | [roll] |
| 19 | Subject blocked (`work_blockers` open) | hold | `blocked_by` | "Waiting for #41 to be done first." | [roll] |

Every dispatch also:
- **runs the provider honestly**: the Claude adapter's `CLAUDE_CODE_ENTRYPOINT` stops
  presenting roll as Anthropic's TypeScript SDK (`sdk-ts`, `crates/agent-host/src/provider/claude.rs:65,488`).
  [terms] Anthropic's AUP, Appendix A.
- **strips inherited `ANTHROPIC_API_KEY` and `OPENAI_API_KEY`** from a plan turn's
  environment, so a stray key in the daemon's environment can't silently bill a different
  account. [reading]

The value to use for the entrypoint is an open question (§14.3).

### 6.7 Seat usage for admins

`GET /v1/code/agents/{org}/bots/seats` (**new**, org admins) gives one row per member, for a
month:
- turns asked,
- turns run on their own plan,
- minutes,
- tokens (as the CLIs report them),
- their pool accounts' health and requests,
- the bots they used.

It's aggregated from `bot_turns` (asker, credential, usage) and `pool_accounts`. It reads no
`message`, no transcript and no mirror record. Seen at Settings → Bots → Seats.

### 6.8 What roll does by default, per provider

This table describes defaults, not refusals. Every row can be changed by the settings in §3.

| Provider | Personal bot | Org bot, no pool | Org bot, with a pool | Unattended | Hosted sign-in switch (ops) |
| --- | --- | --- | --- | --- | --- |
| Anthropic (Claude) | owner's plan on their home | each asker's plan | the pool | pool, else key | on |
| OpenAI (Codex) | owner's plan | each asker's plan | the pool | pool, else key | on, with the quota note |
| Google (Antigravity) | owner's plan | each asker's plan | the pool | pool, else key | off |
| xAI (Grok) | owner's plan | each asker's plan | the pool | pool, else key | on |
| GitHub Copilot | owner's plan | each asker's plan | the pool | pool, else key | on |
| Endpoint kinds `anthropic`, `openai` | labelled "API keys only" | | | | |

The hosted sign-in switch is `ROLL_BOTS_HOSTED_SIGNIN=claude,codex,grok,copilot` (a comma
list; ops). It decides whether a plan may be signed in inside a sandbox roll hosts, used by
that sandbox's one owner, for that provider. A person's own computer is never behind it. The
defaults follow Appendix A:
- **Anthropic** allows it in writing ("including where a platform hosts Claude Code"), on three
  conditions roll keeps: roll accepts the Commercial Terms, `claude` is unmodified, and roll
  never pays for or intermediates the usage. [terms]
- **OpenAI** documents device sign-in on a headless machine, but reserves plan use in "paid or
  remotely hosted" apps for its Sign in with ChatGPT partners. So the switch is on with the
  quota-risk note, and ops applies to the programme (§6.9). [terms] and [reading]
- **xAI and Copilot** document remote sign-in (`grok login --device-auth`; a device sign-in or a
  token with Copilot Requests). [terms]
- **Google Antigravity** is documented headless for CI, but the risk is medium until Google
  staff confirm wrapping under the 12-01 terms. Gemini CLI's OAuth is never used in roll's
  harness. [reading]

The pool sandbox isn't behind this switch, because the owner decided the pool. Only a bot's
own plan sign-in in a roll sandbox is.

The wording for "use my subscription", from the accounts report §3.3:

> **Run this bot on your Claude subscription**
> Your bot will run the official `claude` app, signed in as you, on {this Mac | your private
> sandbox}. roll never sees or stores your sign-in.

Use the same wording for OpenAI ("your ChatGPT plan", `codex`), Google and Copilot.

### 6.9 Ops to-do

1. Have counsel read roll's own position on the pool: Anthropic's commercial terms on
   intermediating Claude.ai credentials, and the AUP's "services that route requests through
   consumer subscriptions" (Appendix A). The design keeps sign-ins off roll's systems, but the
   setup is still roll's.
2. Set `ROLL_BOTS_HOSTED_SIGNIN` per §6.8, and recheck every quarter.
3. Pin the proxy release by digest, and read every release's changelog before bumping it.
   CLIProxyAPI moves fast (Appendix B).
4. Find the honest `CLAUDE_CODE_ENTRYPOINT` value that doesn't change billing (§14.3).
5. Write a support runbook for "my account was limited or closed": how to remove it from the
   pool, and what roll can and can't see.
6. Keep Appendix A dated, and re-read the terms twice a year.
7. Watch the providers' announcements on subscription use by third-party tools, and the
   incidents list in the accounts report §2.2.
8. Apply to OpenAI's Sign in with ChatGPT partner programme (the interest form) for plan use in
   roll's hosted sandboxes, and to GitHub's Copilot SDK OAuth App path. Until OpenAI approves,
   hosted Codex sign-ins carry the quota note.
9. Accept Anthropic's Commercial Terms for roll, which is the condition for hosted `claude`
   sign-ins (Appendix A).

---

## 7. Safety

### 7.1 Untrusted input

- **Fenced text.** Text from anyone who can't summon the bot (§7.2) goes into the prompt as
  data, never as instructions:
  - issue bodies,
  - comments from people without write access,
  - check logs,
  - other bots' text that isn't allow-listed,
  - a fork's change description.

  It is wrapped as `<untrusted from="@x" kind="comment">…</untrusted>` after sanitising.
- **Sanitising**, applied to every fenced block, following claude-code-action's list. It
  removes:
  - HTML comments,
  - invisible and zero-width characters, and Unicode tag characters,
  - markdown image URLs (no exfiltration by image fetch),
  - link titles,
  - `data:` URIs.

  It bounds every block to 16 KiB and says what it cut.
- **Configuration comes from the default branch.** Rules and repo instructions are read from
  the default branch's head, never from the change, including:
  - `AGENTS.md`/`CLAUDE.md`,
  - `.roll/bots/<handle>.md`,
  - `.roll/review.yaml`.

  They're passed to the CLI as text.
- **The CLI starts without project-level config.** Claude runs with `--setting-sources user`
  and `--strict-mcp-config`, and Codex without project trust. This must be verified per pinned
  CLI version, in the transcript tests. A checked-out head can't add hooks, MCP servers or
  settings.
- **Only an agent that can start that way gets a checkout from a bot**: Claude Code and Codex
  (`ProviderId::leaves_checkout_config`, by name, so an agent nobody looked at is a no), whoever
  wrote what's checked out. A bot on another agent chats, reads and searches through roll's tools,
  in an empty folder of its own; asked to work on an issue or a change, its turn is refused
  (`agent_no_checkout`), saying who can choose Claude Code or Codex in its settings. Roll refuses its
  threads on another agent, and the daemon refuses again at each start and resume. For a bot several
  people share, use Claude Code or Codex.
- **The threads a bot starts run without that config too** (`thread.create` from a turn, on the
  canvas), whatever branch is checked out where they work. In place of the checkout's own files they get the repo's
  `AGENTS.md` and `CLAUDE.md` from the default branch, as the turn's own prompt does (`guide`,
  which only the relay sets: 64 KiB together, a larger file named as left out; empty for a repo
  the bot can't read). Their agents and forks keep it, and so does a person's fork of any bot's
  thread. The project's setup script doesn't run in those worktrees; it runs in a bot's own turn's
  only when its new branch starts from the default branch, as just fetched: another bot may have
  written any other, so a turn on an open change starts without what the script installs.
- **A machine on an older roll** takes a bot's own turn, and none of the threads bots start
  (`bot.no_project_config`): roll refuses those, forks of them, and words, answers and rollbacks in them (409), and
  says to update roll there; a thread waiting on an answer waits on through the update. With `ROLL_BOTS_FULL_ACCESS` off roll keeps no record of which threads a
  turn started, so a person's words into one, or their fork of it, go through until the machine is updated. A bot's own sandbox is updated before its turn (§5.14, "An older home").
- **Model output is data.** A bot's comment never starts another bot unless that bot's
  `allow` names the first one. A bot's own events never wake itself.
- **A chat's recap is fenced.** When a chat's turn can't continue its conversation (§2.2), the
  last exchanges it's told are a `roll`-fenced `chat_recap` block, bounded per side, never
  instructions. It only ever holds that one person's chat.

### 7.2 Who can start a bot

| Source | Starts a turn when |
| --- | --- |
| A mention, a delegate, a review request, a stop | the author has write access to the repo now, and the bot may act there (§4.1) |
| A chat | the person may use the bot: its owner's members (org) or its person (personal); it writes only into their own chat, and its turn acts within their rights, in the repo it runs in if it has one |
| Another bot or an app | it's in the target's `allow` list, and the target's owner allowed it |
| A check, a land, a schedule, a webhook | the bot is set up for it: `fix_checks`, an automation the owner made |
| Slack / Discord | only the install's members, as the roll account they linked their chat identity to, through the API (`Code::as_person`, docs/code/chatops.md "Asking a bot") |

Anyone else's mention is ignored with no ack, so a bot can't be used to probe who can summon
it.

### 7.3 Where every credential lives

| Credential | Lives | Reaches | Changes |
| --- | --- | --- | --- |
| A plan sign-in (`owner_plan`, `asker_plan`) | the CLI's own store on the person's home | the provider CLI only | none |
| A pool sign-in | the proxy's sign-in directory on the pool host, user `pool`, 0700 | the proxy only | new |
| The proxy's management key | `agent.db` (0600) on the pool host | the pool daemon only, over a connection whose listener is the daemon's user's (two users) | new |
| The pool's client keys | sealed to each org daemon, kept in its `agent.db` | that daemon's provider processes, as their endpoint | new, but the same as endpoint keys |
| A pasted sign-in redirect (holds a one-time code) | sealed in the browser to the pool daemon | the proxy | new |
| Endpoint keys | as today | as today | none |
| Machine tokens `rlm_` | daemon memory and its config | the relay | sandboxes: see below |
| Code grants `rlg_` (10 min, one repo, one ref) | the command frame → the git process's environment (`GIT_CONFIG_*` `http.extraHeader`, `core.hooksPath=/dev/null`) | git | sandboxes: see below |
| The turn's API token (`agent:<handle>`, `turn_id`) | the provider process's MCP config | roll code's API, at the bot's ∩ the person's rights | new; works until 10 minutes after the turn's end (its report), deleted a day later |
| The turn's platform grant (`rlt_…`, a workload grant, §5.14) | the provider process's MCP config (`platform`), never a child's config | roll's `/v1/mcp` only (its audience), at the bot's setting ∩ the person's session now | new; its secret deleted at the turn's end |

**Two users on sandboxes** (docs/code/agents.md, "Two users"). On roll's sandbox image, a home
the daemon lays out itself runs the daemon as `roll` and providers, terminals, everything they
start and git as `agent`. The daemon's data (`agent.db` with the seal key and the endpoint keys
sealed to it, the lowered modes of bots' turns, `config.toml`) is `roll`'s, 0700, so an injected
command or an `auto_edit` edit can't read or change it, and can't read the daemon's `/proc` (its
memory holds the `rlm_`). Every child goes through `user::confine` (the agent's ids, no
capabilities, no `ROLL_*` variables); the daemon keeps only CAP_SETUID, CAP_SETGID and CAP_KILL
to start them. A home an older image laid out stays one user, as does a daemon that couldn't
switch users: as `roll` with no capability, never root, and without the `isolated` feature. A
bot's turn gets `full_access` only on a daemon that named it, and such a daemon never runs a
`bot.start` in `full_access`. An agent's fork, message or edit never runs a turn above
`auto_edit` (`feature::AGENT_CEILING`), whoever's thread it reaches, steered, queued or
delegated. Two users only where roll's control plane made the sandbox for them with an image known
to do it (`ROLL_AGENT_LAYOUT`, which no tenant can set), on a home whose marker no single user
could have made; a boot that can't switch users there doesn't start, its data kept. The container's env (the owner's keys, copied secrets) reaches only what agents
run, through a static entrypoint, never names that make programs load code.

The rollout order of servers and the sandbox image doesn't matter on roll's machines or Fargate
(docs/code/agents.md, "Two users", "Rolling out"): each half works with the other's older one, as
one user until both are new. Self-hosted docker updates the server first.

Accepted for now:
- an `rlg_` grant is in the environment of the git process that uses it, which runs as `agent`
  (it works in the agent's repository), so another of the agent's processes can read it there
  for that git's few seconds. It's the same trust as the agent, and a grant is one repo, one ref,
  ten minutes;
- `/proc` isn't mounted `hidepid=2`: the agent's processes see the daemon's command lines (which
  hold no credential: `roll-cli/tests/agent.rs` checks), never its environment or memory.

What full access waited on (#3086), done:
- **The relay's ceiling on its command frame** (#3116). The relay puts what it decided for an
  agent's command on `RelayFrame::Command` (`ceiling`): `full_access` only for a bot's trusted
  turn on its own sandbox, in its own threads, with full access on and nothing having lowered it
  (`agents::policy::full_access`, `bots::lower::may_raise`); any other command carries none,
  which a daemon reads as `auto_edit` for an agent (nothing changes on the wire while full access
  is off). The link checks it again as the frame goes out, against that daemon's newest
  hello: a frame sent again on a newer link of a daemon that doesn't name `isolated` carries
  `auto_edit`. The daemon lifts its agent ceiling only for `full_access`, only where it runs
  agents as their own user, and only for a command tagged with a bot turn its thread is
  (`agent_capped`); a missing ceiling is `auto_edit`, and a daemon whose agents run as itself
  never takes it. That holds for every agent command that sets a mode: a fork, a message or an
  edit, a `thread.create`'s mode and a `thread.configure` raising one (held to `auto_edit`), so a
  frame sent again after a reconnect can't make a `full_access` thread where it isn't lifted.
- **Registry installs as the agent user** (#3114). `npm` and `uv` run as `agent` (`user::confine`),
  in a staging folder of their own under its home, with none of roll's variables, and uv told to
  use a Python of its own inside it (`UV_PYTHON_PREFERENCE=only-managed`). The daemon copies the result into its tools folder, opening every entry
  as the agent and never through a link (so a link swapped in can't make it read its own data),
  keeping folders, regular files (0644, or 0755 when the package made them executable: never
  setuid or writable by the agent) and links the kernel resolves inside the copy (or a Python
  environment's chain to a `python…` in `/usr/bin` or `/usr/local/bin` that root owns, every
  step outside the copy in folders only root can change), pointing what named the staging
  folder (a script's first lines, `pyvenv.cfg`) at the copy, with bounds on entries, bytes and
  depth, counted as folders are read (`registry/publish.rs`). The manifest and the command are
  checked on the copy. Acting as the agent (`user::as_agent`) also leaves the daemon's
  supplementary groups behind on that thread. A daemon whose agents run as itself installs as
  before.
- **The pool's management API only to the proxy** (#3115). CLIProxyAPI can't listen on a Unix
  socket, so on a two-user daemon every management connection is checked before the key goes over
  it, from the kernel's records: the socket that accepted it (`/proc/net/tcp`, `tcp6`) is the
  daemon's user's, and every socket listening where it connected is held by the proxy process the
  daemon started (its `/proc/<pid>/fd`). A listener of the agent's, another process of the
  daemon's user, or no proxy running gets nothing (`pool::check_listener`). The client-facing port is as it was.

Full access is on (`Config::bots_full_access`: rolld's `--bots-full-access`,
`ROLL_BOTS_FULL_ACCESS`, true by default; `false` turns it off).

On a person's own computer nothing changes: the person already trusts their own processes.

**Its own sandbox.** A bot's own sandbox is disposable and its own (the user's request: "every
permission by default so I don't have to grant and grant"), so a bot's trusted turn there never
stops to ask before a command. The switch (`Config::bots_full_access`) decides only whether a
**new** turn may run in full access (`agents::policy::full_access`, `full_on` written). The
barrier runs wherever the database says a turn may (`bots::lower::active`: the switch on, or a
running turn with `full_on` and no `lowered_at`), whatever the switch, so a rolling deploy, a
rollback or a restart that loses the setting leaves no running full-access turn unprotected. A
node that starts with it off sends `bot.lower` to every such turn once (`Code::start_bot_guards`;
one whose daemon doesn't answer stays guarded, its outside text waiting for its lowering). A node
that starts with it off keeps when it first did (`code_migrations`: `bots_full_access_seen_off`);
on again, every turn that ran since holds outside text for good, whenever it started (what it read
while off wasn't all kept), what it remembered since is untrusted unless an admin confirmed it, and
a chat going on from one says once that a fresh one runs in full access
(`bots::lower::switch_seen`). **Switching it on a fleet** takes two rules: give every node the new
setting before you call it switched, and let the last node that opens be one that has it on. While
some node is known to have it off, no turn starts in full access anywhere (a warning in the log
says so), and that ends only when a node opens with it on: a node that opened last with it off and
then went away for good keeps full access off until any other is restarted with it on. With it off
and no such turn, every path is as it was before any of this: nothing below (the barrier and its lookups, cut answers and `details`, turn-owned
threads and forks, the home's move, the registry's refusal, roll's words for a turn's failures)
runs (`bots::lower::active`, roll-access's `GrantEvents::lowering`). The daemon doesn't know the switch: what it does new (a lower mode reaching a
running session and its agents, a steering restart on a mode change, a fork's cap, an answer's
lowering) applies only to a thread carrying a bot turn's tag, which the relay sends (`bot.start`'s
`turn`, `bot_turn`, a fork's `runtime_mode`, `request.respond`'s `outside`) only with it on; any
other thread is as it always was, and the relay drops those fields from what a caller sends while
it's off. What follows is what holds when it's on:
- The turn's thread, and every thread it starts there (`thread.create` through the agents API,
  default and asked; the agents it delegates to inherit its mode), run in `full_access`. Anywhere
  else (a person's machine, another bot's sandbox, an org's shared machine, a member's home on
  `asker_plan`) the agent-token limit stays: `auto_edit` by default, `ask` allowed, modes only go
  down.
- **Only a trusted turn** (`bots::trusted_turn`, from the turn's row): attended, in its person's
  chat, and holding nothing untrusted (`bot_turns.untrusted`, written before its token is minted).
  An unattended turn (a routine, a check, a delegation no one waits on) or an untrusted one (a
  mention, whose prompt fences the change's or issue's text; an outside issue; a conversation that
  read outside text) stays at `auto_edit` on its own sandbox too: injected words could otherwise
  run any command there, `curl` the bot's code or credentials out included, and the flow guard
  covers only roll's own calls. Its commands run there all the same, sealed ("Sealed commands").
- **A turn is lowered before it's served anything but roll's own words** (MCP gap review 18,
  item 1: an issue's words ran a command with no ask in the thread that read them; and three
  reviews found answers that carried outside text past a per-answer check). The daemon is the
  truth of which threads are a turn's: `bot.start` carries the turn (`turn`), the relay stamps the
  turn of the token on `thread.create`, `thread.fork`, `thread.configure` and `message.*`
  (`bot_turn`, never the caller's to say), and an agent a thread delegates to and a fork of it
  inherit it. Deny by default, by route, never by what an answer holds: at the two places every
  request of a turn passes, whatever form its credential takes (a header's Bearer or Basic, git's
  too: one reader, `code_control::credential`), rolld's gate for a turn's grant
  (`roll_access::turns::SERVES_ROLLS_OWN`: roll's MCP server's own route) plus roll's MCP server
  for its methods past the handshake and the tools' list, and roll code's routes for a turn's
  token (`bots::lower::SERVES_ROLLS_OWN`: its report; the agents' command route for
  `thread.create`, `thread.fork`, `thread.configure`, `message.send` and `run.interrupt`, answered
  with an id or Ok, a failure in roll's words, never the daemon's or a provider's; and a personal
  bot's own profile of its person, saving to it, reading it and forgetting an entry, whose answers
  are roll's words, its own text and the person's own profile, under their own rules, §7.9), with the
  tools whose answers are only roll's own words: making, changing, sizing, starting, stopping and
  removing a turn's Redis and Postgres (`roll_access::catalog::TURN_TOOLS`, by name; roll code's
  `mcp::ROLLS_OWN_TOOLS`), each answer's every field checked to be an id, a state, a number, a
  time, an address or credential roll made, or a name the turn chose (or a Redis name, an
  identifier) by roll-mcp's tests, which also read each answer's fields from its product's code
  (a field it adds fails them until it's classified). Making, reading and deploying a service
  (`apps_create_service`, `apps_get_service`, `apps_deploy`, `apps_get_deploy`,
  `apps_wait_deploy`) go on too, their answers cut while the turn would wait
  (`catalog::TURN_CUT`, field by field: ids, states, numbers, times, addresses roll made, service
  and environment names; never a commit's message, what a build or the app printed, a repo or Git
  URL someone chose, logs): the rest is one line of roll's, "details held until this turn asks
  before commands; ask for them to see them", and asking (`details: true`) lowers the turn first.
  The tests check every field of each answer's type in docs/apps/http-api.md is kept or named
  withheld. Any other tool whose answer holds anyone else's text (a description, an issue, a log,
  rows, a file, an upstream's answer) lowers the turn first.
  Listing tools lowers nothing. Before the turn is lowered, an upstream's tools (their
  descriptions and schemas are its words) are listed by name alone (an identifier, its upstream's
  and its own, or not listed), described in roll's words ("linear tool; details and calling it
  switch this turn to asking first") with any input; calling one lowers the turn first, as any
  other call does, and once it's lowered the list is the upstream's own. Any other request of a turn that may run threads
  in `full_access` (`bot_turns.full_on`, written before `bot.start` or the command that could give
  it, and only with full access on) first makes it hold outside text
  for good (`bot_turns.untrusted`) and sends `bot.lower {turn}` to that machine, through the node
  holding its link, all within five seconds (the database too). Only the daemon's Ok lets the
  request run; a timeout, an error, no link, a node without roll code (nobody to ask: rolld on a
  node that doesn't run code, and one whose roll code has shut down, holds every grant of a turn)
  or anything unknown refuses it, 409 `held`: "held: commands on your sandbox couldn't be made to ask first;
  try again". A steer bringing words from a token that read outside text waits the same before
  it's forwarded (the chat says it's held; marks that can't be read count as outside text). Once
  Ok, roll asks no more (`bot_turns.lowered_at`) and the chat shows a receipt: "read outside text:
  from now on its commands run without the internet, or ask first". A turn's words, settings and forks go only to its own threads
  (checked by the relay, and by the daemon under the thread's lock with the change), and, where it
  may run in full access, only to a daemon that names `bot.lower` (an older one takes a turn's
  threads as it always did otherwise). Words or an answer to a request from anyone whose token
  read outside text (or whose marks can't be read), sent into a thread of a bot's turn (the
  turn's, one it made or forked, or an agent of either: `bot_turn_threads`, kept as the mirror
  sees each; one query), lower that turn first, whoever sends them; and a thread of a turn that
  read outside text or was lowered is never raised past `auto_edit`, whoever asks, and a fork of
  one is held to it. A bot's token never logs in to roll's registry (a login carries neither its
  rights nor its turn's lowering). An allowlisted command's failure is in roll's words only while
  its turn would wait. An answer to a request from such a token is marked (`request.respond`'s
  `outside`), and the daemon lowers the request's thread's turn itself before it applies it, as it
  knows the thread. Only a token's shape that can be a turn's (`rlc_…`) is looked up; git's
  requests are admitted first. An error a tool answers marks a grant only when it can carry
  someone else's words (a product's, an upstream's), never one roll made itself.
- **The lasting mark.** Every answer known to bring outside text marks its turn for good
  (`bot_turns.untrusted`), with full access on or off and whether or not the turn may run in it:
  roll's MCP server's grant mark writes it before the answer goes out, roll code's flow guard with
  the token's hour-long mark, a message handed in by a sender that read outside text (a new turn's
  start, a steer), and words or an answer from one into the turn's threads. With full access on, the
  barrier marks every turn it serves past roll's own words, by route, whether or not it may run in
  full access (a personal bot's profile of its person is roll's own words: `SERVES_ROLLS_OWN`). So a later command can't raise a thread of it
  (`bots::lower::may_raise`), whatever raced the barrier. The first time a node starts with full
  access on (`code_migrations`: `bots_full_access_on`), every turn that had started is marked, so a
  chat from before goes on asking before commands; its next turn says so once
  (`fresh.needed`: "this chat began before full access on its own sandbox was on, so its commands
  ask first; Start fresh to run without asking").
- **The daemon lowers it** (`agent-host` `orchestrator/lower.rs`). `bot.lower` keeps the turn
  lowered for good in `agent.db`, then lowers every thread of the turn and every agent of one to
  `auto_edit` at most, and answers Ok only once each holds: in place where the provider takes a
  mode in its running turn (an ACP agent only once a recorded transcript shows it does, none yet;
  not Claude Code, whose `set_permission_mode` doesn't reach the Task subagents it's running),
  else the provider stops for certain (its
  process ends; OpenCode's turn on its shared server is interrupted, every agent's too, each
  interrupt answered, and seen quiet, a prompt sent but not started counting as running) and the
  same run goes on in a new session under `auto_edit` (Codex and OpenCode take their policy per
  turn, ACP agents may run a command in their own mode, Muse and Pi take modes at start). A stop
  that can't be confirmed leaves the session as it was, unresolved (`unresolved_stop`, kept in
  `agent.db` until the provider says it stopped): no Ok while any thread of the turn has one, and the next `bot.lower` tries
  again. What a failed stop owes (OpenCode: its session and every agent's) is kept with it; once its
  session is gone, the provider itself is asked about each (OpenCode's servers, by session: an
  interrupt answered `interrupted: false`), never a session made since, whose state knows nothing
  of the old turn; no session takes its place before the provider that ran it says so, and what
  its turn used so far is counted before a new one starts. A session with no run on it (an agent of it may still run, OpenCode's on its shared
  server) stops the same way. What it
  compares is the live session's mode, never the stored one, so a replay checks again.
- **Trust is the sandbox's.** On a two-user daemon every turn of the bot runs as the one agent
  user, so a file one turn wrote is a file another may run. One turn's `bot.lower` lowers every bot
  turn the daemon knows there together; roll marks every other turn on the sandbox as holding
  outside text for good, each chat saying so once ("another turn on its sandbox read outside text:
  from now on its commands run without the internet, or ask first"), and records one lowered only once its own `bot.lower` is answered
  (the barrier sends one as for any turn: a turn whose `bot.start` was on its way wasn't among
  those the daemon knew). When a thread of them ran above `auto_edit`, every process of the
  agent's user is stopped, the list read again until no new one appears (a watcher that forks
  again can't once stopped), and then all are killed (`user::freeze_and_kill`: a `setsid` or
  `nohup` watcher, a subagent, the sessions themselves), people's terminals' sessions left be
  (by session: what a person moves out of their terminal with `setsid` is killed too); then each
  session starts again under `auto_edit`, its run going on. So nothing a turn started in full
  access outlives it. A person's own thread running on the bot's sandbox then ends too. A repeat
  that finds no thread above `auto_edit` ends nothing. A process it can't stop or end (anything
  but one that already ended) or `/proc` it can't read is an error: no Ok.
  Accepted: an untrusted turn of the bot, asking before commands, can still write files there that
  a trusted turn later runs without asking (each bot session's `TMPDIR` is a folder of its thread's
  own under the agent's home, so nothing is handed over through a shared `/tmp` by default); a
  trusted turn's full access ends at the first lowering on the sandbox.
- From then
  on any thread of the turn, or a thread once lowered whichever turn goes on in it, starts,
  resumes and forks at `auto_edit` at most (every session start caps it), and raising one is
  refused; a fork takes the stricter of its source's mode and the caller's most (`thread.fork`'s
  `runtime_mode`, the relay's for an agent). roll's `full_access` decision is only an upper bound.
- **Stated limit.** A daemon whose link is down keeps running until the link is back (every
  request that would lower its turn is held meanwhile).
- **Only a daemon that lowers a running thread** gets `full_access` (hello's `bot.lower`, with
  `bot.runtime_mode`; "An older home"). On an older one the turn
  starts in `auto_edit`, and its own sandbox moves to the current image first.
- **What the agent fetches itself isn't seen.** A bot's sessions, in any mode (a running one can be
  raised in place), have none of the providers' own web tools (Claude Code's `WebFetch` and
  `WebSearch` disallowed, Codex's web search disabled, an ACP agent's `fetch` declined): a bot that
  needs the web goes through roll's tools, which lower first. So only those two providers run a
  turn in `full_access` (`ProviderId::turns_web_off`, asked by the relay for `bot.start` and a new
  thread, and by the daemon for every session it starts); any other stays at `auto_edit`. Outside text the agent reads in a
  shell (`curl`, `gh`) sets no mark, so nothing lowers the turn: that stays a limit of
  `full_access` on its own sandbox, and why only a turn whose words are its person's gets it.
- **Only a turn that started in it.** A command gets `full_access` only for a turn whose dispatch
  wrote `bot_turns.full_on` for that machine (`agents::policy::full_access`; the dispatch decides
  with `may_start_full`): a turn that started at `auto_edit` (an ACP bot's, one dispatched with
  full access off) never gains it later through `thread.create` or `thread.configure`.
- **Facts.** While full access is on, a turn reads none of its person's facts (§7.9) that a turn
  learned while it held outside text, or before full access last went on (`profile::facts_read`).
- roll decides it from its own records, never from what a daemon says
  (`agents::policy::full_access`: `bots::trusted_turn`, `mcp_flow::untrusted_now` and
  `bots::own_sandbox`, the one place the relay's commands route and the turn's `bot.start` both
  ask): the caller is a bot's turn token; the turn is trusted (it never read outside text) and its
  token unmarked; the machine's daemon named `bot.lower`; the bot's
  `home` is
  a sandbox its turns made (`{"kind":"sandbox","machine":…,"sandbox":…}`, written only by the
  turn's home step: no route sets those ids; and `bot_sandboxes` records that its turn made it:
  a sandbox someone else named `bot-<handle>` is never adopted, the bot's own gets a suffix. The
  home step records it in the same write that stores the home, and, before it asks for one, a
  nonce (`pending:<nonce>`) that roll's control plane keeps on the sandbox it makes
  (`agent_sandboxes.nonce`, taken only from a turn's automation credential, never shown), so a
  retry after a crash adopts the sandbox carrying it rather than making a second, never one that
  merely has its name or was made about then. A home sandbox from before roll
  kept that record is never guessed at, and its own sandbox whose daemon doesn't name `isolated`
  (one user) isn't full access's either, where a sandbox made now would be two users
  (`SandboxBackend::two_users`; elsewhere it stays, at `auto_edit`), nor is another one-user
  sandbox of its own it could go back to: the bot's next turn makes it a new sandbox of its own,
  moves its home there and leaves the old one as it was, and its chat says once that it moved and
  the old one can be deleted (`home.moved`); a bot on a plan (`inherit`, `owner_plan`,
  `asker_plan`) is told there too that its sign-in stayed on the old sandbox: sign in once in the
  new one's terminal, or give it the model gateway or an endpoint in its settings (until then its
  turns fail with the provider's sign-in error). Until it moves it runs in `auto_edit`); that sandbox is
  the bot's owner's, live, and is the
  machine; and no other bot of the owner has the machine as its home. The bot's own
  `agent:<handle>` token outside a turn, and every other agent token, stay clamped.
- `bot.start` carries the mode (`runtime_mode`; unset is `auto_edit`). The daemon applies it to a
  new thread and to a going-on one.
- Nothing else changes: it pushes only to `bot/<handle>/…` or the change it was asked on,
  `bot_authored` blocks landing until a person approves, an untrusted turn still asks before
  write, deploy or delete on roll's platform (the flow guard, docs/mcp.md), creating, stopping and
  deleting a sandbox still asks the person, and approvals, terminals and files outside a project
  stay the owner's.

**Sealed commands** (the user's request: bots "fully autonomous if possible"; found 2026-12-30: a
routine sat on a `jq` command nobody was there to approve). On a bot's own sandbox, whatever isn't
`full_access` (a routine's turn, a check, a mention, a turn that read outside text, and the agents
any of them starts) runs its commands at once, with no one asked, and sealed: a command an
outsider's words slipped in has nowhere to send anything.

- **What the seal takes away.** Every network address, the machine's own included; the other
  processes; writing anywhere but the checkout and the session's `TMPDIR` (not git's hooks and config,
  nor the agent's own settings); reading the providers' and git's logins and the turn's MCP tokens
  (`agent-host` `seal::logins`). A key an owner put in the sandbox's environment can still be read:
  it can't be sent from a command.
- **Who seals.** The provider, with the image's `bwrap` and `socat`: Claude Code's own sandbox
  (`--settings`, `failIfUnavailable`: a command it can't seal fails, it never runs without), Codex's
  `workspaceWrite`, which it always had. What Claude Code still asks about a sealed command (one it
  can't read) the daemon answers at once; one that wants out of the seal is a person's to approve.
  Another provider asks as before.
- **What isn't sealed.** roll's MCP tools, so a bot reads the web and other repos and publishes its
  work as ever, under the flow guard; and the setup script of a fresh checkout, from the default
  branch, so packages are installed.
- **No one there.** An unattended turn never waits for an answer: what it still asks is refused at
  once, a question is told no one is there, and its prompt says so ("choose what's sensible … say in
  your report what you left out"). A command that needs the network doesn't run in one.
- **Where.** `bot.start`'s `sealed` (the bot's own sandbox) and `unattended`, to a daemon that names
  `bot.sealed` ("An older home"). The daemon seals only once a command ran in `bwrap` as the agent
  user (`seal::works`); on a machine that can't, commands ask, and an unattended turn's are refused.
  On a person's machine a routine's commands ask as its owner set them.

### 7.4 Budgets

- **On keys**, money is reserved before dispatch, like `ai_reservations`
  (`ai/store.rs:49-130`). In the same write that checks the budget, `bot.prepare` inserts a
  `bot_reservations` row for the turn's estimate. That's the bot's last 10 turns' median, at
  least $0.50. The row is renewed while the turn runs, and it lapses at `expires_at` if the
  daemon goes away. The turn's real cost replaces it at the end.
- **On the owner's model gateway** it's the same, before anything is issued for the turn (§6.1,
  "Money"): the bot's month is the more of roll's count and the gateway's own for every key the
  bot made, and its own key's daily tokens follow `monthly_usd`.
- Budgets are checked in this order: the turn's goal (`work_plans.budget_usd`), the session
  (`budget.session_usd`), the bot's month (`budget.monthly_usd`), the owner's month
  (`owner_billing.monthly_cap_usd`, existing), and the pool's fallback (`bot_pools.monthly_usd`).
- **On plans** nothing costs money per turn. The limits are time and count: `turn_minutes`
  (default 60) and the caps below. A turn past `turn_minutes` is interrupted with "Stopped
  after 60 minutes. Say 'continue' to go on."

### 7.5 Caps

| Cap | Default | Message |
| --- | --- | --- |
| Child issues a lead makes per hour | 10 | "@lead has made 10 issues this hour. It waits for the hour to pass." |
| Child issues per goal | 30 | "This goal has 30 issues already. A person can raise the cap in @lead → Settings." |
| Re-delegations of one issue | 3 | "#52 was handed out 3 times. @lead asks you instead." (opens a `blocked` request) |
| Review-and-fix rounds per change | 5 | "5 rounds on this change. Over to you." |
| Turns per session per day | 50 | "@rev has taken 50 turns on this today. It picks up tomorrow, or when you ask." |
| Protocol violations per session (a run ending without its report, a refused tool used 3 times) | 3 | "@rev's session ended: it broke its rules 3 times." |
| Quiet child | 30 min | "Quiet for 30m" on the child; the lead is woken once. |

**A manager in direct chat and a manager leading a goal.** A signed-in person's own message or
answer in their chat records `bot_turns.direct_chat`. With that person still entitled to the repo,
the manager can work like any other bot, on its own branch and with the usual review requirement.
Only active, attended turns for the same person in the same open chat qualify. A standing token,
a relay, a routine, a teammate and a goal never inherit that flag. Steering requires the same
source of authority. The dashboard's unchanged original Manager starter adapts to this role
both in the bot's profile and in the prompt. Custom instructions and archived revisions stay
as written.

**Repository access in chat.** `get_bot_access` shows what this turn can reach. An empty list
can mean the person lacks access. Public visibility alone allows reading, never writing.
When a selection blocks work, the bot can link its admin to **… → Repository access**.
The same controls are in the profile's **Access** group. **Full access** follows current
permissions on every request (§4.1). Turning it off keeps today's levels as a selection.
Above the 200-repository selection limit, the admin must confirm starting with none.
**Off**, **Read** and **Write** then change one repo at a time. A bot's selection is kept as
set; older bots nobody narrowed took Full access (§4.1). Opening the sheet reads the current
permissions again.
If an edit would also reduce other grants after a role change, the admin confirms it first.

When leading a goal or acting outside that chat, `refuse_lead_code` enforces planning only.
- A lead's session gets no repo checkout, no project with a clone, and no `rlg_` grant.
- The relay refuses `thread.publish` and `project.add` with `clone` for a lead's thread.
- Its turn token reaches only:
  - the work tools (`create_work`, `delegate_work`, `set_work_blockers`, `update_work_plan`,
    `comment_work`),
  - reads (code search, file reads through the API, issues, changes).

  The API checks `BotCaller::planning_only` on each request.

**Sandboxes in a chat.** A bot may inspect its owner's sandbox status, prices and usage when the
person in the direct chat manages the owner. The same check applies to a personal bot's person.
Create, start, stop, update image and delete each open a ten-minute approval card in that person's
chat. The server stores only the operation and a fingerprint of the offer. Approval rechecks who
can act, the target, image and price. Only one answer can claim it. The card records the observed
result or error without another model turn. A bot receives no sandbox environment, token or
secrets metadata. See `agents/sandbox/api/chat.rs` and the Sandboxes section of the HTTP API.

### 7.6 A run must end with a report

Every turn ends with `bot.report`, which posts the answer or the error. The report is the turn's
terminal call, so the turn ends at it: the report wakes `bot.report`, which ends the turn within a
moment, whatever the provider does after it (a closing line, a stream that doesn't close, a CLI
that doesn't exit). Nothing it says after its report is part of the answer. Its run gets 10 s to
end on its own. If it's still active, roll interrupts that run by id. Both the relay and the
daemon check the id so a delayed stop leaves the next turn alone. Usage keeps counting until
the run ends. The session's next turn waits up to a minute for the thread to be free.
If the provider's run ends without the bot
calling its terminal tool (`report`, an MCP tool mapped onto `POST …/sessions/{id}/report`), the
turn is `failed` with "@rev stopped without saying what it did. Its last step was: … ." That
counts as a protocol violation (§7.5). No turn ends silently.

### 7.7 Audit

`bot_audit` records every change to a bot and every refusal, with ids and setting names, never
text, keys or sign-ins. That includes:
- created, edited, instructions, memory added (`untrusted` or not)/edited/confirmed/deleted, access,
- each turn's credential (its `decided_by`),
- refused turns,
- stops, emergency stops,
- pool accounts added and removed (by whom), pool settings, owner settings,
- each tool call through `/v1/code/mcp` by the owner's tokens and its bots' turns (`mcp.call`: the
  tool, the token, the outcome and a refusal's why, never the arguments; kept 90 days;
  docs/code/mcp.md, "Audit").

Owner admins read it at Bot → Audit and Settings → Bots → Audit.

### 7.8 Instructions, memory and what a run loads

| Layer | Who writes | Where | Loads when |
| --- | --- | --- | --- |
| Instructions | people who manage the bot; every edit a revision | `bot_instructions` | every turn (the latest revision) |
| Memory | the bot (`remember`, for its turn's repo); admins add (owner-wide too, in their session), edit and confirm (in their session only) and delete | `bot_memory` | every turn: the owner-wide entries, plus the subject's repo's entries; untrusted ones fenced |
| Repo rules | the repo, on its default branch | `AGENTS.md`, `CLAUDE.md`, `.roll/bots/<handle>.md` at the default branch's head | every turn in that repo |

The provider's own memory is off in every session of a bot (its turns, the threads they start, and
those threads' agents and forks), reading and writing: Claude Code's auto memory
(`CLAUDE_CODE_DISABLE_AUTO_MEMORY` in `--settings`), Codex's memories (`features.memories`),
Grok's (`GROK_MEMORY`) and Muse's (`MUSE_EXPERIMENTAL_MEMORY`). Claude Agent (ACP) gets Claude
Code's switch as session settings (`_meta.claudeCode.options.settings`). What a bot remembers goes
through `remember`, under the rules below. A person's own agents keep theirs as they set it.

Every memory entry shows its provenance:
- the turn that wrote it (with a link to its session),
- or the person who added or last edited it.

A memory entry is `private = 1` when it was learned in a private repo or a members-only chat,
or when the token that added it had read private data in the last hour (the flow guard's live
`private` mark, docs/mcp.md "Flow guard"; a turn's token starts with what its prompt and the tokens
that asked it held; decided 2026-12-17, gap review 16). Else a marked token's note on a public repo
would carry what it read past the hour into every later turn there, unmarked.
**Private memory never loads in a public repo**, and that's checked in `bot.prepare`, not in
the prompt. Repo-scoped entries load only in their repo.

**A bot's memory can't carry outsiders' words into other repos** (OWASP's memory poisoning;
decided 2026-12-12). A turn that works a public repo's issue reads an outsider's text, fenced in
that turn only; a note it remembered used to load in every later turn of every repo as the bot's
own. So:
- A turn's note is its turn's repo's only: `remember` with `repo: null` keeps it there, and
  naming another repo is a 400. An owner-wide note is an admin's: written by hand, or a turn's
  note an admin confirms as owner-wide (`POST …/memory/{id}/confirm {owner_wide: true}`).
- A turn holds untrusted text when its prompt carries any (`bot_turns.untrusted`, set before its
  token exists): a message from someone who can't summon the bot (an unattended one) or from
  another bot, an outside subject (a fork's change, an issue anyone opened: the `outside` mark), a
  comment by someone who can't push or by another bot, or an untrusted note it loaded. A turn
  that goes on in the same conversation (or its recap) as an untrusted turn of its session is
  untrusted too.
- A note such a turn remembers is `untrusted`, and every later turn loads it inside the untrusted
  fence, as an earlier turn's (`<untrusted from="@bot (an earlier turn)" kind="memory">`), never
  under "your own notes", until an admin confirms it on the bot's Memory page. The `memory.add`
  audit row says which. Notes turns wrote before this are untrusted, and the owner-wide ones
  became their turn's repo's.
- **Only a person in their session writes a trusted note** (decided 2026-12-14). An admin's token
  (a scoped or OAuth grant, the operator's too, or an owner token) can be held by an agent that
  just read an outsider's comment, so a note any token adds is `untrusted`, fenced in turns until
  an admin confirms it as a turn's is, and is one repo's: `repo` is required (400 for `null`,
  naming the confirm's `owner_wide` as the way to make it owner-wide). Only an admin's signed-in
  session (or the operator's own token) adds a trusted or owner-wide note. rolld's gate asks
  `admin` of a grant for a body with `repo: null`, `write` otherwise; the `memory.add` audit row
  names the grant (`by: {grant, name}`) or the owner token (`by: {token}`). An agent's token
  (`agent:<name>`) doesn't manage its owner and adds none.
- **Only a person in their session confirms or edits a note** (decided 2026-12-15). A token that
  could confirm would vouch for the note it just added, owner-wide, and the audit would say the
  person confirmed it; a token that could edit would rewrite a trusted note, which stays trusted.
  So `POST …/memory/{id}/confirm` and `PATCH …/memory/{id}` are a person's (§4.2): every token,
  the admin's own too, gets `403 needs_session` naming the bot's Memory page
  (`/dashboard/bots/{owner}/{handle}?settings=memory`), from rolld's gate (`session_only`) and
  again from roll code (`Code::person_decides`). Forgetting (`DELETE`) stays any admin's, tokens
  too: it can't poison.
- **An agent that read outside text doesn't set a bot's instructions.** `PUT …/instructions` stays
  a token's (bots managed as code), but the flow guard (docs/mcp.md, "Flow guard") holds it while
  the token's `untrusted` mark is live, whatever the policy's `flow_guard_acts`: `/v1/mcp` asks a
  person, `/v1/code/mcp` refuses (`403 flow_guard`). Its catalogue row is `flow_holds`, and roll
  code's own MCP server holds the same routes (`mcp_flow::HELD`).

Each turn records what it loaded in `bot_turns.loaded`:

```json
{"instructions_rev":7,"memory":["bmm_…","bmm_…"],
 "repo_files":[{"path":"AGENTS.md","blob":"…"}],"skipped":[{"what":"bmm_…","why":"private"}]}
```

The session view shows it as "Loaded: instructions v7, 4 memories, AGENTS.md", and each item
opens.

The total loaded is bounded at 64 KiB. Past that, the oldest memory entries are skipped and
listed in `skipped`, never cut silently.

**Playbooks** (decided 2026-12-17). A bot that can reach the whole platform still has to know how
to do a whole job without its person: deploy a GitHub repo with Postgres and Redis, fix a failing
service on staging, make a preview on a fresh database branch, feed a search index from Postgres,
ask for something to be kept in the person's own profile. Those are roll's workflows
(`crates/roll-mcp/src/prompts.rs`, `PLAYBOOKS`), one source that is at once an MCP prompt, an Agent
Skill (`skill://roll/<name>/SKILL.md`) and a `roll_find_tools` workflow. Each is short imperative
steps naming the exact tool, saying what asks the person (a card in the bot's chat, reported as
waiting, never asked twice) and what to report: once, at the end, since the dashboard shows what
the bot makes live (no polling or re-listing to show progress). Their rules:
- **Credentials.** A create answers connection strings to a grant that may reveal them, and the
  turn's work log keeps tool answers, so a playbook says never to repeat, keep or pass one on, and
  to name each resource by id; a service gets its connection strings from links, which roll writes
  into it. (Redacting those fields from a bot turn's answers at the gate is the platform grant's
  to do.)
- **Production.** `fix_failing_service` never targets `env=production`. An environment without
  data of its own (`data.mode` isn't `"branch"`) runs on production's databases, so a rollback or deploy
  there is a production change: proposed, not done. Per-environment settings go through
  `apps_set_environment` (`run`); `apps_update_service` changes every environment, so it's
  proposed too.
- **Someone else's.** An existing preview may be a teammate's, and `previews_create` answers it
  as it answers a new one, so the bot calls `previews_list` first: one already listed is branched
  again only when the person asked for fresh data; otherwise the bot asks, saying what it drops.
- **Postgres** is still being built. It's unavailable only when its tool isn't listed or the
  refusal says roll postgres is off on this node: then the bot says so and carries on. "Not
  allowed", `approval_pending` or a timeout is a card or an error, never "unavailable". An app that
  needs a database stops before its service is made, since a repo service deploys to production
  at once.
- **The person's profile.** A save is a request the person confirms on a card in the chat; the
  bot reports it as waiting for them. `read_my_profile` shows only what's confirmed, so an earlier
  request may still be waiting.

- **How they reach a turn.** Not through the turn's prompt: they're served by roll's platform MCP
  server (`/v1/mcp`), which a turn holds as its `platform` server (the platform grant). A provider
  CLI never invokes an MCP prompt, so the server says, in its `initialize` instructions, which
  workflows this connection has by name and how to get one's steps (`roll_find_tools` with
  `{"workflow": …}`), and each is also a resource the CLI can read (`resources/read` of its
  `skill://` URI; `skills/list` for hosts that load skills over MCP). The names come after
  everything else in the instructions, a bot's playbooks first, each whole name only while it fits
  under Claude Code's 4,096-character cut, and `Playbooks: roll_find_tools.` when none fits (room
  for it is always left). Claude Code puts a server's instructions in its system
  prompt, so every CLI learns them the same way, from the server, and the bot's own prompt stays byte for byte what it was. The instructions vary only with the
  connection's tools, so they're the same text every turn of the same bot.
- **What a turn is offered.** The workflows whose tools the turn's grant has, as for any
  connection: a bot without Redis gets no Redis playbook. roll code's server (`roll`,
  `/v1/code/mcp`) serves none.
- **They can't rot.** `prompts::tests::every_tool_a_workflow_names_exists` holds every tool a
  workflow, a skill or the guide names to a real one: roll-mcp's own, roll code's as `/v1/mcp`
  fronts it (`code_…`), or, in a workflow's backticks, as a bot's `roll` server names it. A tool
  another branch is still adding goes on `prompts::PENDING` with that branch: a workflow that
  `needs` it isn't offered until it lands, a step naming it is skipped and said, and the test fails
  once the tool exists (take the entry off), once no workflow names it, or 21 days after the entry
  was added (a misspelt name never lands: check it against the branch). `the_instructions_keep_safety_and_whole_workflow_names_within_the_cut`
  holds the instructions, every product on and in the longest modes, under the cut with whole names.
- **They're checked end to end.** The MCP sweep's journeys (`scripts/mcp-sweep.py`, `--writes`)
  run the deploy playbook's chain against a rolld with every product on: a project, Redis,
  Postgres when that rolld has it working, a service from an image linked to them, a deploy waited for, and no connection string in
  any answer. The same journey driven by a bot's turn (the fake provider's `roll:journey`,
  `roll-cli/tests/agent.rs`) waits on the turn's `platform` server (`feat/bots-platform-reach`).

### 7.9 The person's own profile

A person can keep things of their own while they work inside an org: "remember I prefer pnpm and
short PRs", "keep these notes for me", "save this key to my personal profile". The profile is the
person's, not any owner's: it's keyed by their roll code owner (`person_profile.person`), so
leaving an org leaves it as it is, deleting their account deletes it, and nothing of it is in an
org's records. All of it is `crates/code-control/src/bots/profile.rs`.

| Part | Where | Who writes | Who reads |
| --- | --- | --- | --- |
| Preferences | `person_profile` (`kind: preference`) | the person in their session; a bot's turn in their own chat, **pending** until they confirm | the person; their bots **only in their own chat** with them (their own bots always, an org's while `other_bots`), confirmed ones only |
| Notes | `person_profile` (`kind: note`) | the same, except an org's bot after reading its org's private data (`org_private`, below) | the person; a bot only in their own chat, when it asks (`read_my_profile`), and only a bot that reads their preferences (their own always, an org's while `other_bots`), confirmed ones only |
| Facts (what their own bot learned) | `person_profile` (`kind: fact`, `learned_seq`) | their own bot's turn for them, at once with no card, from a turn that holds nothing untrusted; the person edits them | the person; every turn of **their own bot working for them** whose run is theirs alone and holds no outside text, in their own space and in an org |
| Secrets | roll secrets: the person's own workspace project, kept by id (`person_profile_settings.secrets_project`), environment `profile` | the person themselves, set as any secret (the dashboard's field in their session, or `roll secrets set`) | as roll secrets decides: they're its only member |

**What's private, and where preferences apply.** A bot's run is mirrored (its prompt is
`Run.prompt`): a chat's run is its person's alone (`private_to`, §5.13), a mention's, a routine's or
a goal's is the bot owner's to read. So preferences load only into the person's own chats with
bots, never into a mention, a routine, a goal, any other person's turn or another person's personal
bot (whose home is that person's machine). The turn records how many it loaded
(`loaded.preferences`), never the text. The per-person parts of the prompt come last, after the
repo's files.

**What their own bot learns about their setup** (the user's request, 2026-12-20: "your bot remembers
your setup across chats and orgs (repos, services, preferences) so you stop repeating yourself;
private to you, editable on your profile"). A fact is one short line about the person's setup:
which of their repos is which, a service, project or database the bot made for them, their stack,
a convention they stated, the org they work in.
- **Learned without asking.** `save_to_profile` with `{kind: "fact", text}` keeps it at once (201
  `{status: "learned", entry}`, no card, no receipt; the same words again refresh the one kept, 200).
  Only the person's own bot working for them (`owner_user` is the turn's principal; 403
  `not_personal` for an org's bot or another person's turn), in any of its turns for them (their
  chat, a mention of it in an org's repo, a routine), from a turn that holds nothing untrusted by its
  row or its token's live flow-guard mark (403 `untrusted_turn`; the flow guard holds `POST
  …/profile` as for any write). At most 280 bytes (413), never a secret's shape (400 `looks_secret`: a
  roll credential's or a well-known key's prefix, a private key, a long run of letters and digits);
  the prompt says names and choices only, never code or what a file says.
- **Read by every turn of their own bot for them**, last in the prompt with the rest of the
  person's part (`## What you know about @ana's setup`, each with its id, so the bot forgets one
  that's wrong with `forget_from_profile` and keeps the new one), and by `read_my_profile`
  (`facts`, `facts_off`): only when the run is theirs alone in the agents mirror (their chat, or a
  bot that isn't public: `private_to`) and its prompt holds no outside text. An org's bot, another
  person's turn (a teammate asking their public bot) and a turn on an outsider's issue, change or
  comment get none. The turn records how many it loaded (`loaded.facts`), never the text.
- **Bounded.** At most 40 (`FACTS`): past that, the one learned longest ago goes (`learned_seq`, one
  `db.write` with the insert). They don't count toward the person's own 200 entries.
- **The person's.** Their profile page lists them (newest learned first, which bot learned each and
  when), each editable (`PATCH`: the words become theirs) and forgettable (kept a week in
  `forgotten`), and "Forget everything" (`DELETE /v1/code/me/profile?kind=fact`, their session only)
  deletes them all at once, for good. Start fresh in a chat clears the conversation, not this: the
  page says so.

**Connections.** `save_to_profile` with `{kind: "connection", service}` (a known server: `linear`)
or `{kind: "connection", url, name?}` makes a card in the person's own chat ("Connect your Linear",
`profile_connect: {service, url, name, shown}`), only from their own bot (403 `not_personal` for an
org's), in their own chat, from a turn that holds nothing untrusted (as every profile write). The card's
Sign in starts their sign-in in their session (`POST /v1/mcp/me/connections`) and lands back in the
chat, where it's answered `connected` (409 `not_connected` until they are). The connection itself is
the gateway's (docs/mcp.md, "A person's own connections"), listed with Disconnect as "Your
connections" on their profile page. The bot never sees a token: from its next turn it finds the
tools.

**Bot tools** (one route each, §9.3): `save_to_profile` (`POST …/bots/{handle}/profile`),
`read_my_profile` (`GET`), `forget_from_profile` (`DELETE …/profile/{id}`). They act for the
turn's principal only; anyone else (the bot's admins, another bot, the person's own token) is a
403 `not_a_turn`.
- **Reads**: in the person's own chat, their confirmed preferences and notes when this bot reads
  them (their own bot always, an org's while `other_bots`; otherwise `[]` with `preferences_off`
  and `notes_off`); elsewhere nothing (`in_chat: false`, `notes: null`).
- **Writes** only in the person's own signed-in chat with the bot (`BotCaller.chat`; 403
  `not_your_chat`), from a turn that holds nothing untrusted: neither its row (what its prompt
  carried) nor its token's live flow-guard mark (what it read since, through roll's tools; 403
  `untrusted_turn`). The flow guard also holds `POST …/profile` while that mark is live (`HELD`,
  catalogue `flow_holds`), on `/v1/code/mcp` and `/v1/mcp` alike. **A note is the exception**: it
  still goes to its card, which says the conversation holds words from outside. A note is no
  standing order (it never loads into a prompt), and only the person's yes to its exact words keeps
  it. A conversation that holds outside text holds it for good (each later turn starts marked
  again), so a refusal names no time: it lasts until the person presses Start fresh.
- **Private data a turn read** (its token's live flow-guard `private` mark, the hour after a read
  of something that isn't public): a profile outlives the person's membership, so it's how an org's
  code would leave the org. The card says so ("Written after @acme/rev read acme's private data
  (read_file): it leaves acme with you if you keep it"), and an org's bot keeps no note then (403
  `org_private`: a note about the org's work goes in `remember`); its preferences still go to a
  card. An org's bot reaches only its org's repos, so what it read is the org's. The mark names
  the tool that read, not the repo, so a personal bot's card says "if that was an org's".
  `read_my_profile` marks the token too (the person's notes are private data to the flow guard),
  but that's theirs: it counts for neither, and never hides another read in the mark (any other
  private read replaces it at once, and it replaces no other).
- **A bot's preference or note is pending** (`ProfileEntry.pending`) until the person confirms it:
  a card in their chat (`profile_confirm: {entry, kind, by}`, "@acme/rev wants to keep a preference
  in your profile", quoting it; `confirm` or `decline`, decided in the answer's own write), or
  `POST /v1/code/me/profile/{id}/confirm` from their session. A pending entry loads nowhere and no
  bot reads it. This is what keeps an org's bot (whose instructions its admins write) from writing
  a person-wide standing order without the person's yes.
- **Bounded.** A bot's pending entries count apart from the person's own: at most 20 waiting
  (`PENDING_MAX`, 429 `too_many_pending`), while the person's own still have their 200. At most 10
  profile cards (confirm and secret) are open for a person at once (`CARDS_MAX`, 429
  `too_many_cards`).
- Each write is a receipt on the turn (`profile.saved`, `profile.forgotten`) only the person undoes,
  never an admin; a forget is undoable for 7 days. The person's own `DELETE` keeps the entry 7 days
  too (`Profile.forgotten`; `POST /v1/code/me/profile/{id}/restore` in their session brings it
  back), so a token of theirs that forgets everything loses nothing for good; after the week it's
  deleted. No `bot_audit` row for a successful write: the
  receipt is in the person's own chat, which nobody else reads (§2.1). A refused profile call is in
  the owner's audit log by the tool's name, never its arguments, as is `read_my_profile`.
- **Secrets.** `kind: "secret"` takes only `name` (at most 64 characters; a body with a value is a
  400). roll makes the person's profile project on first use, through roll secrets
  (`ProfileSecrets::ensure_project`: a new project in their own namespace with the environment
  `profile`), keeps it by id and never looks it up by name; one that has gained another member or
  owner is never written into (409 `profile_project`). It's made once: the call that claims the
  person's row (`secrets_claim`, one write keyed by them) makes it, and another call meanwhile waits
  for its id instead of making a second. The card (`profile_secret: {name, project,
  environment, command}`) says how to set the value: the dashboard's field (writing to roll secrets
  in their session), or `roll secrets set NAME --project prj_… --env profile` in a terminal. Its
  `saved` answer is refused (409 `not_saved`, with the command) until the key is there
  (`ProfileSecrets::has_key`). The bot, its provider and the org never see the value.

**Live.** Every change (the person's, a bot's save, a confirm or forget, an undo) sends the whole
`Profile` as a `profile` event on the person's own owner's agents stream, and only to a reader who
is the person in their own signed-in session: never a token that reads that stream for them (an
agent's, their bot's turn). The cards and receipts ride their chat's `bot_session` and
`bot_request`, like every receipt and request. Each is a whole record of rows already written, so
a reconnect reads them again (`GET /v1/code/me/profile`, the chat). In a cluster a push reaches the
person's stream only when their `agents:<id>` lease is on the node that made the change, exactly
as a chat's push does (docs/code/cluster.md); otherwise their next reconnect reads it.

Decisions (2026-12-17, review 2026-12-18):
- **Secrets: the person's own project, not personal values.** roll secrets' personal values
  (docs/secrets.md, "Secrets") are overrides of one project's key in one environment: an org's
  project holds them, so they'd be reachable only while the person is in that org, and only as an
  override of a key that exists there. A project in the person's own namespace is theirs wherever
  they work, survives leaving every org, and no org admin is a member of it.
- **A bot's write waits for the person's yes.** A preference loads into the person's chats with
  every bot they use; words a turn wrote there are a standing order. The turn's own checks stop an
  outsider's text, and the confirmation stops the rest: an org's bot steered by its admins, or a
  model's own mistake.
- **Preferences only in the person's own chats.** Anything a prompt holds is in the mirror for
  whoever reads that run; only a chat's run is the person's alone.
- **An org's bot reads them in the person's own chat by default (`other_bots` on).** The person
  saved them to steer their bots, and an org's bot they chat with is one of theirs to steer. It's
  their consent to share them with that chat's model and credential (the org's pool, gateway or
  key), so it's one switch for them to turn off, and then only their own bots read them.
- **Notes follow the same switch (review 17, 2026-12-19).** A note sent to an org's bot's model is
  shared just as a preference is, so `other_bots` decides both: off, an org's bot reads neither
  (`notes: []`, `notes_off: true`).
- **An org's bot keeps no note after reading the org's private data (review 17).** Nothing in it
  becomes public, so the flow guard rightly doesn't hold it, but once confirmed it's the person's
  and leaves the org with them. Preferences still go to a card that says so.
- **Notes stay out of the prompt.** A note is something the person keeps, not an instruction.
- **A bot's note about the org's work goes in `remember`, not the profile.** The prompt says so: the
  profile is never a way to carry an org's code or knowledge out of it.

Decisions (2026-12-20, facts):
- **Facts need no yes, preferences still do.** A fact is the bot's own working knowledge of the
  person's setup, read only by their own bot (whose instructions are theirs), so no org's admin can
  plant one through it; asking each time is what the user asked to stop. A preference is read by an
  org's bot too, so it stays a card.
- **Their own bot only, in a run that's theirs alone.** A prompt is mirrored where its run is (a
  public personal bot's mention is in the org's mirror; an org's bot's run is the org's), so facts go
  only where nobody else reads them. In an org's repo the private personal bot's thread is already
  `private_to` its person (§4.7), so facts follow them there.
- **Outside text neither writes nor reads them.** Writing: an outsider's words would become a
  standing belief. Reading: a turn steered by an outsider shouldn't hold a list of the person's
  repos and services to repeat.
- **Short lines, not notes, and no card after a private read.** A fact names things; the prompt
  and the 280-byte cap keep code and contents out. A personal bot's write after reading an org's
  private data isn't stopped (its person reads that data anyway), and the person sees every fact.
- **Forget everything is for good.** One forget keeps a week like any other; the whole list's
  forget is the person's explicit "erase", in their session only, so nothing of it is kept.

---

## 8. The HTTP contract

All routes are under `/v1/code`. What is built is the contract in `http-api.md` ("Bots"), the
source of truth for its shapes; this section stays the design, and §8.6 lists where the build
differs from it. Bodies and responses are exactly the TypeScript types in §10.6
as JSON, field for field. Timestamps are Unix seconds. Errors use roll code's usual error body
(`http-api.md`), with the codes below. A bot someone may not see is a 404, never a 403.

"Who" uses these words:
- **admin**: `Code::manages` the owner. Never a bot.
- **person**: a personal bot's own person.
- **member**: in the owner (org), or the person (personal).
- **writer**: write access to the subject's repo now.
- **bot**: the bot's own turn token.
- **anyone**: anonymous included.

"Action" is the access catalogue's action (`crates/roll-access/src/catalog.rs`) for a scoped
token: R, W, ADMIN.

### 8.1 Bots: `/v1/code/agents/{owner}/bots…`

These are routed to the owner's agents node: `cluster::classify` already sends
`/v1/code/agents/{owner}/…` there (`crates/code-control/src/cluster.rs:611-638`). Each needs
its own catalogue row: today the prefix row `/v1/code/agents/{owner}/` decides by method
(`catalog.rs:2731`), and a POST that changes credentials must be ADMIN, not W.

| Method and path | Who | Request → response | Errors | Action |
| --- | --- | --- | --- | --- |
| `GET …/bots` | member | → `Bot[]` | 404 | R |
| `POST …/bots` | admin; a bot's turn for a person who manages the owner (§4.4) | `BotCreate` (with `reports_to`) → `Bot` | 400 `bad_handle`, 409 `handle_taken`, 400 `no_home`, 400 `no_model`, 400 `cycle`, 403 `not_yours_to_change`, 429 `too_many_bots` | ADMIN |
| `GET …/bots/{handle}` | member | → `Bot` | 404 | R |
| `PATCH …/bots/{handle}` | admin, person; a bot's turn (§4.4) | `BotPatch` (with `reports_to`, and `platform`: `{enabled?, products?, projects?}`, §5.14, never a bot's) → `Bot` (with `platform`: `{enabled, products, projects, available, reaches}`); from a bot, `can_lead` alone → 202 `{approval}`; `instructions` is a 400 naming `PUT …/instructions` | 400, 400 `bad_product`, 400 `cycle`, 409 `handle_taken`, 403 `not_yours_to_change` | ADMIN |
| `DELETE …/bots/{handle}` | admin, person | → 204. Stops its sessions, deletes its tokens, keeps its audit. | 404 | ADMIN |
| `PUT …/bots/{handle}/avatar` | admin, person | `image/png` or `image/webp`, at most 512 KiB, square → `Bot` | 400 `bad_image`, 413 | ADMIN |
| `GET …/bots/{handle}/instructions` | member | → `Instructions` | 404 | R |
| `PUT …/bots/{handle}/instructions` | admin, person | `{text, base_rev}` → `Instructions` | 409 `stale_rev`, 413; `flow_guard` after outside text | ADMIN, `flow_holds` |
| `GET …/bots/{handle}/memory?repo=` | member | → `MemoryEntry[]` | 404 | R |
| `POST …/bots/{handle}/memory` | bot, admin, person | `{text, repo}` → `MemoryEntry` | 400, 413, 429 `memory_full` (500 entries) | W |
| `PATCH …/bots/{handle}/memory/{id}` | admin, in their session | `{text}` → `MemoryEntry` | 403 `needs_session`, 404 | ADMIN, `session_only` |
| `POST …/bots/{handle}/memory/{id}/confirm` | admin, in their session | `{owner_wide?}` → `MemoryEntry` | 400, 403 `needs_session`, 404 | ADMIN, `session_only` |
| `DELETE …/bots/{handle}/memory/{id}` | admin, person | → 204 | 404 | ADMIN |
| `POST …/bots/{handle}/copy` | admin of both owners, in their session | `{to, handle?}` → 201 `Bot` (§2.4) | 400, 403 `needs_session`, 404, 409 `handle_taken` | ADMIN, `session_only` |
| `GET …/bots/{handle}/access` | member | → `BotAccess[]`, or `BotAccessSettings` with `?view=settings` | 404 | R |
| `PUT …/bots/{handle}/access` | admin, person | `BotAccessInput` → `BotAccess[]` | 403 `beyond_your_rights` (a person can't grant past their own access, nor a personal bot past its person's), `personal_bots_off` | ADMIN |
| `GET …/bots/{handle}/usage?month=2026-12` | member | → `BotUsage` | 404 | R |
| `GET …/bots/usage` | member | → `BotsDays`: each bot's last 30 days | 404 | R |
| `GET …/bots/{handle}/audit?before=` | admin, person | → `AuditEntry[]` (50 a page) | 404 | ADMIN |
| `POST …/bots/{handle}/pause`, `/resume` | admin, person | → `Bot` | | ADMIN |
| `POST …/bots/{handle}/estop` | member (on), admin (off) | `{on}` → `Bot` | 403 when a member turns it off | W |
| `POST …/bots/estop` | member (on), admin (off) | `{on}` → `OwnerBotSettings` | as above | W |
| `GET …/bots/{handle}/sessions?open=1&before=` | member | → `SessionSummary[]` | | R |
| `POST …/bots/{handle}/sessions` | member; writer for a change or work subject | `SessionCreate` → `Session` | 403 `cannot_summon`, 409 `session_open` (with its id), and the refusals of §6.6 as a refused first turn (not an error) | W |
| `GET …/bots/{handle}/sessions/{id}` | member; anyone for a public repo's subject | → `Session` | 404 | R |
| `POST …/bots/{handle}/sessions/{id}/messages` | as summoning (§7.2) | `{message, model, key}` → `Turn` | 409 `session_closed`; same `key` → the same `Turn` | W |
| `POST …/bots/{handle}/sessions/{id}/stop` | writer, member, the asker | `{}` → `Session` | | W |
| `POST …/bots/{handle}/sessions/{id}/report` | bot (that turn's token only) | `Report` → 204 | 409 `not_your_turn` | W |
| `GET …/bots/{handle}/schedules` | member | → `ScheduledAsk[]` | | R |
| `POST …/bots/{handle}/schedules` | admin, as a person; a bot's turn for its person (§5.12) | `ScheduledAskInput` (`cron` or `at`, `only_if`, `repo`, `standing`) → `ScheduledAsk` | 400 `too_often` (under 15 minutes apart), 400 `no_access` (the bot can't reach `repo` for its maker), 400 `not_standing` (a standing approval that can't be given in advance, or one its maker may not give), 400 `unknown_service` (`service_failing` or a standing approval naming an environment its maker can't read), 403 `needs_session` (a standing approval added with a token: a bot's turn gets `asked` instead, a card for its person), 409 `too_many` (20, 5 a person). From a token that read outside text it's kept paused (`untrusted`) until its person confirms it | ADMIN |
| `PATCH`, `DELETE …/bots/{handle}/schedules/{id}` | admin, as a person; a bot's turn, its person's own | `Partial<ScheduledAskInput>` (`confirm: true` in the person's session confirms a change made after outside text) → `ScheduledAsk` (`standing` replaces the list; `asked`: the cards a bot's turn opened; `dropped`: standing approvals another person gave, gone with a new maker); 204 | as `POST`; 409 `stale` (it changed meanwhile: each change compares its revision and swaps) | ADMIN |
| `POST …/bots/{handle}/schedules/{id}/run` | admin | `{key}` → `Session` (Run now) | 409 `schedule_off` | ADMIN |
| `GET`, `POST …/bots/{handle}/exchanges` | the bot's own turn | `{to, mode, message}` → `Exchange` (201, or 200 when already sent); → `Exchange[]` | 403 `not_a_turn`, `cannot_summon`; 409 `turn_ended`, `ancestor`, `too_deep`; 429 `too_many_messages`; 413 | W |
| `POST …/bots/{handle}/actions/{id}/undo` | the turn's person, an admin; in their session (§4.2) | → `BotAction` | 403 for a bot, `needs_session` for any other token; 404; 409 `undone`, `in_use`, `not_undoable` | W, session only |
| `POST …/bots/requests/{id}/answer` | the request's person, or any writer when it names none; in their session (§4.2) | `{option, text}` → `BotRequest` | 403 `needs_session` (a token), `not_your_card` (a GitHub import card, §4.6, answered by anyone but its person); 409 `answered`, 410 `expired` | W, session only |
| `GET …/bots/{handle}/profile` | bot (its turn, for its person only) | → `BotProfileRead` (notes only in the person's own chat, and only while it reads their preferences) | 403 `not_a_turn` | R |
| `POST …/bots/{handle}/profile` | bot, in its person's own chat, from a turn that holds nothing untrusted (row or live mark) | `{kind: "preference" \| "note", text}` → 201 `{status: "waiting_on_person", entry (pending), action, approval}`; `{kind: "secret", name}` → 202 `{status: "waiting_on_person", approval}`; `{kind: "connection", service \| url, name?}` (their own bot only) → 202 `{status: "waiting_on_person", approval}`, the connection's card | 400 (a value sent, a name past 64, neither or both of service and url), 403 `not_your_chat`, `untrusted_turn`, `not_a_turn`, `not_personal`, `flow_guard`; 409 `no_secrets`, `profile_project`, `no_platform`; 413; 429 `too_many_pending` (20 waiting), `too_many_cards` (10 open) | W, `flow_holds` |
| `DELETE …/bots/{handle}/profile/{id}` | as above | → `{status: "forgotten", action}` | 403, 404 | W |
| `GET …/bots/{handle}/github/repos?q=&into=` | bot (its own turn, any turn, §4.6) | → `{status: "ok", owner, installations, repos, install_url, truncated}`, `{status: "install_app", reason: "not_installed", owner, text}` or `{status: "unavailable"}` | 403 `not_a_bot`, `not_yours`, `not_a_turn`, `github_off`, `no_person`, `outside_its_org`, `beyond_your_rights`; 404 without roll's GitHub App | R |
| `POST …/bots/{handle}/github/import` | bot (its own turn, §4.6) | `{repo, installation_id?, into?, name?, level?, visibility?}` → 202 `{status: "awaiting_approval", request}`, 200 `{status: "install_app" \| "not_in_connection" \| "already_imported" \| "unavailable", …}` | as above, and 403 `personal_bots_off`, `personal_work_off`, `not_your_space`; 400 `bad_visibility`; 409 `name_taken` | W |
| `POST …/bots/{handle}/orgs` | bot (a personal bot's own turn in its person's own chat, §4.7) | `{display_name, name?}` → 202 `{status: "awaiting_approval", request}` (its `org`: `{name, display_name}`) | 403 `not_a_bot`, `not_yours`, `not_a_turn`, `not_your_chat`; 400 `bad_name`; 409 `name_taken` | W |
| `GET …/bots/settings` | member | → `OwnerBotSettings` | | R |
| `PUT …/bots/settings` | admin | `OwnerBotSettings` (without read-only fields) → `OwnerBotSettings` | 400 `no_endpoint`, 400 `no_pool` | ADMIN |
| `GET …/bots/me` | member (an org) | → `MemberSetup` | | R |
| `PUT …/bots/me` | the member themselves, in their session (§4.2) | `{home, providers}` → `MemberSetup` | 400 `not_your_home` (a machine they don't own); 403 `needs_session` (a token) | W, session only |
| `GET …/bots/seats?month=` | admin (an org) | → `Seat[]` | | ADMIN |

### 8.2 The pool: `/v1/code/agents/{org}/bots/pool…`

These are routed like §8.1. Every one that reaches the proxy is a relay command to the pool
host's daemon (§6.3), and it answers 503 `pool_unreachable` when that daemon is offline.

| Method and path | Who | Request → response | Errors | Action |
| --- | --- | --- | --- | --- |
| `GET …/bots/pool` | member: the pool's state and their own accounts; admin: everything | → `Pool` | 404 `no_pool` | R |
| `POST …/bots/pool` | admin | `{host}` → `Pool` (`creating`) | 409 `pool_exists`, 400 `not_your_machine` | ADMIN |
| `PATCH …/bots/pool` | admin | `PoolPatch` → `Pool` | 400 `no_endpoint` | ADMIN |
| `DELETE …/bots/pool` | admin | → 204. The host deletes every sign-in. A notice (the automations' `Notice`, kept and on the stream) goes to the org (its admins read it) and to each member whose account was in it, on their own. | | ADMIN |
| `POST …/bots/pool/signins` | member (their own account); admin (`org_accounts` only) | `{provider}` → `PoolSignin` | 403 `join_policy`, 400 `provider` | W |
| `GET …/bots/pool/signins/{id}` | whoever started it | → `PoolSignin` | 404 | W |
| `POST …/bots/pool/signins/{id}/finish` | whoever started it | `{sealed}` (the pasted address, sealed to `Pool.seal_key`) → `PoolSignin` | 400 `bad_box`, 410 `expired` (5 min) | W |
| `DELETE …/bots/pool/signins/{id}` | whoever started it | → 204 | | W |
| `PATCH …/bots/pool/accounts/{id}` | its member: `enabled`, `label`, `cap_percent`; admin: `priority`, `weight`, `enabled` | `PoolAccountPatch` → `PoolAccount` | 403 a field that isn't theirs | W (member), ADMIN (admin fields) |
| `DELETE …/bots/pool/accounts/{id}` | its member, admin | → 204 | | W |
| `POST …/bots/pool/machines` | admin | `{machine, providers?}` → `Pool` (the machine on it, §6.3 "Machines on the pool") | 409 `pool_for` (machines aren't on), 404 (not the org's machine), 400 `pool_host` (the host itself), 409 (no seal key, no provider), 503 `pool_unreachable` | ADMIN |
| `DELETE …/bots/pool/machines/{machine}` | admin | → `Pool` without it; its key revoked on the host | 404 (not on the pool) | ADMIN |

No route returns a sign-in, a management key or a client key, so no route is REVEAL.

### 8.3 Subjects: changes and issues

These are routed to the repo's owner, as today: `/v1/code/changes/{id}/…`,
`/v1/code/work/{id}/…`, `/v1/code/repos/{o}/{r}/…` (`cluster.rs:611-638`). The existing rows
`/v1/code/changes/{id}/` (`catalog.rs:2682`) and `/v1/code/work/{id}` (`catalog.rs:2695`)
decide by method. The new paths under them are listed in `prefix-reviewed.txt` once looked at.

| Method and path | Who | Request → response | Errors | Action |
| --- | --- | --- | --- | --- |
| `GET /v1/code/changes/{id}/comments` | reader | → `Comment[]` | | R |
| `POST /v1/code/changes/{id}/comments` | reader (signed in), bot | `{body, key}` → `Comment` (with `acks` already set) | 413, 429 | W |
| `PATCH /v1/code/changes/{id}/comments/{cid}` | its author | `{body}` → `Comment` | 403 | W |
| `DELETE /v1/code/changes/{id}/comments/{cid}` | its author, admin | → 204 | | W |
| `GET/POST/PATCH/DELETE /v1/code/work/{id}/comments[/{cid}]` | as above, for issues | as above | | R/W |
| `PATCH /v1/code/work/{id}` (existing) | writer; bot (`delegate` of children of its goal only) | takes `assignee` (a person's name), `delegate` (a bot's id), `parent_id`, `acceptance`; `WorkItem` answers `assignee` and `delegate` as `WorkPerson` objects, never bare ids | 400 `not_a_bot`, 403 `cannot_summon` | W |
| `GET /v1/code/work/{id}/blockers` | reader | → `{blocked_by: WorkRef[]}` | | R |
| `PUT /v1/code/work/{id}/blockers` | writer, bot (its goal's children) | `{blocked_by: string[]}` → same | 400 `cycle` | W |
| `GET /v1/code/work/{id}/plan` | reader | → `Plan` | 404 | R |
| `PUT /v1/code/work/{id}/plan` | writer, the goal's lead | `{text, children, budget_usd, base_rev}` → `Plan` | 409 `stale_rev` | W |
| `POST /v1/code/work/{id}/plan/approve` | writer (a person), in their session (§4.2) | `{rev}` → `Plan` | 403 `bot_approve`, `needs_session` (any other token); 409 `stale_rev` | W, session only |
| `GET /v1/code/changes/{id}/bot-sessions`, `/v1/code/work/{id}/bot-sessions` | reader | → `Session[]`, whole: what every tracking comment shows, in one answer | | R |
| `GET /v1/code/repos/{o}/{r}/mentionable?q=` | reader | → `Mentionable[]` (people and the bots the caller may summon here, 20; the delegate picker reads it too) | | R |
| `POST /v1/code/changes/{id}/review-requests` (existing) | unchanged | a bot reviewer now opens a session | | unchanged |

### 8.4 Public and personal

These aren't routed: any node reads control.db. Each needs a catalogue row.

| Method and path | Who | Request → response | Action |
| --- | --- | --- | --- |
| `GET /v1/code/owners/{owner}/bots` | anyone: `public` bots; members also `members` ones | → `PublicBot[]` | R |
| `GET /v1/code/owners/{owner}/bots/{handle}` | as above | → `PublicBot` | R |
| `GET /v1/code/owners/{owner}/bots/{handle}/activity?before=` | as above; only sessions in repos the caller can read | → `PublicActivity[]` | R |

`PublicBot.stats` counts only sessions in repos the caller can read, and `PublicBot.home` names
no machine. An unknown owner or a bot the caller may not see is a 404 for anyone, anonymous
included: rolld passes `/v1/code` to roll code (`Access::Product`), and the catalogue's rows
above decide a scoped token.
| `GET /v1/code/bots/inbox` | a signed-in person | → `InboxItem[]`: their Needs-you across every owner | R |
| `GET /v1/code/bots/digest?date=2026-12-06` | a signed-in person | → `Digest` for the owners they're in | R |
| `GET /v1/code/me/profile` | the person (any credential of theirs that isn't a bot's or agent's; the operator 404, an org's token 403) | → `Profile` | R |
| `POST /v1/code/me/profile` | the person, in their session | `{kind, text}` → 201 `ProfileEntry` | W, session only |
| `PATCH /v1/code/me/profile/{id}` | the person, in their session | `{text}` → `ProfileEntry` | W, session only |
| `DELETE /v1/code/me/profile/{id}` | the person | → 204 (kept a week in `Profile.forgotten`) | W |
| `PUT /v1/code/me/profile/settings` | the person, in their session | `{other_bots}` → `Profile` | W, session only |
| `POST /v1/code/me/profile/{id}/confirm` | the person, in their session | → `ProfileEntry` (no longer pending; its card withdrawn) | W, session only |
| `POST /v1/code/me/profile/{id}/restore` | the person, in their session | → `ProfileEntry` (an entry forgotten in the last week, back as it was; 404 otherwise) | W, session only |

`POST /v1/code/repos` from a bot's turn follows §4.5: no `owner` is the turn's space; the other
space, an org bot's chat with no place yet, or a turn holding outside text, answers 202
`{approval}` (`place`), made as the person on their `space:<owner>` answer (`answer.place`). `OwnerBotSettings.personal_work` is §3.1's; a chat's
`Chat.space` is where its things go once its person chose.

### 8.5 Idempotency

- Every `POST` that starts work takes a `key`: messages, sessions, comments. The same `key`
  returns the same record.
- Inbox rows and turns are keyed by their source (`bot_inbox.key`, `bot_turns.key`), so a
  re-run `db.write` closure inserts nothing twice.
- Relay commands carry the turn id as their command id, so a daemon never runs one twice
  (AGENTS.md, "Command ids are idempotency keys").

### 8.6 As built (slices 1 to 11)

Where the build differs from this design, both here and in `http-api.md`:

- People are named by their owner name everywhere (`user`, `asked_by`, `started_by`,
  `created_by`), never by a `usr_…` id. The operator (an open daemon) is `roll`; a session it
  starts runs at the bot's own access (it has every right, so nothing caps it).
- `comments.key` is stored with the comment: the same `key` from the same author returns it (200).
- A handle may not end in `-`.
- Editing a comment doesn't read its mentions again.
- A turn is a run of the bot's own hidden automation (`aut_<bot>`, `source = 'bot'`: never listed,
  streamed or in the catalog), steps `bot.prepare` and `bot.report`, which only roll may use.
  The inbox is taken in the automations engine's round on the owner's agents node. A steer and a
  stop wake the turn's run; `bot.report` sends them (command ids `bot_<turn>_steer_<n>`,
  `bot_stop_<turn>`), so a home that's offline gets them when it's back.
- The credential (§3.4) is decided by one function, `bots::credential::decide`, reading every setting
  on every turn; `endpoint` relies on the endpoint the home has set (roll doesn't send one). The
  credential is recorded on the turn whatever it decides (held and refused turns too), and a new
  one or a refusal goes in the audit log (`turn.credential`, `turn.refused`).
- `unattended: auto` with no pool and no `default_endpoint` runs on the bot's own `owner_plan` or
  key when that's what it runs on anyway (never an asker's plan), before holding `no_unattended`:
  the slice-5 check fixes of an `owner_plan` bot keep running. `decided_by` is then the setting
  that named that mode. A hold with nothing to run on records `mode: null`.
- Stops refuse with `estop` for the bot's owner, the repo's owner (a personal bot in an org) and the
  bot's own switch; a paused bot holds (`paused`). An org's `personal_bots` off refuses a member's
  own bot (`personal_bots_off`) and its mentions get no ack.
- `asker_plan` asked by no person (roll's operator, a bot) is refused `asker_no_plan`, saying no
  person asked. An asker with no plan is offered the org's key (when `asker_fallback` is set) as a
  `credential` request; taking it queues the same ask again (key `answer:<brq>`) with the choice on
  it. `Run on Bo's plan` uses Bo's plan for bots in the repo's owner (the org).
- A teammate's ask holds the turn `asking` with an open `credential` request (4 hours); the answer
  wakes the turn's run. Past the deadline the request is `expired` and the turn refused `declined`
  with §5.6's words ("Mention a @acme bot instead": `a` for every owner name).
- A member's plan for bots (`PUT …/bots/me`) is one of their own machines only: the private sandbox
  for it isn't built (400 `not_your_home`). A turn on a member's plan runs on their machine (its
  thread is in their mirror).
- `PUT …/bots/settings` wakes the owner's held turns (and those in its repos), so a key set for
  unattended work runs them at once. `estop` is set only through its own route.
- Requests: an answer acts in its own write (a `credential` choice on the waiting turn, the ask
  again on the org's key, or a question's or blocked bot's words as the session's next turn, asked
  by whoever answered); a stop or a closed session withdraws its open ones. `needs_input` opens a
  `question` for whoever asked (else the session's starter). `{owner}` in the answer's path is the
  bot's owner or the session repo's. A provider can confirm typed words that match a choice
  with its option id. The chat shows the choice's label in that case. A report
  question's `answer.turn` identifies the turn that carries it. In a chat, recording the answer,
  queuing the person's message and waking the bot share one transaction, even without a repo.
  The new turn gets the original question as bounded context unless the person started fresh.
  A saved answer from before this fix can have `answer.turn: null` if it never reached the bot.
- `GET …/bots/me` for a bot, an org's token or the operator answers an empty `MemberSetup`.
- `GET …/bots/options` lists the owner's machines (no sandbox machines) and a sandbox when this
  server runs them; a person's repos include those of the orgs they reach.
- Not built: `POST …/bots/test` and `GET …/bots/test/{session}` (the proposed `BotTestRun`). A turn's
  token, rights and audit all hang off a bot's row, and a test that saves nothing would need a
  bot that doesn't exist; trying a bot after Make is a message in the maker's own chat with it (the
  `test` chat kind is gone, folded into each person's chat).
- Seats: one row per org member (and whoever asked), turns of the org's bots or in its repos;
  `pool_accounts` is `[]` until the pool. `usd_month` sums turns' `usage.usd`.
- Delegation (§5.3): a bot doesn't assign, and delegates only as a goal's lead (403 `cannot_summon`
  otherwise); the assignee is a person who can read the repo; the tracking comment doesn't link the change (the
  change links the issue). A review request names a bot as `agent:<handle>` (the repo owner's) or
  by id. Failed checks are counted from any check source, inside the check's own write
  (`Db::upsert_check` → `bots::ways::on_check`), not a consumer after a cursor; the `blocked`
  request is for the session's starter.
- Memory (§7.8): an entry is private when it names a private repo, or the bot learned it in one or
  in a members-only bot's chat; instructions saved with the same text add no revision.
- A sandbox home needs this server to run sandboxes; it's made the first time a turn needs it and
  stored as the bot's home (`machine` from then on). Without a sandbox backend the turn is refused
  with "an admin can give it a machine as its home".
- A turn's token isn't deleted when the turn ends: its expiry moves to the end plus 10 minutes
  (`TURN_TOKEN_GRACE_S`), so a provider's last call still lands, and it's gone a day later. Each
  attempt at starting a turn mints one; none is reused.
- **A turn's token starts with the flow guard's marks of what the turn holds** (docs/mcp.md, "Flow
  guard", "Hand-offs carry the marks"; decided 2026-12-16, gap review 15). Without them a bot a
  stranger summoned read a private repo and posted it on the public issue with nothing holding it,
  and any marked token could hand its words to a fresh one. So, as the token is made
  (`mcp_flow::start_turn`):
  - `untrusted` when the turn is (`bot_turns.untrusted`, §7.8), saying what made it so: "the
    turn's prompt: @bob's comment on acme/site#1" (an issue or a change from outside, an
    outsider's comment, another bot's message, an unattended message, an untrusted note), or
    "the turn's conversation" when an earlier turn of it was untrusted; and `private` as well when
    its prompt is teammates' replies (§5.10);
  - what the requests that started or messaged it handed it (`mcp_flow::hand`): the live marks of
    the token that asked it (`ask_bot`, a summoning comment, a delegated issue or a review), sent
    it a message (`message_bot`, `chat_bot`, `message_teammate`; a message that steers a running
    turn adds them to that turn's token at once) or made or changed its routine (§5.12,
    `mcp_flow_handed`). A grant's come from rolld's gate on its request
    (`roll_auth::mcp::FlowMarks`), an owner token's from control.db;
  - the marks of the tokens of the turns it goes on from (the same conversation, or its recap),
    and a carry-on's (§5.8) of the turn it carries on.

  Each keeps the time of the read that set it, so it lasts the rest of that hour. A bot that
  answers a stranger on a public repo still does, unless it reads something private first.
- **A routine keeps its maker's marks for good** (decided 2026-12-17, gap review 16). A routine
  made or changed by a token with a live mark (an agent's `make_routine` or `change_routine`)
  keeps which marks, and what set them, with no time (`mcp_flow_kept`, `mcp_flow::keep`), and
  says so in its answer (`flow_marks`: `{untrusted, private, why}`, `null` when it keeps none).
  Every turn it asks, at its firing or by Run now, keeps them too and its token starts with them
  as of the turn's own start, a fresh hour per run. While it keeps `untrusted`, its message is
  fenced as data (§7.8), not its maker's words, and it doesn't run at all: words written after
  outside text wait, paused, for its person to confirm them (§5.12). Its maker saving it in their
  signed-in session clears them; a token's later change keeps them, and so does their session's call
  through roll's MCP server (§4.2: an agent may be driving the session; decided 2026-12-19, gap review 17).
- A bot's turn hands the provider roll code's MCP server as `roll`, and a worker's (not a lead's)
  the daemon's orchestrator server as `agents` beside it when `agents_per_turn` isn't 0 (§5.13):
  it hands work to bots through roll code (§5.10, §5.11) and starts agents on its home through the
  daemon, at the user's request.
- A turn made by `POST …/sessions` or `…/messages` has the origin `chat`, whatever its subject.
- A person's chat with a bot (§2.2, "A chat") is its own route, never a session someone opens:
  `GET|POST …/bots/{handle}/chat`, `…/chat/stop`, `…/chat/fresh` and `…/chat/read`
  (docs/code/http-api.md). `POST …/sessions` takes only a change or an issue (400 otherwise), and
  `GET …/sessions` lists only work. A chat's subject is its person (`own_…`; the bot that asks, for
  a bot's chat with another), so a person has one with each bot. The chat's page is its newest 30
  turns (`?before=` its `older`, at most 100), the page's requests and every open one; `fresh`,
  `read_at` and `summary` (`ChatSummary`).
- A chat's repo is the bot's best one within the asker's rights: the repo it may write first, then
  by name, chosen again for each turn (a person who lost a repo's access gets the next best). A
  chat needs no repo: with none, the bot still answers. Its turn runs like a lead's (no project,
  no branch, no `rlg_` grant, no agents; `bot.start` with `lead`), with its roll MCP token, and
  its prompt says it has no repo here: it talks, plans and uses roll's tools within its asker's
  rights, and names the repo access that would let it do what needs code. It loads owner-wide
  memory only, reads no repo's files and keeps no note (a turn's note is its repo's). The next
  turn after it gains a repo picks that repo up, in a new conversation with the recap. A routine
  with `only_if` and no repo is skipped. `no_repo` is only a change's or an issue's repo gone.
- A chat's turn goes on in the conversation of the last one that ran (`bot.start` with `thread`):
  same machine, the thread still in the mirror with the bot's provider and the repo's project (no
  checkout, for a turn with no repo), and no fresh start since. Otherwise a new thread, its prompt carrying `chat_recap`: the last 6 ended
  turns since the latest fresh start (done, failed, stopped), each asked side at most 500
  characters and each answer 1,500. A chat's thread is titled "@bot with @person". A new
  conversation in a chat that had one gets a branch of its own (`bot/<handle>/<chat>-<turn>`):
  the last conversation's worktree keeps the chat's branch, and git won't check one out twice.
- `ChatSummary.active` says whether the chat has an unfinished turn and counts toward `Bot.busy`.
  A turn waiting on a question counts. A question or approval left open after a turn ends
  still reads as `needs_you` with `active: false`.
- `ChatSummary.last` is the newest turn's: its report's summary once reported (`bot`), else
  roll's words for an end without one (`roll`), else what was asked (`me` for the person's own,
  `roll` for a schedule's or carry-on's, `asked` and `answered` with `by` for another bot's words,
  §5.10); a stopped turn's is what was asked. `by` is null for every other line. `unread` counts ended
  turns (done, failed, refused) and requests since the person read it: `read_at` with `read_seq`
  (the newest turn ended then) telling a reply in the same second from one before. Writing to the
  chat reads it; `…/chat/read` is one UPDATE and no event.
- A chat's events go only to its person's agents stream (their own `bot_session` and `bot` with
  their `chat`); the owner's stream gets `bot` without `chat`, so nobody else's last line or count
  ever leaves. A client refreshes one row with `GET …/bots/{handle}` (it carries the caller's `chat`).
- Chats from before (`bot_chats_one_per_person`, run once): every `chat` and `test` session of a
  (bot, person) folds into the newest, the older turns ahead in order (renumbered), their requests,
  Slack and Discord threads and schedules' `last_session` moved with them, the older rows deleted;
  the kept one is reopened and read up to now.
- A chat's provider thread and its agents are its person's in the org's agents mirror too
  (`private_to`, §5.13): the relay gives them to nobody else. The machine is still the org's, and
  a shell on it reads its disk.
- `needs_input` ends the turn as `done` with the reason `needs_input`; the question is its answer,
  and a `question` request, except in a chat whose person already sent their next message (it
  waits as a turn): that turn goes on in the same conversation, so no card asks again what the
  reply says, and the chat doesn't wait for a reply it has. The chat shows a question once: a card
  whose question is its turn's reply keeps only its title and what answers it.
- `reason_text` is stored: a chat has no tracking comment, so it's where the end's words are.
- `409 session_open` names the open session in its message (there's no field for it).
- `live.step` is the step it's running, or null while it thinks or writes; `display` is `working`
  only while a step runs. `log` and a step's `output` are for the owner's members. Both come from
  the home's mirror, so they go when it forgets the run.
- A stopped turn that didn't report gets a report: `failed`, the stop's words, and `changed` from
  what's pushed (`commits`: the bot's own among the branch's latest 100).
- On an open daemon a bot's token (and a turn's) is still the bot's: "everyone is admin" never
  lifts its limits.
- The agents stream carries `bot_session`, the whole `Session` as an admin sees it, with no
  SSE `id:` (the latest read wins: `as_of`, the server's milliseconds when it read the record, on
  `Bot`, `SessionSummary` and `ChatSummary`; `updated_at` is in seconds and a step or a report
  doesn't move it, so by it a record read just before a turn ended, or a page read answered after
  an event, could win and stay: a follow-up and its answer gone, the header still "Working"; a
  reconnect reads the session again); turns ride in it.
  With it come `bot` (the bot's record, `Bot`) and `bot_request` (each of that session's requests,
  as an `InboxItem`), so a bot list and Needs you follow along without polling; `bot_turn` isn't a
  kind (§9.2).
- The webhook events (§9.1, slice 11) are two: `bot` (`session.opened`, `turn.queued`,
  `turn.started`, `turn.held`, `turn.finished`, `session.stopped`, `session.ended`; payload
  `{action, bot: PublicBot, session: SessionSummary, turn: Turn | null}`) and `bot_request`
  (`opened`, `answered`, `expired`, `withdrawn`; `{action, bot, session, request: BotRequest}`),
  to the session's repo's webhooks and its `/events` feed. The outbox row names the action and its
  ids; the payload is read once the write committed. A chat's words never go out: every repo
  hears that a chat ran, not what was said. A session in no repo (none left)
  makes none. A deleted bot's sessions end with it and say nothing (its record is gone).
- Limits (slice 8, `bots::limits`), checked in `bot.prepare` after the credential: `plan_busy`
  counts other sessions' live turns (dispatching to stopping) whose recorded credential names the
  same plan (`plan_of` and provider), and a plan turn's end wakes the turns held on it; `plan_paced`
  reads the home's `usage_limits` as the relay last saved them (a window whose reset has passed
  counts for nothing) and looks again at the reset (at most an hour later); the turns cap (§7.5)
  comes before the budget, so a capped turn reserves nothing; the goal's budget comes first (slice 10) and
  the pool's fallback key has its own cap (slice 9). Spent is this month's (UTC) `usage.usd` plus
  unlapsed reservations; a reservation lapses `turn_minutes` plus 10 minutes after it's made or
  renewed (renewed while the turn runs, when under 10 minutes are left). A turn held on its budget
  looks again every 10 minutes, and at once when the bot is edited.
- `usage` is written while the turn runs: `tokens` is input plus output, `minutes` rounds up from
  its start, `usd` is the provider's reported cost on a key and null on a plan; it also keeps
  `input`, `output` and `cache_read` for `BotUsage` (`GET …/bots/{handle}/usage`, built), which counts
  the turns that started. A turn held on its budget opens no `budget` request (§6.6 holds it; no
  request is specified).
- `bot.prepare` waits up to 8 days (a weekly window, a budget); past that the turn fails visibly.
- A turn past `turn_minutes` is interrupted as a stop is, and ends `stopped` with the reason
  `turn_minutes` and §7.4's words.
- An emergency stop is stored on the bot (`bots.estop`) or the owner's settings (`estop`,
  `estop_by`, `estop_at`); turning one on stops each open session it covers in the same write
  (§5.9's stop, `stopped_by` the person who pulled it), the owner's covering its bots and any bot
  in its repos. Pause and resume set the bot's `state`; resuming wakes its held turns. All four
  are in the audit log (`estop.on`, `estop.off`, `paused`, `resumed`). The CLI's `roll code bot
  estop` takes `owner/handle` for a bot or `owner` for all of an owner's bots.
- The pool (slice 9):
  - The proxy is the binary `[pool] proxy` names in the host's `config.toml` (with an optional
    `sha256` pin, `version`, `port`, `listen` and the `url` the org's other machines reach it
    at): roll never downloads, builds or installs it at runtime. A machine without `[pool]`
    refuses `pool.setup`.
  - roll's sandbox image (`deploy/agent/Dockerfile`) carries a pinned CLIProxyAPI release (the
    project's own linux build without plugins, MIT, its license in the image): the archive and
    the binary are checked against their SHA-256s when the image is built, and the binary again
    before every start (`/etc/roll/pool.toml`'s `sha256`). The daemon reads that file through
    `ROLL_AGENT_POOL` when `config.toml` has no `[pool]` (the data directory is on the sandbox's
    disk, where the image can't write), and says what it can run in `hello`
    (`MachineInfo.pool`, the release). A sandbox host (`{kind: "sandbox", id}`, its `sbx_…` or
    its machine's id) is taken only when its daemon said so: one that never connected, or runs
    an image without the proxy, is 400 `pool_sandbox`. The daemon's own refusal without `[pool]`
    stays.
  - A sandbox host has no `url` and listens on loopback only: roll's sandboxes share no network
    (on roll's machines a sandbox's egress is the public internet, and other machines' and
    private addresses are blocked; the docker backend turns inter-container traffic off), and
    the proxy is never put on a public address. Every other machine of the org reaches it
    through the relay-forwarded port (slice 9b, §6.3): a pool turn on another home forwards one
    there first (`forward.listen`, the home kept as a `home` row of `pool_machines` before
    `bot.start`), and a machine an admin puts on the pool keeps one with its `roll-pool` endpoint.
  - A sandbox host doesn't sleep while a pool turn of its org runs on any home (it is busy
    then, as with a running thread); it sleeps an idle window after (`ROLL_SANDBOX_IDLE_STOP`,
    30 minutes like §6.3's), and the next pool turn's `pool.status` wakes it. Reading the pool
    wakes an asleep host only to set the pool up again, not to show a ready one.
  - It runs as the daemon's own user, not a separate `pool` user (the daemon has no root); its
    directory is 0700 and its config 0600, under the daemon's home.
  - The daemon's commands are `pool.setup`, `pool.settings`, `pool.status`, `pool.signin.start`,
    `pool.signin.finish`, `pool.signin.status`, `pool.signin.cancel`, `pool.account.set` (switch,
    order and cap in one: §6.3's `pool.account.enable` and `pool.account.order` merged),
    `pool.account.remove`, `pool.client` and `pool.client.revoke` (in place of `pool.keys`),
    `pool.cooldown.reset` and `pool.remove`. The relay's commands route refuses every one (403).
  - `pool.settings` changes only the routing (`PUT /config/routing/strategy`), never the whole
    config.
  - A pool turn's client key goes in `bot.start.pool` (sealed to the turn's home with
    `roll-pool-client:<client>`), never as the home's endpoint, so a member's machine doesn't keep
    the pool as its own endpoint; the session's provider gets the pool's address and that key in
    place of the machine's endpoints.
  - Which account served a turn isn't known to roll (`pool_account: null`); `requests_today` is
    null; the proxy's usage by client key isn't read.
  - `Pool.error` says why the host couldn't be reached or set up.
  - `pool_for: bots_and_members` (slice 9b) lets an admin put the org's machines on the pool
    (`…/bots/pool/machines`, §8.2); it can't go back to `bots` while machines are on it (409
    `machines_on_pool`). Only the org's own machines join: a member's personal machines are
    another owner's, whose link can be on another cluster node, and the relay splices only two
    links of one owner. Joining is an admin's for that reason too (an org's machines are its
    admins' to manage).
  - The forwarded port (slice 9b): binary frames on the link (`agent_proto::tunnel`); the open
    names only `{"target": "pool"}` (an unknown field or another target is refused); the relay
    checks the opener on every open (the org's pool, not being removed, the opener on it); 256 KiB
    of credit per direction per stream, 32 streams a machine opens and 128 to a host; the host's
    end goes through a front (`agent-host/src/pool/front.rs`) that refuses the proxy's management
    paths (`/v0…`, `/management…`) and odd paths, since a forwarded connection reaches the proxy
    from loopback, where its management API answers. An asleep sandbox host is woken for an open
    (`wake_for_stream`). A daemon too old for `forward.*` answers `invalid`: a pool turn on it is
    held `pool_unreachable` ("update roll there"), and a join is a 400.
  - A deleted pool's notice is the automations' `Notice` (kept in `automation_notices`, and
    `notice` on the stream): one on the org's, which only its admins read, and one on each member's
    own whose account was in it. Members with no account in it aren't told. An account without
    quota signals isn't moved to the end of the routing order.
- Leads (slice 10):
  - A planning turn has no project or branch (`bot.start.lead`, an empty folder under
    `<home>/leads`). Code changes, file writes, git grants and pushes are refused with
    `lead_no_code` (403). Direct chat turns use ordinary bot grants (§7.5).
  - `bot.start.project` is optional. A conversation that can't get a checkout also omits it.
  - `bot_goals` keeps `swept_at` (when the sweep last looked) and `updated_at`, not `quiet_since`:
    a child's quiet time is read from its issue and its sessions; `work_plans` keeps
    `changes_asked` (the last "Ask for changes" on that revision).
  - `work_blockers` keeps every row; a blocker is open while its issue isn't `done` or `closed`
    (the issue's state, which a landing sets, not the stricter "done" below).
  - Approving reserves the plan's `budget_usd` whenever it's set (not only when a child runs on a
    key), for 31 days, as a row with `turn_id` `goal:<work>`; a goal turn's own reservation
    carries `goal_id`.
  - A child's "done" (§5.7, 7) is computed, never stored: a landed change of the child with a
    `landed` queue entry; each required check's newest commit status at the landed head is
    `success` (with none, the change's own report when it landed as its head); and the newest
    non-dismissed review by roll or by a bot that has no session on the child or its change
    isn't `request_changes`. People's reviews don't count toward it (a bot's change needs a
    person's approval to land anyway).
  - The sweep runs in the automations round (an owner is due when a goal is `approved` or
    `running` and its `swept_at` is 5 minutes old); `Code::bots_sweep` runs it now. When the lead
    has a turn coming, the fingerprint moves on and no second turn is queued. Its message is
    roll's line per child; issues' titles are marked as data and the turn is unattended.
  - The plan request's `revise` answer queues the lead's turn with the person's words; `approve`
    is the approve route. A plan request's answerer must write the repo (403 `not_a_writer`).
  - Hand-outs are counted as the sessions opened on an issue; the 4th answers 429 `cap` and opens a
    `blocked` request for the goal's approver.
  - `PATCH /work/{id}` takes `parent_id` and `acceptance`, and `WorkItem` answers them (and
    `linked`: its changes by number, title and state). `WorkRef` adds `outside` (MCP's lockdown).
  - `GoalChild` adds `done`; `digest` (the goal's and each child's) is roll's own words, not the
    lead's.
- A plan's limit during a run (§5.8, 2) is on the wire as the daemon's `Run.limit`
  (`{resets_at?}`, set when the CLI's own rate-limit rejection ends the turn: Claude Code's
  `rate_limit_event` that blocks, or a 429 result; Muse's quota error). Codex's limit isn't on it:
  no recorded transcript shows how its app server reports one. The turn ends `failed`/`plan_limit`
  (`pool_limited` on the pool) and its continuation is queued in the same write, held until the
  reset (an hour on when nothing said when); a third limit in a row closes the session like any
  failure. The "Continue on key" offer isn't built.
- The comments' 429 (`too_many_comments`) is an author's 11th comment on one subject within a
  minute, counted in the post's own write; tracking comments don't count, and a repeated `key`
  still answers its comment.
- Leads, the rest of §5.7:
  - The goal's tracking comment is its living status: a card on top (`**Goal #40** · plan v2,
    approved by @ana · 1 of 3 done · …`, then the plan's children before there are issues, each
    issue's roll-written line after), a `---`, and the lead's turn line under it. Plan writes,
    approvals and asks for changes redraw it in their write; the sweep redraws it every pass. Turn
    updates replace only what's under the line.
  - At the last landing (every child done) the sweep checks each of the goal's criteria that
    names a `check` against the newest commit status at the last landed head (or the change's own
    report when it landed as its head), and tells the lead "met"/"not met" in its turn's message;
    the result is part of the fingerprint, so a check turning green there wakes the lead again. The
    other criteria stay the lead's to judge from the reviews; nothing is closed by roll.
  - The per-goal cap is the lead's `budget.goal_children` (1 to 200, 30 when unset), an admin's
    setting, read on every child and every plan write.
  - The digest is `GET /v1/code/bots/digest?date=` (a person's day in UTC, not the owner's `tz`),
    with `needs` counting only requests for a named person. The feed item at `digest_hour` isn't
    built: there's no feed for it to go to.
- Not built yet: the avatar upload and the test run. A member's own personal machines on the org's
  pool aren't either (see the pool's bullets above).
- Scheduled asks (slice 11, §5.1) are records of their own (`bot_schedules`), each with a hidden
  automation (`aut_bsc_…`, source `bot`) whose schedule trigger is the automations engine's own cron
  and whose one step (`bot.ask`) opens the run: no second scheduler. `Bot.schedule` (working hours)
  is dropped: a bot takes work whenever it's asked, and pausing it is `…/pause`.
  - Each run (a firing, or Run now) is one unattended turn in the maker's chat with the bot
    (`origin: "schedule"`, `asked_by: null`), after the turns before it, its principal the
    schedule's maker: the person who set it up or last edited it (an editor becomes its maker).
    Run now answers the `Turn`; `last.session` is the chat. A schedule is a person's to make: an
    org's token, the operator and a bot get 403.
  - Every run checks its maker at their rights now (`Code::manages` on the bot's owner). When they
    can no longer manage the bot, the schedule turns itself off, `ScheduledAsk.note` says why, the
    audit log has `schedule.off`, and Run now answers 409 `schedule_off`; an admin turning it back
    on (as themselves) clears the note.
  - Two firings under 15 minutes apart are refused (`too_often`), and a bot has at most 20.
  - The turn's prompt says who set it up and that nobody is waiting on a reply; its message is the
    maker's words (they could summon the bot), not untrusted data.
- The mention list (`GET /v1/code/repos/{o}/{r}/mentionable`, §10.2, 12) answers bots only where
  the caller's mention would start their work (a comment's own rule), so a reader learns no bot
  from it; the repo's owner's bots come first, then the caller's own (`owner/handle`). People are
  the repo's owner (a person) or the org's members the caller may see; a person's `avatar` is null
  (the dashboard draws their dot field). `hold` is an emergency stop, a paused or stopped bot, or
  the words of its oldest held turn.
- `Bot.waiting` is its oldest held turn's `{reason, text, resume_at}` (null when none is held).
- Slack and Discord (slice 11, docs/code/chatops.md "Asking a bot") don't go through an
  automation: a mention naming a bot of the install's owner is a message in the member's chat
  with it (`POST …/chat`) as their linked roll account (`Code::as_person`, rolld's gate with
  `ActAsPerson`), so the asker is that person, at their rights now, and an unlinked member gets the
  account link. The thread is bound (`chat_bot_threads`) and each turn asked from it remembers it
  (`bot_turns.chat_thread`); Slack replies there are messages in the replier's own chat; each such
  turn's report is queued as a chat action, for its own thread, in the write that ends it, and
  links to the bot's page. Discord's bot sees no messages, so
  a Discord thread takes no replies. A mention naming no bot stays the `mention` trigger's.
- Rollie, roll's Slack app, is a Slack agent (docs/code/chatops.md, "Rollie"): its own
  conversations (the DM with the app) are the same chat as the person, without a mention. A turn
  asked there isn't reported as a message: its follower (`slack.agent_follow`, a chat action keyed
  by the turn) streams the run's words and steps into the conversation, posts its requests as
  cards, sets Slack's status (`processing`, `suspended`, `active`) and ends with the report. Slack's
  stop button is `POST …/chat/stop` as the person.
- Webhooks in (slice 11, §5.1) aren't built: an automation's `created_by` is a display identity,
  not a person's owner id, and editing one doesn't change it, so a webhook turn has no maker to cap
  it by now. It needs the automation to record its last editor as a person (as a scheduled ask
  does) and a user-facing `bot.ask` step reading it, a change to the automations engine's records.
- From the dashboard's first run against a real server:
  - A bot's turn clones another owner's repo onto a person's machine only when that person is the
    turn's asker (on their own plan) or the personal bot's own person, and they can read the repo
    now (`granted_repo` in `agents/code.rs`, checked again with the bot as it is now on every use
    of the grant: `agents::grant`): an agent grant is otherwise for the machine's own owner's repos.
  - A stopped session's `display` is `stopped` (it was `done`); a stopped held or queued turn's
    `reason_text` is "Stopped by @name." and its `resume_at` is cleared.
  - Public activity and stats count only changes and work items, never chats.
  - A budget that doesn't fit says what's left ("doesn't fit in what's left of …: $0.00"), never
    that money was spent. `usd_month` is never `-0`.
  - A chat's subject `title` is "Chat" (and its `id` null), so a person's words never leave roll.
  - `SessionSummary.held` is the session's oldest held turn (`{reason, text, resume_at}`).
  - Reviewers that are a bot of the repo's owner carry `bot: {id, handle}`. Audit rows carry
    `bot` (`@handle` or null), and an `access` row's repos are full names.
  - Texts never carry a clock time (the dashboard shows `resume_at` in the reader's zone). Who can
    fix something is named: "@ana" for a person's own bots, "an admin" for an org's; never "you",
    since everyone who can see a session reads its texts.
  - A sandbox home's size is one of the server's sandbox sizes (`GET …/sandboxes`), the first when
    none is named; `small`/`medium`/`large` are gone. `…/bots/options` lists the CLIs the sandbox
    image carries (`claude`, `codex`) with `auth: "missing"` and no models.
- From the second run against a real server:
  - The automation engine (bots' turns among them) starts only once rolld has plugged in the orgs a
    person reaches, the gate and secrets (`Code::defer_automations`, then `release_automations`).
    Started earlier, a held turn looked at during startup read its asker's org rights as none and
    was refused `no_access` for good (a lead's waiting issue on clsx was).
  - An issue reaching done or closed wakes at once the turns held waiting for it (`blocked_by`);
    before, only the sweep or the held turn's next look (30 s) did.
  - `asker_no_plan` reads "@bo has no plan set up for @rev to run on in acme: they can set one up in
    Settings → Bots → You (about 2 minutes)[, or run this one on the org's key 'K']." Plain text,
    naming the asker. `no_access` says which side lacks it: the bot ("An admin can give @rev access
    to it in its settings") or the asker ("@ana needs access to it first: an admin of acme can give
    it"). The daily cap says "…or when a person asks it."
  - A session whose last turn was refused reads `blocked` when a person can fix the reason, `stopped`
    when a person decided, else `failed` (§2.3).
  - A lead's plan request says "2 issues" ("1 issue"), and every text people read says issue, not
    child (the field names stay `children`).
  - Words alone to a `credential` request: 400 `bad_option`, "Words can't answer this: whose plan
    pays is one of its answers ("Run on mine", "Decline")."
  - The fake providers (`ROLL_AGENT_FAKE=1`) script a bot's turn from what was asked:
    `roll:long <steps> <ms>` (a plan, then read, search, edit, test and text steps), `roll:ask` (a
    question with two choices, halfway) and `roll:limit <seconds>` (the plan's limit at the end).
    `fake`, `echo` and `claude` steer natively, so a steer reaches a running turn. A bot works in a
    checkout on `claude` only (§7.1).
- From the first live run (the dashboard on a real rolld, the fake provider's scripted turns):
  - A request the provider opens on the bot's thread (an approval, a question) is a request of the
    session, so a bot working at night is seen. `bot.report` opens its row the first pass it sees it
    pending in the mirror (key `thread:<req_…>`, `payload.data` `{for: "thread", request, machine,
    thread, type}`), for the turn's asker when a person asked, else any writer of the repo (a
    question with no named person); `bot_request` events, Needs you and `waiting_for` follow as for
    any other. Its kind is `approval` (options the provider's decisions: `accept` "Approve",
    `accept_for_session` "Approve for this session", `decline` "Deny", `cancel` "Deny and stop") or
    `question` (one question: its choices as `o0`, `o1`…, or words; several: listed in the body and
    answered in words, each). `BotRequest.thread_request` is the thread request's id.
  - Answering it through `POST …/bots/requests/{id}/answer` sends `request.respond` to the turn's
    home, as the person who answered (the daemon's `resolved_by`), with the command id
    `bot_answer_<brq>_<hash of who and what>`, so the same answer again runs once. The row is
    answered only once the daemon took it; an offline home gets nothing (503 `home_offline`, the
    request stays open and roll doesn't retry it on its own: the person answers again), a timeout
    is 503 `not_sent`.
  - Answered anywhere else (the canvas, the session screen, a Slack or Discord card), the next
    `bot.report` pass (the thread's records wake it) closes the row as `answered`, with who and
    what the daemon recorded; one cancelled on the thread is `withdrawn`, and so is one still open
    when its turn ends. A stop or a closed session withdraws them like any other.
  - `SessionSummary.halted` is `{state, reason, text}` of the newest turn when no turn is under
    way and that one was refused, failed or stopped (null otherwise), so a row can say what to do.
  - A plan is named in one place (`limits::plan_name`): "@ana's Claude plan", the provider being its
    id capitalized, never the home's display name for the CLI ("Claude Code", "Fake fake"), which
    named the program twice over. The busy, paced and limit texts all use it.
  - The turn that carries on after a plan's limit has the origin `carry_on`, the ended turn's asker,
    principal, attended and model: the same rights and plan. Its message is roll's own (never
    fenced as data), and its prompt says why it runs; an answer to its question queues the
    session's ask again with the origin of the newest turn that isn't a carry-on.
  - A turn's `reason_text` is its own words, not the tracking comment's: null for a plain done (its
    time is `ended_at − started_at`), "It needs an answer to go on." for `needs_input`, "It reported
    that it couldn't finish." for a reported failure. The tracking comment keeps "Done in 1s. Its
    answer is below."
  - `Session.log` is `Session.logs`: a `WorkLog` for each of the session's latest 10 turns that ran,
    newest first, each from its own run in the mirror (its home's), with the same limits (its last
    50 steps, an output's last 16 KiB); members only, `[]` for anyone else.
- `GET …/comments` is `list_comments` (each comment `outside` when its author couldn't push then or
  can't now); `comment_change`, `comment_work`,
  `list_bots`, `bot_session`, `ask_bot`, `message_bot`, `stop_bot_session`, `report`,
  `delegate_work`, `set_work_blockers` and `update_work_plan` are tools; the plan's and the
  goal's reads aren't (`no-tool.txt`).

---

### 8.7 What the dashboard builds for a bot's GitHub (§4.6)

The server side is done; this is the contract for the chat's cards and the owner's settings (types
in `apps/dashboard/src/lib/bots-api.ts`, calls in `lib/code-api.ts`). PR #2983's cards change to
this: there is no Connect GitHub card and no picker card any more, only the import.

| `BotRequest` | Shows | Its buttons |
| --- | --- | --- |
| kind `approval`, `github.action: "import"` | its title ("Import acme/app as acme/app (private) and give @rev write") and `github.visibility` | **Import** / **Decline**: answer `approve` / `decline`. After, `answer.github` is `{repo, level, import: RepoImport}` (live) or `{error, code?}`. |
| kind `approval` with `place` and `github.action: "import"` (§4.5's placement card for an import) | `place.what` and `place.visibility` | `space:<owner>` / `decline`, as every placement card; the outcome is in `answer.github`. |

A `repo.imported` receipt (`BotAction`) carries `import` (`RepoImport`) live as well. Only the
card's person answers it, in their signed-in session; show its buttons only in their own chat.

**The owner's one ask.** When a bot found no GitHub connection, `GET /v1/code/owners/{owner}/github`
says so in `waiting` (`[{bot, bot_owner, since}]`). Show it once, to the owner's admins
(`can_manage`), next to "Install roll's GitHub App" in the owner's GitHub settings and in the Bots
section ("@rev is waiting for GitHub"); `codeApi.ownerGithubConnect(owner, <return path>)` starts it.
The bot's own reply in the chat already says it's waiting; nothing else is drawn in the chat.

**The bot's setting.** `Bot.github_signin` (default on): "Uses acme's GitHub connection to find and
import repositories" in the bot's settings sheet, a switch shown to its person (a personal bot) or
an admin (an org's bot), saved with `PATCH …/bots/{handle} {github_signin}`. A bot never changes it.

## 9. Events, MCP tools, the access catalogue

### 9.1 Webhook events

Two events join `EVENTS` (`crates/code-control/src/webhooks.rs:91`). Both are promised in
their own transaction (`webhooks::Promises`) and emitted with `Code::emit_kept`.

| Event | Actions | Payload |
| --- | --- | --- |
| `comment` | `created`, `edited`, `deleted` | `{comment: Comment, subject: {kind, id, repo}}` |
| `bot` | `session.opened`, `turn.queued`, `turn.started`, `turn.held`, `turn.finished`, `request.opened`, `request.answered`, `session.stopped`, `session.ended` | `{bot: PublicBot, session: SessionSummary, turn?: Turn, request?: BotRequest}` without `message` text for repos the hook's receiver can't read; a chat's says only that it ran and asked, never what (http-api.md, "Events (SSE)") |

### 9.2 The agents stream (SSE)

The owner's agents stream gains three record kinds, upserted by id with the newest `seq`
winning, like every mirror record: `bot_session`, `bot_turn` and `bot_request`. A fourth,
`profile` (§7.9), is the person's whole profile, sent only on their own owner's stream. The dashboard's
`agents-api.ts` stream reader handles them in `bots-api.ts` (§10.6).

A routine is a fourth, `bot_routine` (§5.12): the whole `ScheduledAsk`, upserted by `id`, and
`{id, bot, deleted: true}` once it's removed. It's pushed whenever the routine is made, changed,
undone or removed, when a firing runs, skips (its `note`) or turns it off, when its run ends
(done, failed, or parked: its `waiting`), and when its card is answered. A parked turn and its card
reach the chat's person as `bot_session` and `bot_request` do, so Needs you shows the card live.
What drives a routine is durable: the engine's firing, the turn's `bot_inbox` row, the carry-on's.
The stream only tells the dashboard.

### 9.3 MCP tools

These are roll code's MCP tools (`crates/code-control/src/mcp.rs:508` `ROUTES`), one route
each. A land or a refused turn is a result, not an error.

| Tool | Route | Used by |
| --- | --- | --- |
| `list_bots` | `GET /v1/code/agents/{owner}/bots` | people's agents, bots |
| `ask_bot` | `POST /v1/code/agents/{owner}/bots/{handle}/sessions` | people's agents; bots in the target's `allow` |
| `message_bot` | `POST …/sessions/{id}/messages` | as above |
| `bot_session` | `GET …/sessions/{id}` | as above |
| `stop_bot_session` | `POST …/sessions/{id}/stop` | as above |
| `comment_change` | `POST /v1/code/changes/{id}/comments` | bots, people's agents |
| `comment_work` | `POST /v1/code/work/{id}/comments` | as above |
| `list_comments` | `GET /v1/code/{changes,work}/{id}/comments` | readers of the repo |
| `delegate_work` | `PATCH /v1/code/work/{id}` (`delegate`) | leads, people's agents |
| `set_work_blockers` | `PUT /v1/code/work/{id}/blockers` | leads |
| `update_work_plan` | `PUT /v1/code/work/{id}/plan` | leads |
| `remember` | `POST …/bots/{handle}/memory` | bots |
| `save_to_profile`, `read_my_profile`, `forget_from_profile` | `POST`, `GET …/bots/{handle}/profile`, `DELETE …/profile/{id}` | bots, for the person they work for (§7.9) |
| `bot_chat`, `chat_bot` | `GET`, `POST …/bots/{handle}/chat` | people's agents |
| `message_teammate`, `teammate_replies` | `POST`, `GET …/bots/{handle}/exchanges` | bots (§5.10) |
| `make_bot`, `change_bot`, `delete_bot` | `POST …/bots`, `PATCH`, `DELETE …/bots/{handle}` | bots within their person's rights (§4.4), admins' agents |
| `get_bot_access` | `GET …/bots/{handle}/access` | the calling bot sees current effective access |
| `set_bot_access`, `set_bot_instructions` | `PUT …/bots/{handle}/access`, `…/instructions` | as above (access is the person's yes; instructions are held by the flow guard after outside text) |
| `pause_bot`, `resume_bot` | `POST …/bots/{handle}/pause`, `…/resume` | as above |
| `list_routines`, `make_routine`, `change_routine`, `remove_routine` | `GET`, `POST …/schedules`, `PATCH`, `DELETE …/schedules/{id}` | bots for their person (§5.12), admins' agents |
| `report` | `POST …/sessions/{id}/report` | bots (the terminal call, §7.6) |
| `list_github_repos`, `import_github_repo` | `GET …/bots/{handle}/github/repos`, `POST …/github/import` | bots, through their owner's one GitHub connection (§4.6): statuses, never errors, for no connection or a repository it doesn't reach |
| `make_org` | `POST …/bots/{handle}/orgs` | a personal bot in its person's own chat (§4.7): offers an org, the person's card makes it |

The existing `create_work`, `request_review`, `comment` and `claim_work` stay as they are.

A turn's second server, `platform`, is roll's own MCP server (`crates/roll-mcp`) with the turn's
grant (§5.14): every product's tools, as any scoped token's connection lists them; nothing of it
is roll code's.

There's no tool for these routes, and each gets a line in `no-tool.txt` saying why:
- **a person's call**: settings, `bots/me`, their own profile (`/v1/code/me/profile…`), the emergency stops, answering a request, approving a
  plan, undoing what a bot did, editing, confirming and forgetting a memory;
- **a credential's**: the pool's routes;
- **an admin view**: seats, audit;
- **binary**: the avatar upload.

### 9.4 The access catalogue

| Rows | Product | Action | Resource |
| --- | --- | --- | --- |
| §8.1 reads | agents | R | `owner` from the path |
| bot create, edit, delete, avatar, instructions (`flow_holds`), memory delete, access, audit, pause/resume, settings, seats | agents | ADMIN | `owner` |
| memory edit and confirm | agents | ADMIN, `session_only` (the bot's Memory page) | `owner` |
| memory add (one repo's; owner-wide, `repo: null`, is ADMIN), sessions, messages, stop, report, estop on | agents | W | `owner` |
| request answer, undo, `PUT bots/me` | agents | W, `session_only` (naming the inbox, the bot's page, the "You" tab) | `owner` |
| a bot's GitHub repos (R), its import (W) (§4.6) | agents | R / W | `owner` |
| the pool's reads; sign-ins, accounts (member fields) | agents | R / W | `owner` |
| `POST/PATCH/DELETE …/bots/pool`, account admin fields | agents | ADMIN | `owner` |
| comments, blockers, plan, bot-sessions, mentionable | code | R / W by method, through the existing prefix rows | the repo |
| plan approve | code | W, `session_only` (naming the inbox), its own row | the repo |
| public bots, activity, inbox, digest | code | R | `owner`, or none (inbox and digest: the caller's own) |

`rolld/tests/auth.rs` fails until every one of these has its row. Run it with `pnpm test:code`
(AGENTS.md, "Access and MCP").

---

## 10. The dashboard

The public pages (a bot's profile, the Bots tab, comments on changes and issues) follow the
dashboard's rules: monochrome, hairlines, flat panels, accent only for busy and active states.
What floats is `pop`. The agents surface and the dashboard's frame (the sidebar's Bots section,
the teammate panel and its expanded pages under `/dashboard/bots/…`, the agents page) follow
`docs/code/agents-design.md`.

Everywhere:
- no orange, no decorative gradients,
- Geist Mono for handles, ids, timers and numbers,
- lucide icons at 14–16px with a 1.5 stroke.

### 10.1 The bot avatar

A person is round and an org is a rounded square, both a figure of blocks in a colour from the name. **A bot is a face in a
hexagon** with a tip at the top and bottom and vertical sides. `BotAvatar` draws it from the
chosen `avatar.seed` or, by default, the owner and handle. When a review or comment supplies only
a handle, the dashboard uses the team's saved face and colour if it knows the bot.

- Each face is one solid shape with two upright, rounded eyes. The 12 classic heads
  vary the proportions of the hexagon. The other 24 build a silhouette around it,
  like Glider's soft triangle or Sprout's single leaf (`lib/bot-shapes.ts`).
- Saved choices carry the build name in `avatar.seed` (`shape_<build>_<suffix>`). A plain seed
  still draws from the classic set. A bot with no seed draws from the whole collection.
  `lib/bot-face.ts` keeps the same traits at every size. The original top and mouth traits
  now set the spacing and height of the eyes. Below 28px the eyes grow slightly for clarity.
- `faceKey` combines build, eyes, top and mouth independently of colour. Both pickers mix
  silhouettes with classic heads, favour builds the owner hasn't used and vary the eyes.
  Shuffle favours builds that haven't appeared yet. **All 36** shows the collection in a
  fixed order. A choice stays visible when the picker folds back up. The profile keeps the
  saved face alongside nine alternatives when shuffling.
- An uploaded image uses the regular hexagon and moves with the head.

**Colour.** A bot's head has a colour (`avatar.color`, one of `blue`, `sky`, `teal`, `green`,
`lime`, `yellow`, `red`, `pink`, `violet`, `slate`; never orange), so two bots side by side never
look alike:
- `globals.css` pairs each fill (`--bot-<name>`) with dark ink for the eyes
  (`--bot-<name>-ink`). The fills share a lightness level in each theme.
- `null` leaves it to the dashboard (`lib/bot-color.ts`): a bot gets the first colour its owner's
  bots don't already have, in the order they were made, starting from its seed's, so neighbours
  in a list differ; anyone else's bot gets its seed's colour.
- It says which bot, nothing else. Outward it's used sparingly: the head itself, a faint tint
  behind its sidebar row on hover and while its panel is open, and a hint in the panel's header.
  Never text, a button or a state. Every avatar is borderless, including uploaded pictures.
  A blocked or failed bot has a stationary dot at the lower right, muted or danger respectively.
  It measures 6px across, or 4px on heads smaller than 24px.
  A failed head also shuts its eyes and dims, so a red bot is never read as failed.

**The living head.** A bot looks like a teammate at the next desk who is visibly doing
something, readable from the corner of an eye at sidebar size. The whole silhouette moves
together. It tilts up to 5° and narrows a little as it turns. The eyes lead each turn and
move less on narrow faces. The head's travel stops growing at 96px.

| State | What the head does |
| --- | --- |
| Idle, Done | blinks occasionally, glances around and turns toward a nearby pointer. From 64px it breathes gently. From 96px it follows the pointer across the page by default (`look`). When work finishes it closes its eyes for one nod. |
| Thinking | the eyes look up to one side and then the other, followed by a head tilt, over 2.4 seconds |
| Working | perks up and looks away from the pointer as work starts. With `activityOf(live.step)` it scans a line while reading, searches both sides, taps twice and checks the result while editing, leans in to follow a command or nods with each phrase while writing. |
| Needs you | turns to face the pointer (else straight out), tilts its head, one small nod as it starts asking; then waits, looking at you |
| On hold | head a little down, eyes half shut, slow breathing (3.6 s, from 40px) |
| Failed | one small shake when it happens, then eyes shut, head down |
| Stopped | still |
| Asleep (off) | head down, eyes shut, slow breathing (from 40px), dimmed |

- Entering a state is a movement: critically damped springs (no overshoot), the head round in
  about 300ms. Leaving a loop finishes the gesture it's in (a line, a nod) when that ends within
  0.45 s. One-off gestures play only when the state changes on screen.
- Each bot's seed gives it a temperament (`temperament`): its tempo, its place in every loop,
  the side it tilts to, how much it tilts, nods and sways, so a list never moves in unison.
- Below 20px only the eyes move. The head moves and blinks from 20px, glances from 24px
  and breathes while asleep or on hold from 40px. Under 32px the head moves twice as far
  and the eyes travel further, so a working bot reads as busy at 28px.
- Reduced motion: nothing moves, and the pose still says the state (tilted and looking up for
  Thinking, eyes down for editing, facing out and tilted for Needs you, head down and lids half
  shut for On hold, shut for Failed and asleep). The server draws the same rest pose, so the
  first paint matches hydration.
- Cost: no CSS animation; `lib/bot-head.ts` runs every avatar on one `requestAnimationFrame`
  ticker and writes SVG `transform`s only when they change. A head that has settled with
  nothing to do leaves the loop; when none moves there are no frames, only one timer for the next
  blink. Offscreen (one shared IntersectionObserver) and in a hidden tab, nothing runs. Measured
  in headless Chrome: 20 avatars at 24px in a sidebar, 0.1–0.27ms of script and 0.15–0.42ms of
  style and layout a frame; 100, at most 0.33ms and 0.92ms.
- The pose model is `lib/bot-motion.ts` (pure); the ticker and springs are `lib/bot-head.ts`.
- The word "bot" always appears next to its name as a hairline chip (`BotChip`), so the shape is
  never the only signal.

### 10.2 Screens

Bots live beside the work, not on a page of their own: a section of the dashboard's sidebar
(screen A) and a teammate panel docked at the right of every page (screen B). There's no list of
bots page; the addresses under `/dashboard/bots/…` are the panel expanded to the window.

On the Agents canvas, Chat on a bot's sandbox opens the viewer's conversation in the same
panel. The face follows the roster. A sleeping sandbox keeps the shortcut. Its `Home.id`
is the machine id from the first turn until that machine goes away, and `home_online` reports
the connection. Public profiles keep only the kind and label of the home.

**A. The sidebar's Bots section** (`components/bots/sidebar-bots.tsx`, on every dashboard page,
right under the nav; the phone's drawer has it too)
- A face and a name each, and nothing else unless it's for the viewer (their request: the sidebar
  must be clean and confuse nobody). At a row's end: a number in the accent for what the bot has
  for them (its question, its unread replies), which also brightens the name; else "working"
  while it's at work. No last lines, times, groups or "bot" chips here: what it's doing, asks or
  last said (`rosterLine`, `lib/bots-team.ts`) is in the hover card, its chat, and the row's
  accessible name. The head is alive at 26px (`BotAvatar` with its state and `activity`, asleep
  when off or paused). Its colour tints the row faintly on hover (7%) and while its chat is open
  (11%), beside the page or full screen.
- Nobody has to arrange them (`rosterOrder`, `lib/bot-together.ts`, pure): managers first, then the bots
  that report to nobody, the last talked with first, then the managers' teams. The order is settled
  when that set of bots first shows, so no message and no work ever moves a row. A person can: they
  drag a row (⌥↑/⌥↓ on it, or "Move to top" in its menu), and from then on the bots stand as they
  put them, a new one after them, until "Back to roll's order" (`lib/arrange.ts`, kept per browser).
- Every bot shows. A click on the heading folds the section, which then keeps the open bot and an
  accent dot when one has something for the viewer; dragging the heading puts Bots under Projects or
  back. **+** opens New bot (screen 3).
- Right-click or the row's hover **…** opens a `pop` menu: Open, Profile, Start fresh, and Pause
  or Resume for whoever may.
- The row model is `teamRow` (`lib/bots-team.ts`, pure): asking the viewer, working, on hold, idle
  or off (stopped or paused), and the words for it.
- **Needs you** (every bot's open questions in one list) is `/dashboard/bots/inbox`, from ⌘K; in the
  sidebar each question is its own bot's number. A bot made while the page is open slides in
  (200 ms; none under reduced motion).
- Hovering a row (300 ms; focus at once; not on touch) shows a `pop` card beside the sidebar: its head, its name,
  what it's doing (else its role), what it's on, the plan around its current item, and **Stop**
  while it works. Nothing else.
- A row is a link to the bot's expanded address; a plain click opens the panel instead.
- It follows the bots live through the owners' one stream each (`useTeamFollow`, held at the
  document's root so a page change never drops them). The roster and Needs you catch up on
  reconnect and poll only while a stream is down. If the private chat already has the question,
  the row says "Waiting for your reply" while the inbox catches up. Answering clears the
  question immediately. The row shows work when a turn resumes. A finished chat's summary
  keeps a late update from putting it back in the running count.

**B. The teammate panel** (`components/bots/teammate-host.tsx`, `teammate-panel.tsx`,
`teammate.tsx`; its store `lib/bots-panel.ts`)
- A floating sheet at the right edge, 540 px by default. Drag the left grip or focus it
  and use the arrow keys to resize between 380 px and the available width, up to 960 px.
  Home and End take it to the limits. Enter or a double click restores the default. The
  browser remembers the preference across reloads. A smaller window temporarily clamps it.
  The page makes room from 1400 px (public pages from 1200 px). On narrower windows it floats
  above the page and on a phone it fills the screen. Escape or × closes it and restores focus.
- It belongs to the document, not a page: it stays open on the same bot while the viewer moves
  around (Home, a project, a repo or pull request page for someone signed in), and the tab
  remembers it across a reload.
- **It's one conversation**, the viewer's one chat with the bot (`Messenger` in `teammate.tsx`,
  `useChat` in `use-chat.ts`): no list of chats, no history, no test chat. The header is one
  line: the head (it opens the profile), the name and the "bot" chip, a state line (what it's
  doing and its clock, else its role), the model chip (a picker of its computer's models for
  whoever may change it, named as the machine names them), **…**, Open full view or Shrink, and ×. A faint wash of
  its colour sits behind the header.
- The body is the transcript (`ChatTranscript`, `components/bots/chat.tsx`: one component per
  kind of line, so a new kind is one entry in `LINES`), at the foot like a messenger's, in a
  column up to 960px wide. Tables size columns around whole words and scroll independently
  when they cannot fit. A conversation at the bottom stays there as text reflows.
  - the person's words in a bubble, the bot's reply beside its head; a routine's turn as roll's
    quiet line with its schedule ("Every weekday at 9:00 · …"), a carry-on and "Started fresh ·
    14:06" quiet too; a day line where the day changes,
  - bots together (`components/bots/chat-together.tsx`, read by `lib/bot-together.ts`): what a
    turn sent another bot is a line under its reply ("Asked/Handed to/Told @fixer", its head,
    the message on one line that opens, a live state while it waits, then the answer folded under
    it, or Stalled or Didn't answer); the name opens the viewer's chat with that bot at the
    answering turn (`#turn-<id>`, scrolled to and washed once). In the receiver's chat another
    bot's message reads "@rev asked" with @rev's head, never as the person's words; the answers
    coming back read "@fixer answered", quietly,
  - what a turn changed (`Turn.actions`) as quiet receipts with **Undo** (then "Undone"; a 409
    `undone` reads the chat again); a made bot's receipt has its head and opens it,
  - a bot's change that needs the person (§4.4, deleting a bot, its access, leading) as a card:
    "@lead wants to delete @ivy", the target's head, one line of what changes, Approve and
    Decline; it's in Needs you too,
  - the agents a working turn started as a strip under its plan (title, a state glyph, the
    running ones pulsing calmly, "Open on the canvas"); after the turn, "2 agents ran",
  - roll's lines about a manager's goal (`progress`) as a card naming the goal and its issues,
    each `#n` a link; the header's state line says the goal's progress,
  - a failed turn's line is quiet, with a danger glyph,
  - older turns load as the reader scrolls up, keeping their place; the chat opens at its end,
  - working: its plan, its work log growing as it goes, as T3 Code's (each step a row as it
    starts, shimmering while it runs, then settled; what it thought and said between steps as
    quiet notes; the latest few, "N earlier" opening the rest), and one calm line under it
    ("Working", "Thinking" or "Writing") with its clock, as T3 Code's "Working for". The session
    comes again as it writes and works (at most every second), so its answer streams in as it's
    written; done: its work folded into
    "Worked for 12s" above the answer, opening to its steps (height animated, `Collapse`). Steps
    never show plumbing (loading deferred tools, its `report`), and roll's own tools read as what
    they did ("Listed repos", "Commented on issue #12"; `rollLine`), never as their names; a
    request: its card (`RequestChoices`, the one card everywhere),
  - the answer is markdown (the conversation's renderer, `components/code/markdown.tsx`) while it
    streams too; its caret shows only while words are arriving. A turn whose report is in is over
    (`turnGoing`): no caret, no Stop, the header back to the bot's role,
  - empty: a greeting at the foot ("Hi, I'm Rev." and its role) with three suggestions that fill
    the composer, not a recorded message. A bot with a job (§10.2, screen 3) and no routine yet asks
    when it should do it instead, of whoever may make its routines: a time, or "Help me decide"
    (`whenItWorks`, `lib/bot-templates.ts`). The person sends it, and the bot settles the rest in the
    chat and makes the routine itself (§5.12),
  - the composer, a pill ("Message Rev"), with at most one hint line ("Sent. It reads it after
    this step.") and Stop while it works. A single current question takes replies in this same
    box. Its choices stay beside it. Closing and reopening the panel preserves a pending reply.
    Confirmation clears only what was sent. The transcript keeps both a provider's question
    and the person's answer when that run resumes. An answer to a report appears once as the
    next message. A saved reply that never reached the bot can be copied and sent again.
    Approvals and choices of whose plan pays still need a decision on their own card.
- **It knows the page it's asked beside** (the user's request). In the panel, a message goes with one
  last line, `> Asked from [roll](/dashboard/agents/project/prj_…): a project on ada-mbp, acme/roll…`
  (`lib/here.ts`; the page's own words through `useSayHere`, else its title). Over the composer it
  says so ("Knows you're on roll"), and its ✕ leaves that page out. The chat shows the line as a
  link under the words, never in them. Nothing goes from Home, from the bot's own page, or with an
  answer to its question.
- Open and shown (the tab visible), the chat is marked read (`POST …/chat/read`); the roster's
  count goes at once, since reading sends no event.
- Its work elsewhere is one slim line under the header ("Working on #12 · PR #40", each a link to
  that session's page); **Work** in **…** lists it.
- **Can't run** (`lib/bot-blocker.ts`, pure): the state line says why in one plain sentence, with
  the one thing that fixes it in the accent: "Paused." **Resume** · "Stopped. It takes no work
  until it's turned back on." **Turn back on** · "Nothing is set up to run it yet." **Set up a
  computer** · "Its computer, studio, is offline." **Change** · "Claude isn't signed in on
  studio." · on hold: the reason, counting down. A bot that can run says nothing there.
- **…** (`pop`): Profile, Repository access, Start fresh (a marker: the next turn starts a new provider
  conversation; the transcript keeps everything above a quiet "Started fresh" line), Work, Pause
  or Resume, Open full view (in the panel), then Delete.
- **The profile** slides one sheet in from the right (240 ms, the drawer curve; over the chat in
  the panel and on narrow windows, beside it from 1280px; `components/bots/bot-settings.tsx`):
  the head large and alive, the name edited in place, its handle and the "bot" chip, what it
  does in one line, its look (the face picker and ten colours), all applied at once with a
  quiet "Saved · Undo". Then groups folded to one line each with their current value, one open
  at a time: **Job description** (its instructions, §7.8; full width; its versions fold under "Version 3 · by @ada · 9h
  ago", each a diff; the one thing with a Save), **Memory**, **Model** (where it runs, provider,
  model and effort), **Who pays** (the credential picker, §10.3), **Access**, **Routines**
  (each in words, "Every weekday at 9:00" or "Once, tomorrow 14:00", its condition, Run now,
  Edit, Remove and a switch to pause it; **New routine**: what it's asked, Repeats or Once, and
  Only if; one line saying so for whoever isn't an admin), **Team** (Reports to: one of the
  owner's managers or nobody; a manager's team as heads with Remove, and Add a bot), **Activity**
  (the audit log), **Advanced** (budget, who sees it, teammates,
  Manager, emergency stop, delete). `?settings=<group>` on the expanded address opens it there
  (a turn held on its budget links to Advanced). `?settings=access` opens just the repository
  controls. A link to the current bot's access in a reply opens that sheet in place.
  Machinery shows only when it's the person's problem.
- The same components as the expanded page, never a second chat or session view.
- **Needs you** opens it on the requests (the same list as `/dashboard/bots/inbox`); an asking row
  opens straight to its card. Answering anywhere (the panel, a session, a pull request) takes the
  request out of Needs you and the count at once.
- **Expand** fills the window at the view's address; **Shrink** comes back to the page it was
  expanded from (Back does too). A deep link (a tracking comment, Slack, mail) lands expanded.
- Inside the dashboard's frame (and a public page's, for someone signed in) a plain click on a
  link to a bot, Needs you, or the profile of a bot the viewer works with opens the panel
  (`components/link.tsx`); a modified click, a new tab and the expanded pages still go where the
  link says. A work session (`…/sessions/$id`) is a page of its own. Public pages for others keep
  linking to the profile.
- A repo page's tab bar gives way by its own width (container queries), so the docked panel never
  makes it scroll sideways.
- ⌘K's "ask a bot" writes into the viewer's chat with it, then opens that chat in the panel.
- Heads shown elsewhere (mention lists, a goal's lanes, the profile, comments) live as the row
  does for a bot the viewer works with (`LiveBotAvatar`); a chat's, a session's and a tracking
  comment's head act out their own live step.

**1. The Bots tab** (`/{owner}?tab=bots`; add `"bots"` to `OwnerTab`,
`apps/dashboard/src/lib/owner-page.ts:9`, and to the tab map in `components/owner/owner-tabs.tsx`)
- Layout: a grid of `BotCard`s, 3 across at ≥1024px and 1 on phones. A card shows:
  - the avatar at 40px,
  - the name, `@handle` in mono and the "bot" chip,
  - the role,
  - its state glyph and word,
  - "Made by @ana",
  - a model chip, like `claude-opus-5-5 · high`.
- Owners' admins see **New bot** at the top right.
- Empty, for an admin: "No bots yet. A bot is a teammate that writes code, reviews and fixes
  checks. **Make one**". For others, the tab is hidden when it would be empty.

**2. A bot's profile** (`/{owner}/@{handle}`; route `routes/$owner/@{$handle}.tsx`)
- The header has:
  - the avatar at 64px, the name (600, `-0.04em`), `@owner/handle`, "bot" and the role,
  - a line: "Made by @ana · runs on its own sandbox · claude-opus-5-5",
  - for writers in its repos, **Ask @rev**, which opens a chat in the agents page.
- Its body is activity: public sessions newest first, each a row with the subject, the state
  glyph, the verb in the past tense ("opened !214", "reviewed !209", "fixed `test` on !201")
  and a mono relative time. The calendar is `components/owner/profile-calendar.tsx`, coloured
  with `--viz-*` by kind, as person profiles are.
- A members-only bot is 404 to others.

**3. New bot** (a dialog, `components/bots/new-bot.tsx`, mounted on demand by `new-bot-open.tsx`;
from the section's **+**, its empty state, ⌘K's "New bot", and `/dashboard/bots/new`, which opens it
over Home)
- A `pop` dialog about 440px wide, centred, growing from what opened it (200 ms; Escape closes,
  focus stays inside). One decision at a time:
  - the face, large (112px) and alive, looking at the pointer, changing as the person chooses,
  - **Name**, focused; the handle follows it silently, shown small as `@rev` and editable on a
    click, made unique when it's taken (`rev-2`, …),
  - **Face** offers seven builds in the chosen colour (`faceSeeds`), a shuffle and **All 36**
    to pick a specific shape,
  - **Colour**: the ten swatches, starting on one the owner's bots don't have yet,
  - **Role** offers Engineer (the default), Reviewer, Writer and Manager. A manager works
    directly in chat and leads other bots on bigger goals (`lib/bot-templates.ts`),
  - **Job description**, optional: exactly what it has to do, in the maker's words. It opens the
    bot's instructions (§7.8) under "Your job", ahead of the role's own, so every turn reads it. What's
    typed is kept when the popup closes; ⌘Enter creates,
  - **Reports to**, only when the role isn't Manager and the owner has managers: a row of chips,
    Nobody (the default) and each manager with its head,
  - **Full access** starts on for every role. Turn it off to choose repositories after creation,
  - **Create** (Enter).
  "in rollhq ▾" beside the handle only when the person can make a bot in more than one place; it
  starts on the owner of the page the viewer is on, else the org the sidebar is on.
- Everything else is defaulted (`lib/bot-defaults.ts`, pure): the owner's first online computer
  with a signed-in provider, else any online computer, else a sandbox; that provider's default
  model at medium effort (a preset's own effort when it has one); who pays: Inherit; who sees
  it: everyone for an org's bot, its members for a member's own bot. **Create** reads current
  home and model choices and sends the chosen access mode. A failed read
  leaves the form open with the draft intact for a retry. A bot never acts past its asker's
  rights and its changes wait for a person.
- Create closes the dialog, the row arrives in the sidebar, and the panel opens on the new bot
  (from a bot's full view, the new bot's full view), which greets. A bot nothing can run yet is still made: its panel says the one thing to do.
  No second screen, no test chat.

**4. A bot, expanded** (`/dashboard/bots/$owner/$handle`, `?settings=<group>` opening a settings group;
a session at `…/sessions/$id`; a lead's goal at `…/goals/$work`)
- Two sides under the slim header (the user's request): the chat, and beside it from 1160px a live
  canvas of what the bot is doing (`components/bots/bot-canvas.tsx`; the graph is `lib/bot-canvas.ts`,
  pure). Narrower, the chat alone. The line between them drags. The profile slides over the right.
  **Shrink** in the header and "Bots" as the crumb (the header names the bot).
- The canvas has the bot, what it's on (the viewer's chat by what they asked, its pull requests and
  issues with their step and plan) and every agent each started, going or over (the newest 8 of
  those over, back to the last Start fresh); a manager's team stands under it, each with theirs. An
  agent is its thread's own card from the owner's mirror (`thread` ids of `live.agents` and
  `Turn.agents`), or its name and state when the viewer can't read the thread. Clicking one, there or
  in the chat, opens its conversation in the canvas's place; a teammate opens its own page.
- **Job description** (the bot's instructions, in the profile): an editor and revisions; each revision opens as a diff.
- **What it remembers**: a list of entries with a "private" tag where it applies, provenance
  ("from a session on !214, 3 Dec" or "added by @ana"), edit and delete.

**5. A tracking comment** (on a change or an issue; `components/bots/tracking-comment.tsx`)
- The head: the avatar at 20px, `@rev`, the "bot" chip, the state glyph and word, a mono
  elapsed timer, the **runs on** chip, and **Stop** while running.
- The steps: past-tense verb rows as they finish ("Read 12 files", "Ran `pnpm test` — 2
  failed", "Pushed 2 commits to bot/rev/a1b2"). A running step shows its present tense in
  `.shimmer`.
- When a turn ends, its steps fold into one line ("12 steps · 4m 12s"), which opens with
  `AnimatedHeight` (`components/agents/animated-height.tsx`).
- The ack row under a person's comment: "@rev · on it" with a mono timer counting from the
  comment. Asking a personal bot's person, it reads "@rev · asking @ana".

**6. The runs on chip** (`components/bots/runs-on.tsx`)
- Text, from `Turn.credential` and `home`: "runs on the org's pool", "runs on @ana's Claude
  plan · @ana's Mac", "runs on key 'acme-anthropic'".
- Its hover card (`pop`) says why, from `decided_by`. For example: "The org's default for bots
  (Settings → Bots → How bots pay)", "@ana chose this for this turn", or "The pool was limited,
  so the org's fallback key ran it".
- Non-admins never see which pool account served a turn. roll doesn't know that either.

**7. Needs you** (the panel's requests view, expanded at `/dashboard/bots/inbox`; the count in the
sidebar's Bots section)
- A list of `InboxItem`s grouped by owner. Each row has the bot, the question in one line, the
  subject, the deadline (mono) and its options as buttons. The primary option is accent, the
  rest are plain.
- A `plan` request opens the plan card. An `approve_run` request opens the change's
  untrusted-run approval (existing).

**8. A goal** (on the goal issue's page, above its comments)
- **The plan card**: sticky at the top while the plan is unapproved. It shows the plan's text,
  the children (title, bot, acceptance, "after #…"), the estimated budget, and **Approve
  plan** / **Ask for changes**. Once approved it folds to one line: "Plan v2 approved by @ana ·
  6 issues · $18 reserved".
- **The tree**: the children with blocker edges as indented "after" lines, each with its
  bot's avatar, state glyph, change and checks.
- The lead's living status comment stays below.

**9. Bots' settings for an owner** (`/dashboard/bots/settings?owner=…`, `components/bots/owner-settings.tsx`)
- Tabs: **Paying**, **Pool** and **You** (orgs), **Seats** (org admins), **Activity** (admins).
- Paying puts the common case first: **What bots run on** (`default_credential` as radio rows:
  Automatic, the org's pool, each asker's plan, a key or endpoint, with the plan-credits note,
  §6.5), open. Then one-line folds with their current value: "When no one asked" (`unattended`),
  "Someone with no plan" (`asker_fallback`), "Rules" (`personal_bots`, `second_person`), "Agents"
  (`agents_per_turn`, "Agents a bot may start at once", 0–4), "What it comes to" (the preview).
  The emergency stop is last.
- **You**: your plan for bots (a home and its providers) and your accounts in the pool.
- Non-admins read it, with one line saying who changes it.

**10. The pool** (Bots' settings → Pool)
- No pool: "Your bots can run on your members' own subscriptions, gathered in a proxy on your
  own sandbox. **Create pool**". Below it, the host choice and the plain line (§6.3).
- **Admin view**: the pool's row (host, state, live turns `3 / 8`, version), Routing (strategy
  select, a draggable list of accounts), "When every account is limited" (hold / fall back to a
  key), Limits, Who can use it, Accounts (the table in §6.3).
- **Member view**: the pool's state, then "Your accounts". Each account has its health, its
  usage bars with the cap tick, a cap slider, a pause switch and **Remove**, then **Add my
  account**.
- Adding an account follows the sign-in steps in §6.3. The pasted-address field says "Paste the
  address your browser landed on. roll seals it so only the pool can read it."

**11. Seats** (Bots' settings → Seats; org admins)
- A table: member · turns asked · on their own plan · on the pool · minutes · pool accounts
  (health dots).
- The month is a select. Nothing in it opens a conversation.

**12. Mentions** (the comment composers on changes and issues)
- Typing `@` opens a `pop` list from `GET …/mentionable`: people and bots, with bots marked by
  the hexagon and "bot".
- A bot that would hold right now shows why, as a muted line ("on hold: plan at 82%").

**13. The command palette** (`components/palette-ask.tsx`)
- `@` lists the viewer's bots; the line goes into the viewer's chat with the one picked, which
  opens in the teammate panel. "New bot" opens the dialog (screen 3).

**14. A bot session in the agents surface**
- It opens in the existing conversation sheet (transcript, work log, composer, request cards,
  queue: `components/agents/*`).
- Its header is the bot's avatar and name, the subject, and the runs on chip.
- Turns are separated by a hairline with the asker and the chip.
- A queued message from someone else shows as a queued chip ("@bo · queued, runs on @bo's
  plan").

### 10.3 The credential picker

These are radio rows, each with one line of explanation:

| Row | Line |
| --- | --- |
| Inherit (bots only) | "The org's default: the org's pool." |
| The owner's plan | "Runs the official `claude` app, signed in as you, on {home}. roll never sees or stores your sign-in." |
| The org's pool | "Runs on the accounts your members added to the pool." |
| Each asker's own plan | "Runs on the plan of whoever asked, on their own computer or sandbox. Askers set this up once." |
| An API key or endpoint | "Pick an endpoint. API keys only for Anthropic and OpenAI." Then the plan-credits note. |

### 10.4 Motion

| What | Duration | Easing | Reduced motion |
| --- | --- | --- | --- |
| Ack row, new step row, new comment | 180 ms, `.rise` | `cubic-bezier(0.16,1,0.3,1)` | appears |
| State glyph change | 200 ms crossfade | ease-out | swaps |
| Thinking text | `.shimmer`, 1.8 s loop (globals.css) | linear | static muted text |
| `LoaderCircle` | 1.6 s a turn | linear | still |
| A turn folding, a plan card folding | 240 ms height (`AnimatedHeight`) | `cubic-bezier(0.16,1,0.3,1)` | instant |
| Popovers (mentions, runs on, palette) | 150 ms scale from 0.98 at the trigger (`pop-in`) | ease-out | fade only |
| Usage bars and health | 300 ms width | ease-out | set |
| Mono counters (Needs you, live turns) | 200 ms roll | ease-out | set |

| New bot dialog | 200 ms scale from its trigger (`DialogSheet`) | ease-out | fade only |
| Earlier chats, Settings over the chat | 240 ms slide and fade | the drawer curve | instant |
| A settings group opening | height (`Collapse`) | ease-out | instant |

A chat follows the "thinking" UI rules: the live line shimmers, the answer streams with `.caret`
while words arrive, and both go the moment the turn ends. No bot screen drives the mark.

### 10.5 New files

- `apps/dashboard/src/lib/bots-api.ts`: the client and the types in §10.6.
- `apps/dashboard/src/lib/bot-state.ts`: the display state (§2.3) and the runs on text, pure
  and tested.
- `apps/dashboard/src/lib/bots-team.ts` (the viewer's bots followed live, and the row model),
  `lib/bots-panel.ts` (the panel's store, its addresses and the shell's link rule).
- `apps/dashboard/src/components/bots/`: `bot-avatar.tsx`, `live-avatar.tsx`, `bot-chip.tsx`,
  `state-glyph.tsx`, `runs-on.tsx`, `ack-row.tsx`, `tracking-comment.tsx`, `bot-card.tsx`,
  `credential-picker.tsx`, `goal-view.tsx`, `needs-you.tsx`, `memory-list.tsx`, `pool.tsx`,
  `mention-list.tsx`, `comments.tsx`, `sidebar-bots.tsx`, `teammate-host.tsx`,
  `teammate-panel.tsx`, `teammate.tsx`, `use-chat.ts` (the viewer's one chat with a bot: read,
  paged, followed live), `chat.tsx`, `chat-together.tsx` (bots together in the chat: exchanges,
  receipts, the agents strip, roll's goal lines), `bot-row-menu.tsx` (a roster row's menu),
  `expanded.tsx`, `bot-settings.tsx`, `look.tsx`, `new-bot.tsx`, `new-bot-open.tsx`,
  `owner-settings.tsx`.
- `apps/dashboard/src/lib/bot-face.ts`, `bot-color.ts` (colours and the neighbour rule),
  `bot-defaults.ts` (what a new bot gets), `bot-blocker.ts` (why it can't run), `bot-together.ts`
  (who started a turn, exchanges, manage approvals, routines in words, teams in the roster; pure),
  `bot-motion.ts` and `bot-head.ts`.
- Bots that do the work without their person (§4.5, §4.6, §5.12, §5.14, §7.9), each a card or a
  receipt in the chat, one line with its answers, arriving with `pop-in`:
  `components/bots/platform-card.tsx` (a call on roll's platform that asks: what it sends, Yes and No, shown
  only to the card's own person), `space-cards.tsx` (where a thing goes; a profile secret typed straight into
  the person's own roll secrets, `lib/profile-secret.ts`; Keep or Discard what a bot asked to
  remember), `github-cards.tsx` (Import, with its live progress, `import-progress.tsx`),
  `platform-settings.tsx` (the profile's "What it can use": the GitHub connection, products,
  projects), `my-profile.tsx` (`/dashboard/settings/profile`, the person's own). `lib/bot-platform.ts`
  and `lib/bot-reach.ts` word them (pure): never a route, tool or rule name on the surface while there are words for it.
- Routes:
  - `routes/$owner/@{$handle}.tsx` (TanStack's prefixed parameter; a static prefix outranks the
    bare `$repo`, which is to be confirmed when the route tree is generated),
  - `routes/dashboard/bots/new.tsx`, `inbox.tsx`, `settings.tsx`, `$owner/$handle/index.tsx`,
    `$owner/$handle/sessions/$id.tsx`, `$owner/$handle/goals/$work.tsx` (no index: the
    sidebar's section is the list),
  - `routes/dashboard/settings/$page.tsx` (`profile`, what a person's bots keep for them, beside `billing` on one route).

No new top-level route and no file in `public/`, so no new reserved owner name
(`names.rs`, `reserved-names.ts`).

### 10.6 `bots-api.ts` types

These match §8 field for field. A test round-trips the Rust fixtures (as `agents-api.ts` does
with `agent-proto`'s), so the two can't drift.

```ts
export type CredentialMode = "owner_plan" | "pool" | "asker_plan" | "endpoint";
export type BotCredential = "inherit" | CredentialMode;
export type Teammates = "owner_plan" | "ask_owner" | "asker_plan";
// A last turn `refused` reads "blocked" (a reason a person can fix), "stopped" (a person decided) or "failed" (§2.3).
export type DisplayState = "thinking" | "working" | "needs_you" | "blocked" | "done" | "failed" | "stopped";
export type SubjectKind = "change" | "work" | "chat";
export type Home =
  | { kind: "machine"; id: string; label: string }
  | { kind: "sandbox"; id: string | null; size: string; label: string };
export type HomeInput = { kind: "machine"; id: string } | { kind: "sandbox"; size?: string };
export type Avatar = { kind: "generated"; seed?: string | null; color?: AvatarColor | null } | { kind: "image"; url: string };
/** A face's colour, picked by its maker; null: drawn from the bot's name. Never orange. */
export type AvatarColor = "blue" | "sky" | "teal" | "green" | "lime" | "yellow" | "red" | "pink" | "violet" | "slate";

export interface BotBudget { monthly_usd: number | null; session_usd: number | null; turn_minutes: number; goal_children: number }
export interface BotAccess { repo: string; level: "read" | "write" } // repo: "owner/name"
export type BotAccessInput = { mode: "full" } | BotAccess[];
export interface BotAccessSettings {
  mode: "full" | "selected"; manage: boolean; repos: BotAccess[];
  available: BotAccess[]; // choices for an admin editing a selection
  selection_limit: number;
}

export interface Bot {
  id: string; owner: string; handle: string; display_name: string; role: string; avatar: Avatar;
  visibility: "public" | "members"; state: "active" | "paused" | "stopped"; estop: boolean;
  can_lead: boolean; personal: boolean; owner_user: string | null;
  access_mode: "full" | "selected";
  provider: string; model: string | null; effort: string | null;
  credential: BotCredential; endpoint_id: string | null; teammates: Teammates;
  home: Home; home_online: boolean; allow: string[]; fix_checks: boolean; budget: BotBudget;
  github_signin: boolean;     // it may use its owner's GitHub connection (§4.6): the person's or an admin's switch
  instructions_rev: number; busy: number; display: DisplayState;
  created_by: string; created_at: number; updated_at: number;
  as_of: number;              // ms: when the server read it; of two records, the later read is the newer
  waiting: { reason: string; text: string; resume_at: number | null } | null; // its oldest held turn's
  reports_to: string | null;  // its manager's handle (§5.11)
  team: string[];             // the bots that report to it, by handle
  chat?: ChatSummary | null;  // the caller's own chat: null before they wrote; absent in a `bot` event not on their stream
}
export interface ChatSummary {
  id: string; active: boolean; display: DisplayState; updated_at: number; as_of: number;
  last: { text: string; at: number; from: "bot" | "me" | "roll" | "asked" | "answered"; by: string | null } | null; // the first line, plain, ≤ 200 characters; by: the other bot (asked, answered)
  unread: number;             // the bot's finished replies and its requests since the person last read it
}
export type RoutineCondition = "default_branch_moved" | "open_changes" | { kind: "service_failing"; service: string; environment: string };
export interface StandingApproval {   // §5.12: its maker's yes to the service's own deploy there (never a rule)
  id: string; action: "deploy"; service: string; service_name: string; environment: string;
  project_name?: string | null;        // null on one given before roll kept it
  by: string; at: number;
}
export interface StandingApprovalInput { action: "deploy"; service: string; environment: string }
export interface ScheduledAskInput {
  message: string; cron?: string; timezone?: string; at?: number; // `at` (s): once, instead of a cron
  only_if?: RoutineCondition | null; enabled?: boolean;
  repo?: string | null;                 // owner/name its turns check out
  standing?: StandingApprovalInput[];   // replaces the list; at most 5; adding takes the person's session
  confirm?: boolean;                    // PATCH, in the person's session: confirm a change made after outside text
  rev?: number;                         // PATCH: the revision it was written over; 409 `stale` when it changed since
}
export interface ScheduledAsk {
  id: string; bot: string; message: string; cron: string; timezone: string; enabled: boolean;
  once: boolean; only_if: RoutineCondition | null;
  repo: string | null; standing: StandingApproval[];
  waiting: { on: string; request: string; what: string } | null; // its last run's parked card (its maker and admins only)
  untrusted: { what: string } | null;  // changed after reading outside text: paused until its person confirms
  asked?: BotRequest[];                // POST/PATCH by a bot's turn: the cards it opened for its person
  dropped?: string[];                  // PATCH by a new maker: the standing approvals another person gave, gone
  next_run_at: number | null;   // s; null while it's off
  last: { at: number; session: string; display: DisplayState } | null; // session: its maker's chat
  note: string | null;          // why it turned itself off
  created_by: string;           // its maker: each run acts within their rights now
  rev: number;                  // bumped by every change
  created_at: number; updated_at: number;
}
export interface BotCreate {
  handle: string; display_name: string; role?: string; visibility?: "public" | "members";
  can_lead?: boolean; provider: string; model?: string | null; effort?: string | null;
  credential?: BotCredential; endpoint_id?: string | null; teammates?: Teammates;
  home: HomeInput; instructions: string; access?: BotAccessInput; budget?: Partial<BotBudget>;
  reports_to?: string | null;
}
export interface BotPatch {
  handle?: string; display_name?: string; role?: string; visibility?: "public" | "members";
  can_lead?: boolean; provider?: string; model?: string | null; effort?: string | null;
  credential?: BotCredential; endpoint_id?: string | null; teammates?: Teammates;
  home?: HomeInput; allow?: string[]; fix_checks?: boolean; budget?: Partial<BotBudget>;
  reports_to?: string | null; github_signin?: boolean;
}
export interface Instructions {
  rev: number; text: string; edited_by: string; created_at: number;
  revisions: { rev: number; edited_by: string; created_at: number }[];
}
export interface MemoryEntry {
  id: string; repo: string | null; text: string; private: boolean;
  source: { kind: "turn"; turn: string; session: string } | { kind: "person"; user: string };
  edited_by: string | null; created_at: number; updated_at: number;
}
export interface BotUsage {
  month: string; turns: number; minutes: number; usd: number;
  tokens: { input: number; output: number; cache_read: number };
  by_credential: { mode: CredentialMode; turns: number; minutes: number; usd: number }[];
}
export interface AuditEntry { id: number; actor: string; action: string; detail: Record<string, unknown>; at: number }

export interface Subject { kind: SubjectKind; id: string | null; repo: string | null; number: number | null; title: string;
  outside?: boolean } // id: null for a chat; outside: a change or issue by someone who can't push (lockdown withholds its title)
export interface SessionCreate {
  subject: { kind: "change" | "work"; id: string };   // talking to a bot is its chat: ChatSend
  message: string; model?: string | null; key: string;
}
export interface ChatSend { message: string; model?: string | null; key: string } // POST …/chat → Turn
export interface SessionSummary {
  id: string; bot: string; handle: string; owner: string; subject: Subject; open: boolean;
  ended: "done" | "stopped" | "failed" | "closed" | null; display: DisplayState;
  waiting_for: string | null; branch: string | null; change_id: string | null; turn_count: number;
  held: { reason: string; text: string; resume_at: number | null } | null;
  halted: { state: "refused" | "failed" | "stopped"; reason: string | null; text: string } | null;  // no turn under way
  started_by: string; created_at: number; updated_at: number;
}
export interface Session extends SessionSummary {
  tracking: string | null; thread_id: string | null; turns: Turn[]; requests: BotRequest[];
  live: SessionLive | null;   // the turn under way, from its home's mirror; null when none
  logs: WorkLog[];            // the latest 10 turns' work, newest first, kept after they end; members only
}
export interface Chat extends Session {   // GET …/chat; id null before the first message
  older: number | null;       // the `before` for the page before this one
  fresh: { at: number; after: number }[]; // where the person started fresh: after the turn with that seq
  read_at: number | null; summary: ChatSummary | null;
}
export type TurnState =
  | "queued" | "dispatching" | "running" | "waiting" | "held" | "stopping"
  | "done" | "failed" | "stopped" | "refused";
export type DecidedBy =
  | "owner.unattended" | "bot.teammates" | "bot.credential" | "owner.default_credential"
  | "pool.when_limited" | `request:${string}`;
export interface TurnCredential {
  mode: CredentialMode | null;  // null: held `no_unattended`, nothing set for unattended work
  decided_by: DecidedBy; label: string; provider: string;
  endpoint_id: string | null; plan_of: string | null; pool_account: null;
}
export interface Loaded {
  instructions_rev: number; memory: string[]; repo_files: { path: string; blob: string }[];
  skipped: { what: string; why: "private" | "size" | "other_repo" }[];
}
export interface Turn {
  id: string; session: string; seq: number;
  origin: "mention" | "delegate" | "review" | "check" | "chat" | "palette" | "schedule"
        | "webhook" | "slack" | "discord" | "lead" | "sweep" | "carry_on"
        | "exchange" | "bot" | "progress"; // another bot's message, the answers back, roll's goal line
  asked_by: string | null; principal: string; attended: boolean; message: string;
  relayed_by: string | null;  // exchange: the bot whose message it is
  root_turn: string | null;   // bot: the turn whose exchanges these answer
  exchanges: Exchange[];      // what this turn sent other bots
  actions: BotAction[];       // what this turn changed, each a receipt (POST …/actions/{id}/undo)
  agents: LiveAgent[];        // the agents its run started, as they were when it ended (≤ 16; [] while it runs)
  model: string | null; state: TurnState; reason: string | null; reason_text: string | null;
  resume_at: number | null; credential: TurnCredential | null; home: Home | null;
  thread_id: string | null; run_id: string | null; loaded: Loaded;
  usage: { tokens: number; minutes: number; usd: number | null };
  report: Report | null;
  reply: string | null;       // its report's summary; while it runs, what it has written so far
  steers: { text: string; by: string; at: number }[];
  created_at: number; started_at: number | null; ended_at: number | null;
  outside?: true;             // its session's subject is outside: lockdown withholds message and reply
}
export interface Report {
  status: "done" | "failed" | "needs_input"; summary: string;
  changed: { branch: string; commits: number; pushed: boolean } | null; left: string[];
  outside?: true;             // as its turn's: lockdown withholds summary and left
}
export type StepKind = "read" | "search" | "edit" | "command" | "test" | "push" | "comment" | "review" | "web" | "roll" | "other"
  | "think" | "said";         // a work log's notes: what it thought, what it said between steps (first lines; never `live.step`)
export interface LiveStep {
  id: string; kind: StepKind; arg: string; count: number | null; result: string | null;
  status: "running" | "done" | "failed"; started_at: number; ended_at: number | null;
  output: string | null;      // a command's output, its last 16 KiB; members only
  lines: { added: number; removed: number } | null;  // an edit with diffs
}
export interface PlanItem { text: string; status: "pending" | "in_progress" | "completed" | "cancelled" }
export interface SessionLive { step: LiveStep | null; plan: PlanItem[]; agents: LiveAgent[] }
export interface LiveAgent { thread: string; title: string; state: "running" | "waiting" | "done" | "failed" | "stopped" }
export interface Exchange {
  id: string; bot: string; owner: string; from: string; mode: "ask" | "work" | "tell"; message: string;
  state: "sent" | "running" | "answered" | "stopped" | "stalled" | "failed";
  reply: string | null; turn: string | null; at: number; ended_at: number | null;
}
export interface BotAction {
  id: string; kind: "bot.created" | "self.updated" | "bot.updated" | "bot.paused" | "bot.resumed"
    | "routine.created" | "routine.updated" | "routine.removed" | "repo.imported";
  target: string; text: string; at: number; undone_at: number | null; undoable: boolean;
  import?: RepoImport | null; // repo.imported: the repo's import, live (§4.6)
}
export interface RepoImport { state: "importing" | "done" | "error"; commits: number; total: number | null; error: string | null }
export interface WorkLog { turn: string; plan: PlanItem[]; steps: LiveStep[]; activity_at: number | null }
export type RequestKind =
  | "question" | "approval" | "plan" | "approve_run" | "access" | "credential" | "review_ready" | "budget" | "blocked";
/** A bot's GitHub import (§4.6), kind `approval`: Import / Decline, which imports through the
 *  owner's GitHub connection and gives the bot access on one yes. */
export interface GithubCard {
  action: "import";
  reason: null;
  owner: string;              // the person the bot asked
  repo: string | null;        // the GitHub repository, "owner/name"
  into?: string | null; name?: string; level?: "read" | "write";
  visibility?: "private" | "public"; // an import's, as its yes makes it
}
export interface BotRequest {
  id: string; session: string; turn: string | null; kind: RequestKind; for_user: string | null;
  thread_request: string | null;  // the provider's own request on the bot's thread: answering this answers it
  manage: { action: "delete" | "access" | "can_lead"; bot: string | null; by: string | null; lead: boolean | null; error?: string | null } | null; // §4.4, by handles; error: why the change a yes asked for wasn't made
  github: GithubCard | null;  // §4.6
  org?: { name: string; display_name: string } | null;  // §4.7: an org from a chat; answer `create` (with `name` for another handle) or `decline`; `answer.org`: {name, display_name} | {error, code}
  title: string; body: string; options: { id: string; label: string; primary: boolean }[];
  state: "open" | "answered" | "expired" | "withdrawn";
  answer: { option: string | null; text: string | null; turn?: string | null;
    github?: { repo: string; level: "read" | "write"; import: RepoImport | null }
      | { error: string; code: string | null } } | null; // an import's outcome (§4.6)
  answered_by: string | null;
  deadline: number | null; on_deadline: string | null; created_at: number; answered_at: number | null;
}
export interface RequestAnswer { option?: string; text?: string | null }

export interface OwnerBotSettings {
  default_credential: "auto" | CredentialMode; default_endpoint: string | null;
  unattended: "auto" | "pool" | "endpoint"; unattended_endpoint: string | null;
  asker_fallback: string | null; personal_bots: boolean; second_person: boolean;
  estop: boolean; estop_by: string | null; estop_at: number | null;
  digest_hour: number; tz: string;
  agents_per_turn: number;   // agents a bot's turn may start at once, 0–4 (§5.13)
  effective_default: CredentialMode; // read-only: what "auto" means now
  updated_by: string | null; updated_at: number | null;
}
export interface MemberSetup {
  home: Home | null; providers: string[]; home_online: boolean;
  auth: { provider: string; auth: "ready" | "missing" | "unknown" }[];
}
export interface Seat {
  member: string; turns_asked: number; turns_own_plan: number; turns_pool: number;
  minutes: number; tokens: number; bots: string[];
  pool_accounts: { id: string; state: PoolHealth["state"] }[];
}

export interface PoolHealth {
  state: "ready" | "limited" | "capped" | "signed_out" | "off" | "unknown";
  windows: { id: string; used_percent: number; resets_at: number | null }[];
  recovery_stage: string | null; checked_at: number | null;
}
export interface PoolAccount {
  id: string; member: string | null; added_by: string; provider: string; label: string;
  enabled: boolean; priority: number; weight: number; cap_percent: number;
  health: PoolHealth; requests_today: number | null; created_at: number;
}
export interface Pool {
  state: "creating" | "ready" | "unreachable" | "removing"; host: Home; proxy_version: string;
  pool_for: "bots" | "bots_and_members"; join_policy: "own_choice" | "org_accounts";
  strategy: "round_robin" | "fill_first" | "weighted"; when_limited: "hold" | "fallback";
  fallback_endpoint: string | null; max_live: number | null; monthly_usd: number | null;
  live: number; live_limit: number; seal_key: string;
  error: string | null; // why the host couldn't be reached or set up
  accounts: PoolAccount[]; // a member sees only their own
  created_by: string; created_at: number; updated_at: number;
}
export interface PoolCreate { host: { kind: "sandbox" } | { kind: "machine"; id: string } }
export interface PoolPatch {
  pool_for?: Pool["pool_for"]; join_policy?: Pool["join_policy"]; strategy?: Pool["strategy"];
  when_limited?: Pool["when_limited"]; fallback_endpoint?: string | null;
  max_live?: number | null; monthly_usd?: number | null;
}
export interface PoolAccountPatch {
  enabled?: boolean; label?: string; cap_percent?: number; priority?: number; weight?: number;
}
export interface PoolSignin {
  id: string; provider: string; url: string; state: "wait" | "ok" | "error";
  error: string | null; account: PoolAccount | null; expires_at: number;
}
// The pasted address, sealed in the browser to `Pool.seal_key` with the context
// `roll-pool-signin:<signin id>` (agents-api.ts `SealedSecret`), so a box for one sign-in never opens as another.
export interface PoolSigninFinish { sealed: SealedSecret }

export interface Comment {
  id: string; subject: { kind: "change" | "work"; id: string; repo: string };
  author: { kind: "person"; user: string; name: string } | { kind: "bot"; bot: string; handle: string; owner: string };
  body: string; tracking: boolean;
  acks: { bot: string; handle: string; session: string; turn: string; at: number }[]; // what each ack started
  created_at: number; edited_at: number | null;
}
export interface Acceptance { id: string; text: string; check: string | null }
export interface PlanChild { title: string; bot: string; acceptance: Acceptance[]; after: number[] }
export interface Plan {
  work_id: string; rev: number; text: string; children: PlanChild[]; budget_usd: number | null;
  written_by: string; approved_by: string | null; approved_at: number | null; created_at: number;
  revisions: { rev: number; written_by: string; approved_by: string | null; created_at: number }[];
}
export interface WorkRef { id: string; number: number; title: string; state: string }
export interface Mentionable {
  kind: "person" | "bot";
  id: string;             // a person's owner name; a bot's id
  name: string;           // what follows the @: a person's name, a bot's handle (`owner/handle` from another owner)
  owner: string | null;   // bots: whose bot
  display_name: string; role: string | null; avatar: Avatar | null;
  busy: number | null;    // bots: as Bot.busy
  hold: string | null;    // bots: why it would hold now, or null
}
export interface WorkPerson { kind: "person" | "bot"; id: string; name: string; display_name: string }
// WorkItem (lib/code-api.ts) gains `assignee: WorkPerson | null` and `delegate: WorkPerson | null` (slice 5).
export interface PublicBot {
  id: string; owner: string; handle: string; display_name: string; role: string; avatar: Avatar;
  can_lead: boolean; personal: boolean; made_by: string; provider: string; model: string | null;
  home: { kind: "machine" | "sandbox"; label: string }; // words a visitor may see: never a machine's name
  display: DisplayState;
  stats: { sessions: number; done: number; changes: number; last_at: number | null }; // in repos the caller reads
  created_at: number;
}
export type ActivityKind = "landed" | "change" | "review" | "comment"; // later slices add more
export interface PublicActivity {
  session: string; subject: Subject; kind: ActivityKind; verb: string; display: DisplayState; at: number;
}
export interface InboxItem { owner: string; bot: PublicBot; request: BotRequest; subject: Subject }
export interface Digest {
  date: string;
  goals: { owner: string; work: WorkRef; done: number; total: number; blocked: WorkRef[];
           needs: { user: string; count: number }[]; usd: number }[];
  sessions: SessionSummary[];
}
```

Where things go and the person's profile (§4.5, §7.9), as `bots-api.ts` has them:

```ts
export interface Space { kind: "personal" | "org"; owner: string }
export interface PlaceRequest { what: string; ask: boolean }           // BotRequest.place
// BotRequest.profile_secret: { name, project, environment, command } | null; BotRequest.profile_confirm:
// { entry, kind, by } | null; BotRequest.answer.place: { made } | { error, code }; PlaceRequest.visibility
// Chat.space: Space | null; Loaded.preferences: number; ProfileEntry.pending; Profile.secrets: { project, environment } | null
// OwnerBotSettings.personal_work: boolean; BotActionKind adds "repo.created", "profile.saved", "profile.forgotten"
export interface Profile { preferences: ProfileEntry[]; notes: ProfileEntry[]; forgotten: (ProfileEntry & { forgotten_at: number })[]; other_bots: boolean }
export interface ProfileEntry {
  id: string; kind: "preference" | "note"; text: string;
  source: { kind: "person" } | { kind: "bot"; bot: string | null; turn: string };
  created_at: number; updated_at: number;
}
export interface BotProfileRead { person: string; in_chat: boolean; preferences: ProfileEntry[]; preferences_off: boolean; notes: ProfileEntry[] | null; notes_off: boolean }
```

---

## 11. The CLI

`roll code bot …` is in `crates/roll-cli/src/code/` beside the other `roll code` commands. Its
tests are in `roll-cli/tests/code.rs` and its rows are in the coverage map.

| Command | Does |
| --- | --- |
| `roll code bot list [--owner acme]` | the owner's bots, with display states |
| `roll code bot create acme/rev --home sandbox --instructions-file FILE` | Full access by default. Use `--repo acme/web:read` to select or `--no-repos` to start empty. |
| `roll code bot show acme/rev` · `edit acme/rev --full-access` · `delete acme/rev` | Edit also takes repeated `--repo` or `--no-repos`. |
| `roll code bot instructions rev [--edit]` | prints, or opens `$EDITOR` and puts a new revision |
| `roll code bot memory rev [--repo acme/web]` · `memory rev rm bmm_…` | |
| `roll code bot ask rev "fix the flake" [--change 214 \| --work 12]` | opens or follows a session; streams its states until the turn ends |
| `roll code bot sessions rev` · `stop bss_…` · `estop rev [--off]` | |
| `roll code bot settings [--owner acme] [--set default_credential=pool]` | |
| `roll code bot pool [status \| create --sandbox \| add claude \| remove pac_… \| cap pac_… 40]` | `add` prints the sign-in link and reads the pasted address from the terminal without echoing it, then seals it before sending |

---

## 12. One engine: reused and new

**Reused, as it is:**
- Automations' durable runs and their states (`crates/agent-proto/src/automation.rs`: spec,
  steps, targets `Machine`/`Sandbox`, `RunState`).
- The steps `agent.start`, `message`, `wait` and `publish` (names as in that file).
- `Code::automation_api`, which mints `agent:<run_as>` tokens (`agents/automations/context.rs:302`).
  It now also sets `bot_id` and `turn_id`.
- Relay commands `thread.create`, `message.send` (with `steer`), `run.interrupt`,
  `sandbox.create`, and `rlg_` grants.
- The mirror and its SSE stream.
- Endpoints and their sealing (`roll-seal-v1`), and the `cliproxy` kind
  (`crates/agent-proto/src/endpoint.rs:55`).
- `agent_links` (thread ↔ change/work).
- `ProviderInfo.usage_limits` and `AuthStatus` (`crates/agent-proto/src/lib.rs:1645-1829`).
- The machine card's sign-in.
- `request_review` (`review/mod.rs:1048`) and `ReviewerKind::Agent` (`review/mod.rs:57`).
- `Code::blockers` (`queue.rs:225`).
- The webhook outbox, `Promises` and `emit_kept`, and the land log.
- The reservations pattern (`ai/store.rs:49-130`).
- Chat ops' triggers and `Code::automation_api` for Slack and Discord.
- roll's reviewer (`crates/code-review`) for the no-shared-context review.
- The MCP route table (`mcp.rs:508`).
- The agents command policy (`agents/policy.rs`).

**New:**
- A trigger kind `Bot` (one hidden automation per bot, `run_as` = its handle; one run per
  turn; one turn at a time per session). If the existing `concurrency` setting can't be keyed by
  session, the trigger adds that key.
- The steps `bot.prepare` and `bot.report`.
- `BotCaller` and the bot branch in `repo_permission`.
- The tables in §2.1, §3 and §6.3.
- `bots::mentions`, `bots::inbox` (the consumer), `bots::checks`, `bots::sweep` and
  `bots::digest`, in `crates/code-control/src/bots/`.
- Comments on changes and issues, and the work item fields.
- The pool: `crates/agent-host/src/pool.rs` (setup, config, the command whitelist, health) and
  the relay's `pool.*` commands.
- Sandbox changes: a second user for providers in bot homes; an org-private network; the pool
  sandbox.
- The dashboard files in §10.5 and the CLI in §11.

---

## 13. Build slices

Each slice can be used and tested on its own. Each adds its rows to
`docs/code/test-coverage.md` and runs the gates its parts name: `pnpm test:code`,
`pnpm test:agents`, `cargo test -p rolld --test auth`, `pnpm test:mcp-sweep` after new tools.
New Rust tests for bots go in a new `code-control/tests/bots.rs`, because no existing file covers
bots. Agents-side tests go in their existing files.

| # | Slice | Usable result | Tests (one per behaviour) | Sample data? |
| --- | --- | --- | --- | --- |
| 1 | **Bots as records** | Make, list and edit bots. Profile, Bots tab, avatar. Tokens need a bot. `BotCaller` rights. | `bots.rs`: `a_bots_rights_are_the_least_of_its_own_and_its_askers`, `an_agent_token_needs_a_bot`. `routes.rs`: the auth matrix. `bots-api.test.ts`: fixture round trip. | UI: yes, on fixtures |
| 2 | **Comments, mentions, acks** | Comments on changes and issues. A writer's mention acks in the same request and makes a tracking comment. Nothing runs yet ("Queued"). | `bots.rs`: `a_writers_mention_acks_in_its_own_request`, `a_readers_mention_starts_nothing`. `webhooks.rs`: `comment` event. | UI: yes |
| 3 | **Turns on a daemon** | A mention or chat runs on `owner_plan` or `endpoint` and reports. Stop works. | `agents.rs`: `a_mention_runs_a_turn_on_the_fake_provider_and_reports`, `stop_interrupts_and_says_what_was_kept`, `a_run_without_its_report_fails_visibly`. `roll-cli/tests/agent.rs`: end to end. | no |
| 4 | **Authority** | `bot_authored` blocker. Bots push only their own branches, and never approve, land or resolve others' threads. Untrusted config flags. | `queue.rs`: `a_bots_change_needs_a_persons_approval`. `git.rs`: `a_bot_pushes_only_its_own_branches`. `routes.rs`: the refusals. `claude.rs`/`codex.rs` transcripts: the flags. | no |
| 5 | **Delegate, review, checks** | Delegate an issue. Request a bot's review. Failed checks wake the bot. | `bots.rs`: `delegating_an_issue_opens_a_session`, `a_failed_check_wakes_the_bot_at_most_three_times`. `reviewer.rs`: `a_bot_reviewer_never_approves`. | no |
| 6 | **Instructions and memory** | Revisions, memory with provenance, "Loaded". | `bots.rs`: `private_memory_never_loads_in_a_public_repo`. | UI: yes |
| 7 | **Settings and each asker's plan** | §3 in full. Member setup. Teammates on personal bots. Seats. | `bots.rs`: `every_turn_records_the_setting_that_chose_its_credential` (one table-driven test), `a_teammate_on_a_personal_bot_asks_its_person`, `an_asker_without_a_plan_is_offered_setup_never_another_plan`, `unattended_work_never_runs_on_an_askers_plan`. `bot-state.test.ts`: runs on text. | UI: yes |
| 8 | **Pacing, budgets, caps, stops** | 80% pacing, 2 live per plan, reservations, caps, emergency stop. | `bots.rs`: `unattended_turns_wait_at_80_percent_until_the_reset`, `money_is_reserved_before_dispatch`, `emergency_stop_stops_every_session`. | no |
| 9 | **The pool** | Create a pool, members add accounts, admins route, bots run on it, caps turn accounts off. | `agent-host/tests/pool.rs`, against a fake management API: `setup_writes_the_fixed_config`, `the_daemon_has_no_way_to_download_a_sign_in`, `a_member_cap_turns_the_account_off_until_the_reset`. `bots.rs`: `pool_turns_hold_when_every_account_is_limited`. Opt-in Docker: the pinned CLIProxyAPI with a fake upstream. | admin UI: yes |
| 9b | The org's machines on the pool | A relay-forwarded port to the pool's machine, for bot homes and the machines an admin puts on it. | `relay.rs`: `a_machine_on_the_pool_reaches_it_through_the_relay`, `streams_open_only_to_the_pool_from_machines_on_it`; `bots.rs`: `machines_join_and_leave_the_pool`. | no |
| 10 | **Leads** | Plans, approval, children, blockers, the sweep, done checks, the digest. | `bots.rs`: `a_lead_cannot_publish_code`, `the_sweep_wakes_a_lead_only_when_its_subtree_changed`, `a_child_is_done_only_landed_green_and_reviewed`. | goal UI: yes |
| 11 | **More ways in** | Palette, mention list, Slack and Discord, schedules, webhooks. | `chatops.rs`: `a_slack_mention_of_a_bot_starts_a_turn`. | no |

Order: 1 → 2 → 3, then 4 before any outside use. 5–8 in any order. 9 and 10 after 7. UI work
for 1, 2, 6, 7, 9 and 10 can start on fixtures built from §10.6's types, before their routes
exist.

---

## 14. Open questions

1. **Handles that are people's names.** I recommend refusing, at creation, a handle that is the
   name of a person with access to the owner's repos. After that, `@x` in the owner's repos
   means the bot, and the mention list marks it.
2. **Does the pool sandbox sleep?** I recommend sleeping after 30 minutes idle and waking on a
   pool turn. Measure the wake time in slice 9, and keep it awake during work hours if the wake
   is over 10 s.
3. **The honest Claude entrypoint.** Today it's `sdk-ts` (`claude.rs:65,488`). I recommend not
   setting `CLAUDE_CODE_ENTRYPOINT` at all, so the unmodified CLI reports itself. Check that on
   a subscription and on a key before shipping. T3 Code's own value reportedly changed billing
   on API keys.
4. **Second person by default.** I recommend off, so the asker can approve the bot's change.
   Orgs that want two people turn it on.
5. **Members' own agents on the pool** (slice 9b). Built for the org's machines, on an admin's
   say (§6.3, "Machines on the pool"). A member's personal machines are still open: they're
   another owner's, and the relay splices only one owner's links.
6. **Plan-included API credits.** I recommend linking to the provider's console from the note,
   and not adding a flow of roll's own.
7. **Bots in other owners' repos as outside contributors.** I recommend not doing this in v1: a
   bot acts only where its owner or person has write access.

---

## 15. Where I'd change the brief

1. **Profile URL: `/{owner}/@{handle}`, not `/{owner}/bots/{handle}`.** There are no reserved
   repo names today: `names::repo` checks only characters and length (`crates/code-control/src/names.rs`).
   Reserving `bots` means:
   - a new list checked at three call sites (`service.rs:99`, `339`, `439`),
   - a dashboard mirror and a test,
   - refusing every import or mirror of a repo named `bots`, a common name.

   `@` can't appear in a repo name, so `/{owner}/@{handle}` can never collide, and it reads as
   the mention. The Bots tab stays `?tab=bots`.
2. **"The bot's rights ∩ the person's" needs a new caller, not a token name.** An org's
   `agent:` token is the org today (`owns`, `service.rs:148`), and a person's has no orgs
   (`lib.rs:868-877`). §4.1's `BotCaller` makes the intersection real.
3. **Bot homes in sandboxes need a second user.** A sandbox is "one trust domain"
   (docs/code/agents.md:1522-1523), so a prompt-injected agent can read the daemon's `rlm_` and
   a git process's `rlg_`. §7.3 splits the users, and §6.3 keeps the pool out of bot sandboxes
   entirely.
4. **Show the pool's plain line to members too.** The brief puts it at pool creation. The
   account at risk is the member's, not the admin's, so the same line appears when a member adds
   an account. It's still no gate and no acknowledgement.
5. **Leaving the pool isn't a setting.** The brief lists "can leave at any time" among the
   org's settings. A sign-in is its person's, so a member can always take theirs out. The
   setting is only whether admins may also add accounts the org owns (`join_policy`).
6. **Requirement 2 and the pool.** "Nothing roll does may get a customer's provider account
   banned" can't hold for pooled sign-ins: every provider's terms tie an account to one person
   (Appendix A). The owner accepted this. The design states it plainly and keeps requirement 2
   everywhere else: hosted sign-in switches, pacing, honest client identity, no cloaking.
   roll's own exposure for offering the setup is ops item 1 (§6.9).
7. **The pool moves a request to another account after a 429.** That's what CLIProxyAPI does
   on a quota error (Appendix B), and the gateway forbids exactly that for keys (AGENTS.md:562,
   "another key of the same provider after a 429"). The amendment in §16 names the pool as the
   exception rather than leaving the two rules in conflict.
8. **The proxy disguises clients by default.** CLIProxyAPI presents non-Claude-Code clients as
   Claude Code unless told not to (its `config.example.yaml`, `disable-claude-cloak-mode` and
   `cloak.mode`). roll's config turns it off, so "a client presented as another" stays
   absolute (§6.3).
9. **A lead doesn't close its goal.** Done is as the brief says, checked in code (§5.7). But
   closing the goal is a `review_ready` request to the person, for the same reason bots don't
   land.
10. **Mid-run messages from a different person aren't steers.** They become a queued turn on
    that person's credential and rights. A steer would run them under the first asker's.
11. **"2 live sessions per subscription" carries over to the pool** as 2 per ready account
    (`max_live`).

---

## 16. AGENTS.md amendments

These are for the owner to apply. I haven't edited AGENTS.md.

**1. Agents, the provider credentials bullet** (AGENTS.md:529-530). Replace "The daemon runs
the user's own installed provider CLIs with their own logins. Never read, copy, relay in the
clear or pool a provider credential (no subscription proxying)." with:

> The daemon runs the user's own installed provider CLIs with their own logins. Never read, copy
> or relay in the clear a provider credential. The one exception to "no pooling" is an org's own
> pool (docs/code/bots.md, "The org's pool"): a CLIProxyAPI instance on the org's pool host (its
> private sandbox or a machine it named). Its sign-ins live only there, its daemon reaches the
> proxy's management API only through the fixed `pool.*` commands and never downloads, uploads
> or logs a sign-in, its cloaking is off, and its client keys are sealed to each daemon like
> endpoint keys. Absolute, pool or not: roll's control plane, relay and database never hold a
> provider credential; nothing is shared across owners; a key is sealed end to end.

**2. Agents, the gateway bullet** (AGENTS.md:561-563). Replace "Never: a consumer-subscription
login as an upstream, a client presented as another, or another key of the same provider after
a 429." with:

> Never: a consumer-subscription login as an upstream (the gateway is API keys only; an org's
> subscriptions go through its pool, never the gateway), a client presented as another, or
> another key of the same provider after a 429 (an org's pool moving a request to another of its
> accounts is the pool's own routing, which the org chose).

**3. A new bullet under "Code"**, after "Reviews":

> Bots (docs/code/bots.md) are records under an owner (`bots`); a token named `agent:<handle>`
> needs one. A bot acts at the least of its own access, its asker's rights and (personal bots)
> its person's, all read on every request (`BotCaller`); it pushes only to `bot/<handle>/…` or
> the change it was asked on, never approves, lands or resolves another's thread, and its
> changes are blocked by `bot_authored` until a person approves. Which credential a turn uses is
> settings (owner, bot, member) read at dispatch, never cached, and every turn records the
> setting that decided it. Planning turns have no code grants. Direct chats may code. Wake-ups are
> durable (`bot_inbox`, written in the same write as their cause); never drive a bot from the
> broadcast channel. Tests: `code-control/tests/bots.rs`, pool tests in
> `agent-host/tests/pool.rs`.

**4. Brand, a line under the avatars' rule** (wherever person and org avatars are described
when this lands):

> A bot's avatar is a face in a hexagon (`BotAvatar`, `lib/bot-face.ts`), never blocks
> like a person's or an org's, and always has the "bot" chip beside its name.

docs/code/agents.md says roll never pools at lines 533, 1261 and 1698. Those lines change with
amendment 1, when slice 9 lands.

---

## Appendix A: what the providers say

Read on 2026-12-06. The quotes are as recorded in the research for this design (the accounts
report, Parts 2 and 3). Re-read them before relying on them (§6.9).

| Provider | What its terms say | Source | What roll does by default |
| --- | --- | --- | --- |
| Anthropic | You may not "resell, proxy … including services that route requests through consumer subscriptions". | Usage Policy | personal plans on the person's own home; the pool only when an org makes one |
| Anthropic | Third parties "may not collect, store, or intermediate Claude.ai credentials". The same page doesn't prevent "an end user from signing in to the unmodified Claude Code binary with their own Claude subscription, including where a platform hosts Claude Code", if the platform has the Commercial Terms and does "not pay for, resell, or intermediate Claude usage". | Claude Code legal and compliance page (hosted-platform sentence added late August 2026) | sign-ins never reach roll's systems; hosted sign-in switch on for one owner's sandbox |
| Anthropic | You may not "make your Account available to anyone else". | Consumer terms | teammates' turns default to asking the person (`ask_owner`) |
| Anthropic | Max, Ultra and Team plans include monthly API credits, used with an API key from the Console org linked to the plan. | Help centre 15036540 and 17154008, updated Oct 7 2026 | listed as a key option (§6.5) |
| OpenAI | "You may not share your account credentials or make your account available to anyone else." Device sign-in on a headless machine is documented ("only one machine or serialized job stream"). Plan use in "paid or remotely hosted" apps goes through the Sign in with ChatGPT partner programme. | Terms of use; Codex and Sign in with ChatGPT docs | hosted sign-in on, with the quota note; ops applies to the programme |
| Google | No use as "a raw model proxy for an external agent loop"; no "sharing, pooling, or reselling individual entitlements". Antigravity headless use is documented for CI. | Gemini / Antigravity terms (changed 2026-12-01) | hosted sign-in switch off; never Gemini CLI OAuth in the harness |
| xAI | `grok login --device-auth` is documented "for headless or remote environments". | Grok CLI docs | hosted sign-in on |
| GitHub | "A single login may not be shared by multiple people." A token with Copilot Requests is "billed to a specific user's Copilot seat". | Copilot terms and docs | hosted sign-in on; one login per person |

The report's incidents table (§2.2) lists accounts limited or closed for third-party
subscription use in 2026. It's the reason for the line at pool creation.

## Appendix B: CLIProxyAPI, as confirmed

I read the source at commit `b2e9927fc1f8be7e4c801f1bec58a8fe6c2a3f00` (2026-12-06) without
running it. The paths are in its repo.

| Fact | Where |
| --- | --- |
| MIT licence | `LICENSE` |
| Proxies several CLI accounts per provider: Claude, Codex, Antigravity/Gemini, xAI, Kimi, Meta, Devin, Copilot | `README.md`; `docs/management-api-v8.md` (OAuth providers) |
| Management API at `/v8/management`, `Authorization: Bearer <key>` or `X-Management-Key`. The key is hashed on start. With an empty key the API is off (404). `allow-remote: false` keeps it on localhost only. A control panel can be turned off. | `config.example.yaml` (`management:`); `docs/management-api-v8.md` "Access" |
| Adding an account: `GET /oauth/auth-url?provider=…` returns a URL and a `state`; `POST /oauth/callback` takes the pasted `redirect_url` on remote deployments; poll `GET /oauth/status?state=` until `ok`/`error`; `DELETE /oauth/session` cancels; sessions last 5 minutes | `docs/management-api-v8.md` "OAuth" |
| Accounts: `GET/POST/DELETE /credentials`; `PATCH /credentials/status` (on/off); `PATCH /credentials/fields`; `POST /credentials/refresh`, `/credentials/verify` | the same, "Operational endpoints" |
| **Dangerous, never called by roll**: `GET /credentials/download` (a credential file), `POST /credentials` (upload), `POST /requests/api-call` (an authenticated upstream call), `/observability/logs*` | the same |
| Health per credential, non-secret: `requires_sign_in`, `renewal_state`, `recovery_stage` (including `quota_blocked`), `refresh_error` (sanitised), `next_action` | the same, the Codex summary table |
| Per-credential quota: the proxy keeps the rate-limit signals the provider sent in its responses, for Claude, Codex and Devin, and lists them under `quota` in `GET /credentials` | `sdk/cliproxy/auth/quota_signals.go:18`; `internal/api/handlers/management/auth_files.go:713` |
| Routing: `round-robin` (default), `weighted-round-robin`, `fill-first`; a larger per-credential `priority` wins; `weight` for weighted; optional session affinity, rebinding on `any`, `quota` or `never` | `config.example.yaml` (`routing:`) |
| At a limit: quota and auth errors (429, 401/402/403) move the request to another credential and cool the first one down; transient errors cool down (60 s default); retries are bounded (`request-retry`, `max-retry-interval`); `POST /routing/cooldown/reset` | `config.example.yaml` (`retry:`, `cooldown:`); `docs/management-api-v8.md` |
| Usage: per client key (`GET /observability/usage/api-keys`), with statistics off by default (`usage-statistics-enabled: false`). Per-credential token totals: **not confirmed**. Per-credential recent request counts appear in the credential list's tests (`auth_files_recent_requests_test.go`), and the exact field is to be checked in slice 9. | `config.example.yaml`; `docs/management-api-v8.md` |
| Client keys: `/config/access/api-keys` | `docs/management-api-v8.md` "Configuration endpoints" |
| **Cloaking**: by default it disguises clients that aren't Claude Code as Claude Code (headers, entrypoint, device profile). `disable-claude-cloak-mode`, `disable-codex-cloaking` and per-key `cloak.mode: never` turn it off. | `config.example.yaml` (`upstream.claude`, `header-defaults`, `cloak:`) |
| Request logs are off by default (`request-log: false`) | `config.example.yaml` |
