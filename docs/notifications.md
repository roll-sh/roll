# Notifications

roll tells a person or an org when something of theirs goes wrong, where they want to hear it. The
code is `crates/roll-notify` (problems, places, sending, the API), wired in by
`crates/rolld/src/notify.rs`; the page is `components/notifications/notifications-page.tsx`.

What happens in a project's apps (a failed deploy, a check that's down) is told by the project's own
settings (docs/apps/README.md). Those have events, filters and escalations this page doesn't.

## Who has them

Accounts are billing's: `org_…`, or `usr_…` for a person's own things. The page is
`/dashboard/orgs/<org>/notifications` for an org and `/dashboard/settings/notifications` for a person,
from the account menu and ⌘K. An org's members read it and turn their own email off. Its owners and
admins say where things go.

## Problems

A problem is something wrong now that somebody has to do something about. A product hands over
everything of its own that's wrong each time that changes:

    notify.sync(account, "gateway:own_…:", &[Notice { topic, key, title, text, people, … }])

- A key that wasn't there opens a problem and is told once. The same again tells nobody.
- A key that's gone closes it, and whoever heard of it hears "Solved: …". `forget` closes what's over without having been solved, and tells nobody.
- `wait_ms` holds a problem back; one that closes before that was nobody's.
- `people` are who it's about; `admins` adds the account's owners and admins. When none of the people
  is in the account any more, the admins stand in for them.
- `detail` (which account it is, by its address) is only in the email to the people it's about.

Never put a credential in a notice, or text a stranger can write without limit.

| Topic | When | How bad |
|---|---|---|
| `gateway.no_account` | No account of a provider works on the model gateway, for a minute | critical |
| `gateway.signed_out` | An account's sign-in ended | warning |
| `gateway.refused` | A provider keeps refusing an account that is still signed in: its plan may have ended | warning |
| `org.name_unused` | Nothing was in an org for 30 days: its name comes free in 14 more | warning |

docs/orgs.md, "Names", says when an org is unused.
docs/code/gateway.md, "When an account stops working", says how the gateway decides. A new topic goes
in `TOPICS`; the page and the API list what's there.

People also see their open problems on Home, and from the browser or the desktop app while roll is in
the background, if they turned that on (`lib/problems.ts`, `GET /v1/notifications/me/problems`). That
list holds only what the person can do something about.

## Places

An account has up to 20. Email is there from the start.

| Kind | What it takes |
|---|---|
| `email` | Nothing: it goes to people of the account at their own address. `to`: `involved` (default), `admins` or `members` |
| `slack`, `discord`, `teams`, `googlechat` | An incoming webhook's `url` |
| `pagerduty`, `opsgenie` | An integration's `key`, and `region` (`us` or `eu`). "Solved" closes the incident |
| `webhook` | Any public https `url` |

Each `follows` the `"usual"` topics, `"all"` of them, or a list of ids, and can have a `name` ("#ops").
Addresses and keys are sealed with the deployment's key and never returned, only their host. They're
reached through `roll_net::PublicOnly` without redirects.

### A webhook's message

```json
{ "id": "prb_…", "type": "gateway.signed_out", "state": "open", "severity": "warning",
  "title": "A Claude account needs a new sign-in", "text": "…", "url": "https://roll.sh/dashboard?…", "at": 1798629344000 }
```

`state` is `resolved` when it's over, with the same `id`. `X-Roll-Signature-256` is
`sha256=` and the HMAC-SHA256 of `<X-Roll-Timestamp>.<body>` under the secret (`whsec_…`) shown once
when the place was added. `X-Roll-Delivery` is the same on every try.

### Sending

One node sends (the cluster's singleton `notify`). A message is tried at once, then after 30 seconds,
2 minutes, 10 minutes, 30 minutes and 1 hour. What each place was sent is kept for 30 days and shown
on its row, with whether it arrived.

Every email has a one-click way to stop, which works for 90 days and stops that person's email from
that account, nobody else's.

## API

`{base}` is `/v1/notifications/me` or `/v1/orgs/{org}/notifications`. `lib/notifications-api.ts` is
its client: change both together.

| | |
|---|---|
| `GET {base}` | `{ account, places, problems, topics, mail, my_email }` |
| `PUT {base}/email` | `{ on }`: the signed-in person's own email. Sessions only |
| `POST {base}/places` | `{ kind, url or key, region?, name?, follows?, to? }`; a webhook's answer has its `secret` |
| `PATCH {base}/places/{id}` | `{ name?, follows?, to? }` |
| `DELETE {base}/places/{id}` | |
| `POST {base}/places/{id}/test` | `{ ok, code, error }`; an email's test goes to whoever asks |
| `GET {base}/places/{id}/deliveries` | What it was sent, newest first |
| `GET /v1/notifications/me/problems` | What's wrong now that the person can act on, in all their accounts |
| `GET`, `POST /v1/notifications/unsubscribe?t=` | An email's link: a page, then the act |
