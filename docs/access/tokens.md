# Tokens

A token is a grant's secret ([Concepts](concepts.md)). It's shown once, when it's made. The
dashboard has all of this on **MCP & access** → **Connect & tokens**, and each token has its own page,
`/dashboard/access/tokens/<id>`.

## Make one

From a preset:

```sh
roll token create ci --preset read-only --expires 90d
roll token create agent --preset project --project prj_…
```

From rules of your own:

```sh
roll token create migrate --product postgres --resource prj_… --allow read,write --ask delete
```

`roll token presets` lists the presets, products and actions. Useful flags: `--env` (only these
environments), `--ip` (only from these addresses), `--rate` (requests a minute), `--starts` (not
before), `--ask-otherwise` (what the rules don't allow asks you). In the dashboard: **New token**.

Rules: [permissions.md, "Presets"](../permissions.md#presets) and
["The grant"](../permissions.md#the-grant).

## Use it

Give it to the CLI, a script or a CI job as `ROLL_TOKEN`, or send it as
`Authorization: Bearer rlt_…`. Check what the CLI runs as:

```sh
roll token whoami
```

## See them

```sh
roll token list
roll token show tok_…
roll token tools tok_…
```

`show` prints its rules, expiry and last use. `tools` prints what an agent with it is offered over
MCP. `list --product postgres --resource prj_…` shows the tokens made for one resource.

## Keep them small

| Step | Command | Rules |
| --- | --- | --- |
| Which tokens need attention, each with its fix | `roll token checkup` | [Checkup](../permissions.md#checkup) |
| Narrow a token to what it used | `roll token tighten tok_…`, then `--apply` | [Tighten to what it used](../permissions.md#tighten-to-what-it-used) |
| A narrower child for a sub-agent | `roll token narrow --rules rules.json --minutes 20` | [Narrowing a token for a sub-agent](../permissions.md#narrowing-a-token-for-a-sub-agent) |
| Check in CI what tokens may do | `roll token test access-tests.yaml` | [Testing access as code](../permissions.md#testing-access-as-code) |

## Change one

```sh
roll token edit tok_… --expires 30d --ip 203.0.113.0/24
roll token edit tok_… --preset read-only
```

Giving `--preset`, `--allow` or `--ask` replaces every rule. Or open the token's page and **Edit**.

## Rotate, suspend, revoke

```sh
roll token rotate tok_… --keep-old 1h
roll token suspend tok_… --note "investigating"
roll token resume tok_…
roll token revoke tok_…
```

`rotate` gives a new secret with the same rules; `--keep-old` lets the old one work a while longer.
`suspend` refuses the token until it's resumed, keeping everything. `revoke` ends it for good.
Rules: [permissions.md, "Suspending a grant"](../permissions.md#suspending-a-grant) and
["Revoking at once"](../permissions.md#revoking-at-once).

To end everything one person holds (their tokens, `roll login`, MCP connections, machine clients,
sessions, roll code tokens and agent machines' links), an admin runs `roll access people revoke <user> --why …` or uses People's "Sign out
and revoke everything": [permissions.md, "Cutting a person off"](../permissions.md#cutting-a-person-off).

## More for a while

A token that needs one more rule for a while asks a person for it:

```sh
roll token request --product postgres --allow delete --resource prj_… --for 1h --reason "drop the scratch database" --wait
```

Rules: [permissions.md, "Access requests"](../permissions.md#access-requests).

## Rules for every token

The operator sets the longest lifetime, idle expiry, approval rules and what an unusual request
does, for every token:

```sh
roll access policy
roll access policy --max-days 90 --max-idle-days 60
```

`roll access policy` alone shows the policy. In the dashboard: the **Token policy** panel on
**Connect & tokens**. Rules: [permissions.md, "Managing grants"](../permissions.md#managing-grants).

## Machine clients and enterprise sign-in

- Automation with no person: `roll token client create …` (OAuth client credentials). Rules:
  [permissions.md, "Machine clients"](../permissions.md#machine-clients).
- Your company's identity provider signing people in: `roll token enterprise trust …`. Rules:
  [permissions.md, "Enterprise identity providers"](../permissions.md#enterprise-identity-providers).
