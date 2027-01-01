---
title: "roll projects, org and invites"
description: "Every command for the members of a project, organisations and invites."
---

The 27 commands here are in version 0.1.2 of the command line. [Options of every command](/docs/cli/basics#options-of-every-command), such as `--json`, aren't repeated.

## roll projects members list

Who is in the project, with their roles.

```text
roll projects members list [OPTIONS]
```

- `-p, --project <PROJECT>`

## roll projects members invite

Invite an email address: they accept by signing in (the link is printed once).

```text
roll projects members invite [OPTIONS] <EMAIL>
```

- `--role <ROLE>`: viewer, developer, admin or owner (never more than your own role) [default: developer]
- `--env <ENVIRONMENTS>`: A developer's environments, where the role applies in full (default: every environment that isn't protected)
- `-p, --project <PROJECT>`

## roll projects members set-role

Change a member's role (a `usr_…` id or a handle).

```text
roll projects members set-role [OPTIONS] --role <ROLE> <USER>
```

- `--role <ROLE>`
- `--env <ENVIRONMENTS>`
- `-p, --project <PROJECT>`

## roll projects members remove

Take a member out of the project: their tokens confined to it are revoked.

```text
roll projects members remove [OPTIONS] <USER>
```

- `-p, --project <PROJECT>`

## roll projects leave

Leave a project (its last owner can't).

```text
roll projects leave [OPTIONS]
```

- `-p, --project <PROJECT>`: A workspace project (id or name); default: your one project

## roll projects invites list

```text
roll projects invites list [OPTIONS]
```

- `-p, --project <PROJECT>`

## roll projects invites revoke

Revoke a pending invite (`pin_…`): its link stops working.

```text
roll projects invites revoke [OPTIONS] <ID>
```

- `-p, --project <PROJECT>`

## roll projects roles

The built-in roles and what each may do.

```text
roll projects roles [OPTIONS]
```

## roll projects elevation-policy

A project's time-boxed elevation policy: shown, or changed with any flag (an admin's). roll projects elevation-policy -p shop --enable --approvals 1 --approver role:admin --max 8h.

```text
roll projects elevation-policy [OPTIONS]
```

- `-p, --project <PROJECT>`
- `--enable`: Let members ask (off until an admin turns it on)
- `--disable`
- `--approvals <APPROVALS>`: Approvals an elevation needs (1–10)
- `--protected-approvals <PROTECTED_APPROVALS>`: Approvals when it reaches a protected environment, or names none (1–10)
- `--approver <APPROVERS>`: Who approves, replacing the list: role:admin, role:owner, group:grp_…, usr_… (repeat it)
- `--max <MAX>`: The longest elevation: 15m, 1h, 4h, 8h or 1d
- `--roles <ROLES>`: What may be asked for: developer, admin

## roll org list

The orgs you're in, with your role.

```text
roll org list [OPTIONS]
```

## roll org create

Make an org: its name is in one namespace with people's handles, and you're its owner.

```text
roll org create [OPTIONS] <NAME>
```

- `--display-name <DISPLAY_NAME>`

## roll org show

An org's settings and your role in it.

```text
roll org show [OPTIONS] <ORG>
```

## roll org set

Change an org (an admin's; renaming is an owner's, and its old URLs redirect). roll org set acme --base-repo write --base-project developer.

```text
roll org set [OPTIONS] <ORG>
```

- `--name <NAME>`
- `--display-name <DISPLAY_NAME>`
- `--base-repo <BASE_REPO>`: What every member may do to the org's repos: none, read, write or admin
- `--base-project <BASE_PROJECT>`: Every member's role on the org's projects: none, viewer, developer or admin
- `--member-machines <MEMBER_MACHINES>`: Whether members' own machines (their agents' laptops and sandboxes) can work on the org's repos, as far as each member reaches them: on (the default) or off [possible values: on, off]

## roll org delete

Delete an org (an owner's): only once it holds no repos and no projects.

```text
roll org delete [OPTIONS] <ORG>
```

## roll org members

An org's members, with their roles.

```text
roll org members [OPTIONS] <ORG>
```

## roll org invite

Invite someone by handle or email (`--role member`, `admin` or `owner`; never more than your own). They accept it signed in.

```text
roll org invite [OPTIONS] <ORG> <WHO>
```

- `<WHO>`: A handle, or an email address
- `--role <ROLE>`: [default: member]

## roll org invites

An org's pending invites.

```text
roll org invites [OPTIONS] <ORG>
```

## roll org revoke-invite

Revoke a pending invite (`oin_…`).

```text
roll org revoke-invite [OPTIONS] <ORG> <ID>
```

## roll org accept

Answer an invite to an org (from its link, or its `oin_…` id): opens the dashboard.

```text
roll org accept [OPTIONS] <INVITE>
```

## roll org set-role

Change a member's role (a `usr_…` id or a handle).

```text
roll org set-role [OPTIONS] --role <ROLE> <ORG> <USER>
```

- `--role <ROLE>`

## roll org remove

Take someone out of an org (an admin's; an owner only by an owner).

```text
roll org remove [OPTIONS] <ORG> <USER>
```

## roll org leave

Leave an org (its last owner can't).

```text
roll org leave [OPTIONS] <ORG>
```

## roll org transfer-project

Move a workspace project (id or name) into an org you administer.

```text
roll org transfer-project [OPTIONS] <PROJECT> <ORG>
```

## roll org transfer-repo

Move a repo (`owner/name`) to an org you manage.

```text
roll org transfer-repo [OPTIONS] <REPO> <ORG>
```

## roll invites list

Where your invites wait: the dashboard (they're your session's, never a token's).

```text
roll invites list [OPTIONS]
```

## roll invites accept

Accept an invite: opens it in the dashboard, where you sign in.

```text
roll invites accept [OPTIONS] <TOKEN>
```

## roll invites decline

Decline an invite: opens it in the dashboard.

```text
roll invites decline [OPTIONS] <TOKEN>
```
