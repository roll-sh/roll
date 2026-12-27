# Approvals

An action whose effect is **ask** waits for a person before it runs ([Concepts](concepts.md)).
Rules: [permissions.md, "Approvals"](../permissions.md#approvals) and
[mcp.md, "Approvals"](../mcp.md#approvals).

## Make something ask

On a token:

```sh
roll token create deployer --product apps --allow read,write --ask deploy
```

Or make what the rules don't allow ask instead of being refused:

```sh
roll token create agent --preset read-only --ask-otherwise
```

For every agent at once, whatever their tokens allow: the policy's `agents_ask`, in the dashboard's
**Rules for your team** page. The dashboard shows what a policy change would do before it saves it
([Reach and what-if](reach-and-what-if.md)). Rules:
[permissions.md, "Who is told, and why it asked"](../permissions.md#who-is-told-and-why-it-asked).

## What the agent sees

The agent's call doesn't fail. It answers `approval_pending` with the approval's id (`apr_…`) and a
link. The agent tells you, then sends the same call again, which runs once you approve (in search
mode, through the same run tool: the answer's `retry` is that call). The CLI
waits by itself and prints the link.

## Decide

In the dashboard: **Connections** → **What you allowed**. Or:

```sh
roll mcp approvals
roll mcp approve apr_…
roll mcp deny apr_… --reason "not on a Friday"
```

`roll mcp approve` prints the whole request (what it does, what it sends, what one yes covers), then
asks. `--yes` prints it and doesn't ask; a script you run in a terminal needs it. A secret in it is
`[redacted]`. One that roll kept only a part of, such as a very long text, can't be approved here:
it prints the link to the dashboard.

`roll mcp approvals --all` lists decided ones too.

## Approve once, for a while, or always

```sh
roll mcp approve apr_… --remember 8h
```

`--remember` is `1h`, `8h`, `1d`, `7d`, `30d` or `always`: the same action on the same resource then
runs without asking. The token's page lists what approvals allow it for a while, with **Take back**,
or `roll token take-back tok_… <approval>`. Rules:
[permissions.md, "Remembered approvals"](../permissions.md#remembered-approvals).

## Approve in Slack or Discord

```sh
roll mcp notify --install chi_… --channel C0123 --approver U0456=usr_…
roll mcp notify --off
```

New approvals are also posted to that channel, and the people named decide there. Rules:
[permissions.md, "Approvals in chat"](../permissions.md#approvals-in-chat).

## Two approvers

Ask several people for some actions:

```sh
roll access policy --approval-rule secrets:reveal@production=2
```

Rules: [permissions.md, "Two-person approvals"](../permissions.md#two-person-approvals).

## When it doesn't run

- Nobody decided in time: the request is refused; send it again to ask again.
- Denied: the agent is told why ([FAQ, `denied`](faq.md#denied)).
- The token was suspended or revoked while it waited: it's refused, whoever approves.

Each case is in the [FAQ](faq.md#approvals).
