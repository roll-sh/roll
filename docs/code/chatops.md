# roll code chat ops

roll's agents, driven and heard from where people talk: Slack, Discord and GitHub. Each one plugs
into automations (docs/code/automations.md) as a **trigger source** and **steps**, so "what happens
when someone types `/roll`" is an automation the owner can read and change, not hidden behaviour.

Code: `crates/code-chat` (the platforms' wire: signatures, OAuth, Web API clients, payload parsing,
Block Kit and Discord components; no roll types) and `crates/code-control/src/chatops/` (installs,
the durable action queue, bindings, triggers, steps, routes, other products' cards). GitHub's side reuses the App in
`crates/code-github` and `crates/code-control/src/github/`.

## The key flow

```
/roll fix the flaky login test           (Slack: a slash command, a mention, a reaction 🤖, a message)
  → chat_actions (verified, recorded once)  → automation inbox: slack/command
  → automation "/roll in Slack":  agent.start (build-box)  →  slack.status
      status message in the thread:   ● Running · 4 steps · running npm test
                                      ✓ npm install  ✓ edit src/login.ts  … npm test
      request card:  "Run the migration"  [Approve] [Decline] [Stop]   ← request.respond
      a reply in the thread           → message.send (steer) to the agent
      done:  ✓ Done · 9 steps   [Open in roll] [acme/app#12]
```

## Installs and who may drive roll

- **Slack.** `POST /v1/code/agents/{owner}/integrations/slack/install` returns Slack's OAuth v2
  authorize URL (bot scopes in `code_chat::slack::BOT_SCOPES`) with a one-time state (ten minutes).
  Slack sends the user to `GET /v1/code/chat/slack/oauth`. The state names the owner, and
  `oauth.v2.access` names the workspace (never the redirect's query). The bot token is sealed with
  `ROLL_SECRET_KEY` to the install, and it is never returned, logged or `Debug`-printed.
  Org-level installs are refused. Besides what the bot does, roll asks for `channels:read`,
  `groups:read`, `users:read` and `usergroups:read` so the dashboard's pickers can list the
  workspace's channels, people and user groups (`GET /v1/code/agents/{owner}/lookup/slack/…`,
  docs/code/http-api.md, "Lookups"). A workspace installed before roll asked for them keeps its
  old grant: its pickers say "Reconnect Slack" until someone installs it again (Add another, the
  same workspace), and ids can still be typed.
- **Discord.** The bot install (`bot applications.commands`). The guild comes from the OAuth token
  exchange's answer; a `guild_id` in the redirect is ignored. One bot token for the server lives in
  its config, and `/roll` is registered in the guild. The pickers list a server's channels and
  roles as the bot; listing members needs the application's Server Members Intent (Developer
  Portal, Bot), and only servers the owner installed it in are ever looked up. Since one bot
  serves every install, whatever posts or edits a message for an install (approval cards, roll
  secrets' notices and roll search's, the `discord.post` step) first asks Discord which server the
  channel is in (`GET /channels/{id}`) and refuses a channel outside the install's own, or a DM.
  A `discord.post` step's `user` DM goes only to a member of the install's server (`GET
  /guilds/{guild}/members/{user}`); the bot could otherwise DM anyone who shares any server with it.
- **One owner per workspace or server** (`UNIQUE (platform, team_id)`). Everything that comes from
  the workspace is that owner's. Another owner installing it gets a conflict.
- **Who may drive roll** is the install's: the installer (Slack's `authed_user`; Discord doesn't
  tell, so its list starts empty) and `members` (platform user ids). With `anyone` set, it is
  everyone in the workspace. Edit them with `PATCH …/integrations/{platform}/{id}`. Everyone
  else's commands, clicks and replies run nothing. They get an ephemeral "only people the roll
  owner allows".
- `app_uninstalled` and `tokens_revoked` forget the install.

## Inbound, durably

The platforms' endpoints (`/v1/code/chat/…`) are global, like GitHub's webhook: any node answers
them.

1. **Verify.** Slack: signing secret v0 (`v0:<timestamp>:<body>`, HMAC-SHA256, constant-time
   compare). Discord: Ed25519 over `timestamp + body`. Both refuse a timestamp more than five
   minutes off, which stops replays.
2. **Record.** The request goes into `chat_actions` with the platform's own id as its key:
   `slack:event:<event_id>`, `slack:command:<trigger_id>`, `slack:interaction:<body hash>`,
   `discord:<interaction id>`. Slack's retries (`X-Slack-Retry-Num`) and any redelivery are the same
   key, recorded once.
3. **Acknowledge.** Slack within its three seconds; Discord with its interaction answer (a pong, an
   ephemeral line, a deferred update, or a modal).
4. **Handle.** A worker on each node claims due actions by compare-and-swap on `next_at` (as GitHub
   deliveries do). It retries with backoff (six attempts) and keeps handled ones three days. A node
   that dies holding one leaves it due when the claim lapses.

What an action becomes:

- **A trigger event** in the owner's automation inbox (`Code::automation_event`), keyed
  `slack:<team>:<id>`. This happens only if the user may drive roll and an enabled automation
  listens for that kind (`automation_listens`), so a busy channel never fills the inbox. Mentions
  and reactions get a 👀.
- **A steer.** A message in a chat thread bound to an agent thread (Slack: any reply in it;
  Discord: the status card's Reply button, which opens a modal) becomes `message.send` with
  `mode: steer`. Slack sends a mention in a thread twice (the mention and the message); both carry
  one command id, so the agent hears it once.
- **An answer.** A request card's button, select or modal becomes `request.respond` with the
  decision or answers.

Answers and steers act as the automation that made the binding, through roll's API (`Code::automation_api`: a
call token like steps' own, docs/code/automations.md "Steps act through the API"). So the agent
policy and cluster routing are the API's. An automation that runs as an agent can steer but can't
answer approvals, because `request.respond` is the owner's. Command ids come from the action's key,
so a retried action sends the same command once.

An automation saved by a token that had read outside text or private data keeps those flow guard
marks for good (docs/mcp.md, "Hand-offs carry the marks"), and its answers and steers carry them
on their API requests as of now, as its steps' do: a bot turn they start or message, or an agent
grant they mint, starts with them. A person saving the automation in their signed-in session clears
them. With an outside step (`slack.*`, `discord.*`, `github.*`, `webhook`, …) an agent can't save
one while both marks are live: `/v1/mcp` asks, `/v1/code/mcp` refuses.

## Bindings and cards

- `chat_threads` binds a chat thread (Slack's `thread_ts`, or Discord's status message) to an
  agent thread (machine and thread) and to the automation (and `run_as`) it acts as.
- `chat_notes` binds a Slack thread to a preview note (its review and change) and the
  automation (and `run_as`) its replies are made as: a message there is the note's reply, never a
  steer or a trigger event.
- `chat_requests` ties each posted request card to the agent's request. A click is checked
  against its card, its card's binding, and the install it came from (a card is only answered
  from the workspace it was posted in). The click reads the request from the mirror: one that is
  already answered (anywhere) is shown as answered instead.
- The cards are platform-neutral (`code_chat::card`). `chatops/cards.rs` builds them from the
  mirror: the status shows the thread's title, its state (starting, running, waiting on you,
  done, failed, stopped), the newest run's steps (its tool calls), the activity line, links (the
  thread in the dashboard, the change it published), and why it failed. Approvals become buttons
  for exactly the request's decisions (Approve, Approve for session, Decline, Stop); one whose command
  doesn't fit the card, that changes files (their names don't say what changes), or that sends
  something the card doesn't show has no Approve there and is answered in roll, and "Approve for
  session" is there only when the agent says what it lets through (OpenCode does). Questions
  become selects (multi-selects when `multi`) or free-text inputs, plus Submit. Discord sends one
  component per interaction, so its picks are remembered until Submit.

## Other products' cards

Another product of roll's can post a card with buttons through an install and get the presses
back (`chatops/product.rs`): roll apps does, for deployments waiting to go live, held rollouts and
crash loops (docs/apps/README.md, "Answering from Slack or Discord"). roll code knows nothing of
what a button does: it carries the product's value (`p:<product>:<value>`, at most 100 bytes) and
hands a press to the hook the host set (`Code::on_product_press`).

- **A press** is verified, recorded and handled like every action. It counts only from the
  install's members (as above), and only once the member's chat identity is linked to a roll
  account.
- **Linking** is the person's own. A member roll doesn't know yet is answered, alone (Slack: an
  ephemeral message; Discord: the interaction's ephemeral answer), with a link that works once, for
  fifteen minutes (`chat_link_codes`, only its hash kept; a new one replaces the last). It opens
  `{web}/dashboard/chat-link?code=…`, which names the workspace and the chat user it would tie to
  the signed-in account before they confirm (`GET /v1/code/chat/link-codes/{code}`, then `POST
  /v1/code/chat/links`): a link someone else sent ties nothing unseen. A session only, never a
  token (a leaked one would tie an attacker's chat user to the account for good; a session's own
  grant, `GrantKind::Session`, is the person). The owner who
  manages the install can't name who a chat user is: whoever could might press as someone else.
  A person sees and removes their links on the same page (`GET`, `DELETE /v1/code/chat/links`);
  removing the install, or taking the member off it, ends their presses too, and so does an
  admin cutting the person off (docs/permissions.md, "Cutting a person off"): rolld's
  `chat_links` hook unlinks every chat user of theirs (`Code::end_chat_links`), each recorded as
  a `chat.unlink` by the admin.
- **A link is a standing credential**: whoever uses that chat user acts as the account until it's
  unlinked. So making one takes what making a roll token does, and tells the account:
  - a session that proved who it is in the last two hours (sudo mode, docs/accounts.md): 403
    `{code: "reauth_required"}` otherwise, which the dashboard answers with "Confirm it's you" and
    runs once more (`withReauth`). A stolen cookie, or a moment at someone's unlocked browser,
    links nothing. Without accounts (`Code::set_chat_accounts` unset) nothing links at all;
  - one chat user an install for an account (`chat_people`'s unique `(install_id, account)`): a
    second is a 409 until the first is unlinked, and the confirm page says so before they try
    (`linked` on the code's preview);
  - mail to the account (`Sessions::tell`: the chat user, the workspace, where to unlink it), and
    to the account that chat user was linked to before, when it was someone else's;
  - an entry in roll's audit log and the person's own security log (`chat.link`, `chat.unlink`,
    product `accounts`): the link, the install, the platform, the workspace and the chat user.
  Slack's profile email isn't compared with the account's: reading it needs the
  `users:read.email` scope, which installs don't have.
- **The product** gets the press with the person's account (`usr_…`), the install it came from,
  the chat user's id and how the platform names them, and acts as that person: roll apps calls its
  own route through rolld's gate with `roll_auth::ActAsPerson`, so what the person may do signed
  in, as they are now, is what the press may do. An admin's press acts as the operator, as an
  admin's session does: whatever an admin may do signed in, on any project, not only what the
  card is about. The product records who pressed with the install and the chat user (roll apps:
  `audit.chat.pressed`). What it returns is told to the person who pressed, alone (Slack: an
  ephemeral message; Discord, where the press was acknowledged already: a follow-up through the
  interaction's token, `POST /webhooks/{application}/{token}` with `flags: 64`); a failure it
  calls transient is tried again as any action is, so a product never calls one once it acted
  (roll apps takes its card first and never repeats a call whose end it doesn't know).
- Access approvals (docs/permissions.md, "Approvals in chat") are older and stay as they are: the
  operator names their approvers and, for those who have one, their accounts.

## Asking a bot

A bot (docs/code/bots.md) is asked from chat by name (`chatops/bots.rs`): `@roll @rev look at the
login page` in Slack (the first mention, `@handle` or `@owner/handle`, that names a bot of the
install's owner, or of the owner it names), or `/roll prompt: @rev …` in Discord. A mention that
names no bot stays the `mention` trigger's.

- **As the person.** Only the install's members, and only once their chat identity is linked to
  their roll account (as a product card's press: a member roll doesn't know yet gets the link,
  alone). The session is opened through the API as that person (`Code::as_person`: rolld's gate
  with `roll_auth::ActAsPerson`, decided as their session would be, now; roll code on its own asks
  roll's accounts who they are now, and the company's sign-in policy, `acting_lacks`). So who may
  ask which bot, and on which repo, is the bots API's own (`POST …/bots/{handle}/sessions`, a
  `chat` subject, keyed by the message so a redelivery is the same turn), never chat ops'. A
  refusal is told to the person alone.
- **The thread** is bound to the session (`chat_bot_threads`). In Slack a reply there (with or
  without a mention) is `POST …/sessions/{id}/messages` as whoever wrote it, keyed by its `ts` (a
  mention in a thread comes as two events: one turn). An ended session says so. Discord's bot sees
  no messages: each `/roll prompt: @rev …` is a session of its own.
- **The report** of every turn of a bound session goes back to the thread: the write that ends the
  turn queues a chat action (`<platform>.bot_report`, keyed by the turn), handled at once and
  tried again like any. It's the bot's summary (or why it stopped), what it changed and left, and
  the session's page; model output, so escaped for the platform and mentioning nobody.

## Rollie: talking to your bots in Slack

roll's public Slack app is **Rollie**, and it's a Slack agent: it sits in Slack's agent entry point
(the top bar and the split view), and its Messages tab is where a person talks to their roll bots
and watches them think (`chatops/agent.rs`, the wire in `code_chat::slack::agent`).

- **A message there** (the DM with Rollie: `message.im`, each top-level message a conversation of
  its own, its replies the same conversation) is a message in the person's chat with a bot, through
  the API as them, exactly as in "Asking a bot" above: only the install's members, only once their
  chat identity is linked (a member roll doesn't know gets the link), and who may talk to which bot
  is the bots API's. A new conversation is with the bot its message names first (`@rev`,
  `@owner/rev`), else the one the person talked to last here, else the first `GET …/bots` lists for
  them; it stays bound to that bot's chat (`chat_bot_threads`). One that names nothing and finds no
  bot says how to make one.
- **Status.** As soon as the message is recorded the conversation is `processing`
  (`agents.sessions.setStatus`); `suspended` while a request waits on the person; `active` when the
  turn ends however it ends (done, failed, stopped, refused, held), and when nothing ran (a refusal,
  no bot). Workspaces without Slack's agent features refuse the call: that's only logged.
- **Following the turn** is a chat action of its own (`slack.agent_follow`, keyed by the turn,
  queued with the message and again by the write that ends the turn): durable, claimed by one node,
  run again every second and a half while the turn works (every fifteen while it's held), each
  look a fresh claim (`Handled::Again`, which doesn't count as an attempt). It streams the run's
  words and its steps (`chat.startStream`, `chat.appendStream`; steps are `task_update` chunks)
  and stops the stream with the turn's status. A message is ended and a new one started before it
  would hold 12,000 characters or reach Slack's ten minutes; a stream Slack ended (or the person
  stopped) carries on in a new one. Where Slack refuses streams the answer is posted and edited
  instead (`chat.postMessage`, `chat.update`). What went out is recorded after each call
  (`chat_agent_turns`), so a follower another node picks up after a restart goes on where it was;
  a crash between Slack's answer and that record can repeat one piece.
- **The end** is the report (its summary unless the bot already wrote it, what it changed and
  left) and a link to the chat in roll, in the same message.
- **Never left spinning.** A follower that gives up (six failed tries, or ten minutes past the
  turn's end) queues `slack.agent_idle`, which only sets `active`; past that, Slack's own hour ends
  `processing`. The follower sets `processing` again every 45 minutes of a long turn.
- **Requests** (an approval, a question) are cards with a button per option (an approval the card
  can't show whole or an older roll asked, and a plan, keep only their no, and say to open it in roll) and "Answer in words"
  (a modal), posted once each in the conversation; a press answers as the person who pressed,
  through the API (`POST …/bots/requests/{id}/answer`), and the card says who answered (by their
  Slack name, mentioning nobody). One answered in roll is marked answered too.
- **Stop** (`agent_session_stopped`) is `POST …/bots/{handle}/chat/stop` as the person who
  pressed it; the conversation is `active` at once.
- **Titles.** roll names a new conversation `@rev · <its first words>`
  (`agents.sessions.rename`). Once the person renames it (`agent_session_title_changed` with a
  title roll didn't set) roll leaves it alone.
- **Suggested prompts** are dynamic: opening the Messages tab
  (`app_home_opened`, tab `messages`) lists up to four of the bots the person can talk to
  (`assistant.threads.setSuggestedPrompts`, at most every ten minutes a person). That's why the
  manifest has no static `suggested_prompts`: Slack refuses dynamic ones when it does.
- **Context.** `app_context_changed` isn't used: it names no person or conversation, and the
  bots can't read Slack, so there's nothing safe to do with the channel someone is looking at.
- **Model output** is escaped for Slack's markdown: `&`, `<` and `>` as entities (no mention, no
  broadcast, no hidden link) and a markdown link's target shown as written.
- **Unknown events** (any type roll doesn't handle, or a known one in a shape it can't read) are
  acknowledged with 200 and dropped, so Slack never retries them.

### Rollie's manifest

The app is made from this manifest (api.slack.com/apps → Create New App → From a manifest). The
scopes and events are `code_chat::slack::BOT_SCOPES` and `BOT_EVENTS`, and a test fails when they
drift.

```yaml
# Rollie's manifest
display_information:
  name: Rollie
  description: Talk to your roll bots in Slack.
  long_description: Rollie brings your roll bots into Slack. Ask one in Rollie's messages, follow it as it works, answer what it asks and stop it, or drive roll's agents with /roll, mentions and reactions in your channels. roll keeps the code rolling.
  background_color: "#000000"
features:
  app_home:
    home_tab_enabled: false
    messages_tab_enabled: true
    messages_tab_read_only_enabled: false
  bot_user:
    display_name: Rollie
    always_online: true
  agent_view:
    agent_description: Ask your roll bots anything. They work in your repos and answer here.
  slash_commands:
    - command: /roll
      url: https://api.roll.sh/v1/code/chat/slack/commands
      description: Ask roll's agents
      usage_hint: fix the flaky login test
      should_escape: false
oauth_config:
  redirect_urls:
    - https://api.roll.sh/v1/code/chat/slack/oauth
  scopes:
    bot:
      - app_mentions:read
      - channels:history
      - groups:history
      - im:history
      - mpim:history
      - chat:write
      - commands
      - reactions:read
      - reactions:write
      - im:write
      - users:read
      - channels:read
      - groups:read
      - usergroups:read
      - assistant:write
settings:
  event_subscriptions:
    request_url: https://api.roll.sh/v1/code/chat/slack/events
    bot_events:
      - app_mention
      - message.channels
      - message.groups
      - message.im
      - reaction_added
      - app_uninstalled
      - tokens_revoked
      - app_home_opened
      - agent_session_stopped
      - agent_session_title_changed
  interactivity:
    is_enabled: true
    request_url: https://api.roll.sh/v1/code/chat/slack/interactions
  org_deploy_enabled: false
  socket_mode_enabled: false
  token_rotation_enabled: false
```

### Public distribution

1. In the app's settings, **Manage Distribution**: check every item of "Share Your App with Other
   Workspaces" (the redirect URL above is HTTPS, nothing is hard-coded), remove any, then
   **Activate Public Distribution**.
2. Put the app's Client ID, Client Secret and Signing Secret where roll reads them
   (`ROLL_SLACK_*` below; on roll's cloud, the `SlackClientId` parameter and the
   `roll-cloud/slack` secret of `deploy/cloud/aws/roll-cloud.yaml`).
3. People install it from roll (Integrations → Slack), which sends them through Slack's OAuth to
   `https://api.roll.sh/v1/code/chat/slack/oauth`. Listing it in the Slack Marketplace is a
   separate review and isn't needed to install it.

## Triggers

| Source | Events | Data | Config |
| --- | --- | --- | --- |
| `slack` | `command` (`/roll …`), `mention`, `message` (watched channels), `reaction` | `team, channel, user, text, prompt, ts, thread_ts`; `reaction`, `author` | `team`, `channels` (needed for `message`), `reactions` (default `robot_face`) |
| `discord` | `command` (`/roll prompt:…`) | `guild, channel, user, user_name, prompt` | `guild`, `channels` |
| `github` | `issue.opened`, `issue.labeled`, `comment.mention`, `review.requested`, `check.failed` | `repo, number, title, body, labels, author, author_association, trusted_author, prompt, is_pr, change, reviewer, check, branch, on_default, sha, pr, url` | `repos`, `labels`, `branches`, `anyone` |

roll code's own events (changes, landings, checks, work items, broken main, which arrive as `work`
items) are the built-in `code` trigger's (docs/code/automations.md).

## Steps

| Step | What it does |
| --- | --- |
| `slack.post` / `slack.reply` / `slack.dm` | Post text or Block Kit (`blocks`, whose strings are templates) to a channel, the event's thread, or a person. Posted once per run and step (`chat_marks`). |
| `slack.update` | Edit a message an earlier step posted (`ts`). |
| `slack.status` | Follow an agent thread in Slack: the live status message, request cards, the binding. Waits (thread records wake the run) until the thread's work ends; 48 h timeout. Output `channel, ts, thread_ts, status, title, change, failed`. |
| `slack.note` | On a change's `review` event: a note left on its preview's pages (docs/previews.md, "Feedback on the preview page") is posted to `channel` as its own message, once, and its thread is bound to the note (`chat_notes`). A reply in the thread, from someone the install allows, becomes the note's reply on the change ("— <their Slack name>, in Slack"), made as the automation through the API; a reply on the page goes into the thread. Replies from Slack aren't posted back; other reviews are left alone. Output `posted, channel, ts, note`. |
| `slack.notify` | A notice about an agent (by default the agent event's thread) to a channel or a DM: the status card, and cards with buttons for what it waits on. Bound, so a reply steers. |
| `discord.post`, `discord.status`, `discord.notify` | The same for Discord. Requests are replies to the status message, and the status has a Reply button. |
| `github.comment` | Comment on an issue or pull request (the event's by default). Made once per run and step. |
| `github.label` | Add or remove labels (one that isn't there is fine). |
| `github.status` | Set a commit status (`pending`, `success`, `failure`, `error`; context `roll/automation` by default). |
| `github.pr` | Open a pull request from a roll change, for example `steps.publish.change`. It pushes the change's head as its branch (or `roll/change-<n>`), opens the pull request into the default branch (or finds the open one), and links the change to it so its webhook finds the change. A branch that's the default one on GitHub is never pushed over: the step fails and says so. |

**Notifications** ("waiting on you", "failed", "done") are automations too: trigger
`agent {events: [thread.waiting, thread.failed, thread.done]}`, then `slack.notify {to: "U…"}`.
They're durable, visible in run history, and editable. The dashboard's templates make them in one
click (`apps/dashboard/src/lib/automation-templates.ts`).

## GitHub

- **Events.** Each part of a delivery that a connected repo handles (`github/inbox.rs`, durable
  until handled) is also recorded in the repo owner's automation inbox, keyed
  `github:<delivery id>:<repo id>`, before the part's own handling. GitHub's redeliveries and a
  part's retries record nothing twice.
- **Authority.** A comment speaks for roll only from someone GitHub says can push: `OWNER`,
  `MEMBER` or `COLLABORATOR` (`author_association`). Anyone else's `@roll` starts nothing. An
  issue opened by anyone else is recorded with `trusted_author: false`; the trigger takes it only
  with `anyone: true`. Labels need triage rights on GitHub, so a label event is the labeller's
  authority.
- **Code from outside the repo** never runs on its own. Comments and review requests on a fork's
  pull request start nothing until a writer approves its head (`approve-run`, as for checks and
  previews). A pull request roll doesn't know yet counts as a fork's. Failing checks start
  something only on the default branch or on the repo's own pull requests: GitHub lists none for a
  fork's.
- **Not answered twice.** On a pull request, a plain `@roll <question>` is the owner's
  automations' when one listens for `comment.mention`. The reviewer keeps its own commands
  (`review`, `fix`, `resolve`, …; docs/code/reviews.md).
- **Tenancy.** An installation spans tenants. Steps reach it only through one of the automation
  owner's own connected repos, and listing or connecting installations stays admin-only.
- **Pickers.** The trigger's repos, labels and branches and the steps' repo, issue or pull
  request, labels (made from the picker on add) and status context are pickers over
  `…/lookup/github/*` (docs/code/http-api.md, "Lookups"), which asks GitHub only about the
  owner's connected repos, with their installation's token. Numbers and templates
  (`{{event.data.number}}`) still work as before.
- The App needs the `check_run` and `status` events (besides the ones it had) for `check.failed`,
  and `Pull requests: write` and `Commit statuses: write` for the steps.

## Configuration

| Variable | |
| --- | --- |
| `ROLL_SLACK_CLIENT_ID`, `ROLL_SLACK_CLIENT_SECRET`, `ROLL_SLACK_SIGNING_SECRET` | The Slack app (all three, or none). `ROLL_SLACK_API_BASE` and `ROLL_SLACK_AUTHORIZE_URL` point at a test server. |
| `ROLL_DISCORD_APPLICATION_ID`, `ROLL_DISCORD_PUBLIC_KEY`, `ROLL_DISCORD_BOT_TOKEN`, `ROLL_DISCORD_CLIENT_SECRET` | The Discord application (all four, or none). `ROLL_DISCORD_API_BASE`, `ROLL_DISCORD_AUTHORIZE_URL`. |
| `ROLL_SECRET_KEY` | Seals Slack bot tokens. Slack installs need it. |
| `ROLL_CODE_PUBLIC_URL` | The API's public URL, from which the OAuth redirects are made (`…/v1/code/chat/{slack,discord}/oauth`). |
| `ROLL_GITHUB_*` | The GitHub App (docs/code/github-app.md). |

The Slack app's settings are Rollie's manifest above: Event Subscriptions
`…/v1/code/chat/slack/events` (the bot events in `BOT_EVENTS`), the slash command `/roll` →
`…/v1/code/chat/slack/commands`, and Interactivity → `…/v1/code/chat/slack/interactions`.
Discord's Interactions Endpoint URL is
`…/v1/code/chat/discord/interactions`.
