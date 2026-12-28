# Connecting GitHub: the roll GitHub App

roll code connects to GitHub through a GitHub App. roll lands changes itself and mirrors the
default branch back to GitHub, so the App needs to read the repository and push to it. What a
connected repo does is in [architecture.md](architecture.md#connected-repositories).

## 1. Create the App

Go to GitHub → Settings → Developer settings → GitHub Apps → **New GitHub App**, or do the same
under an organisation.

- **Homepage URL**: your roll web app, for example `https://roll.sh`.
- **Setup URL**: `https://<rolld>/v1/code/github/setup`. After installing, people land back where
  they started in the dashboard (the picker they left), or on `/dashboard/code` for an install that
  started on GitHub. Tick *Redirect on update*, so "Add repositories on GitHub" comes back too.
- **Webhook URL**: `https://<rolld>/v1/code/github/webhook`. rolld has to be reachable from
  GitHub; for local development, use a tunnel such as `cloudflared` or `ngrok`.
- **Webhook secret**: a long random string. It becomes `ROLL_GITHUB_WEBHOOK_SECRET`.

Repository permissions:

| permission         | access         | why                                                           |
| ------------------ | -------------- | ------------------------------------------------------------- |
| Contents           | Read and write | import history over git; mirror the default branch            |
| Pull requests      | Read and write | PRs become changes; comment on and close PRs that roll landed; resolve review threads (GraphQL) |
| Issues             | Read and write | issues become work items; close them when the work is done; labels |
| Checks             | Read and write | report roll's checks as check runs, and `roll`, one that says them all |
| Commit statuses    | Read and write | report checks and chat ops as statuses; read a CI's status for a broken default branch |
| Deployments        | Read and write | roll apps' and previews' deployments on the commit they deploy |
| Actions            | Read           | the agents' pickers list a repository's workflows; whose branch a GitHub Actions job on roll's machines runs for, which decides its cache |
| Environments       | Read and write | the agents' pickers list environments; roll secrets syncs environment secrets |
| Secrets            | Read and write | roll secrets syncs a repository's Actions secrets (docs/secrets.md) |
| Dependabot secrets | Read and write | roll secrets syncs Dependabot secrets                         |
| Workflows          | Read and write | the pull request that moves a repository's GitHub Actions to roll ([ci-actions.md](ci-actions.md)), and mirroring any landing that changes a workflow: GitHub refuses both without it |
| Administration     | Read           | read branch protection to show whether only roll can push    |
| Metadata           | Read           | required by GitHub                                            |

Organization permissions:

| permission         | access         | why                                                           |
| ------------------ | -------------- | ------------------------------------------------------------- |
| Members            | Read           | the agents' pickers list an organization's teams             |
| Self-hosted runners | Read and write | GitHub Actions jobs on roll's machines ([ci-actions.md](ci-actions.md)) |
| Secrets            | Read and write | roll secrets syncs organization Actions secrets               |
| Dependabot secrets | Read and write | roll secrets syncs organization Dependabot secrets            |

A permission added to an App that's installed already waits for an owner of each account to approve
it (GitHub mails them). Until then roll says so where it needs it, with a link to the page.

Subscribe to these events: **Push**, **Pull request**, **Pull request review**, **Pull request
review comment**, **Pull request review thread**, **Issues**, **Issue comment**, **Check run**,
**Status**, **Public** and **Repository** (a repository made public or private, which roll
secrets' Health reads; Metadata is enough). Installation events are sent without subscribing.

roll also reads the App's own delivery log with its JWT (no extra permission): when rolld was
down, it asks GitHub to redeliver what failed (Settings → Advanced shows the same log), and
compares connected repos' branches and pull requests with its own state for anything older than
GitHub's three days.

Under *Where can this GitHub App be installed?*, pick *Any account* for a public service. For
a single organisation, pick *Only on this account*.

### People's own authorization (optional)

So that people other than the admin can pick from, and import, their own repositories, roll uses
the App's OAuth (GitHub's "user access tokens" for a GitHub App): a person authorizes the App as
themselves, and their token reaches only the repositories the App is installed on *and* they can
reach. Without it, only the admin token lists installations and imports.

- **Callback URL**: `https://api.<domain>/v1/code/github/callback` (`<rolld>/v1/code/github/callback`).
  It must match what roll sends as `redirect_uri` exactly.
- *Expire user authorization tokens*: on. roll keeps the refresh token (sealed) and renews the
  8-hour token as it's used; when the refresh token lapses (6 months unused) or is revoked, the
  dashboard asks the person to connect GitHub again.
- *Request user authorization (OAuth) during installation*: leave it off. roll's flow authorizes
  first and installs after (the callback goes straight on to the install page when the App is
  installed nowhere the person reaches), so it isn't needed. If it's on, GitHub sends installs to
  the callback instead of the setup URL: roll keeps the person's token only when the visit carries
  roll's state, and otherwise only uses the browser's own trip to go back where it started.
- *Enable Device Flow*: off (roll uses the web flow).
- Under the App's **General** page, generate a **client secret**, and note the **Client ID**.
  They become `ROLL_GITHUB_CLIENT_SECRET` and `ROLL_GITHUB_CLIENT_ID`. Tokens are sealed with
  `ROLL_SECRET_KEY`, so the server needs that too.

After creating the App, note its **App ID** and **slug** (the name in
`github.com/apps/<slug>`). Then generate a **private key**, which downloads a `.pem` file.

## 2. Configure rolld

```sh
export ROLL_GITHUB_APP_ID=123456
export ROLL_GITHUB_APP_SLUG=roll-code
export ROLL_GITHUB_PRIVATE_KEY_PATH=/etc/roll/github-app.pem   # or ROLL_GITHUB_PRIVATE_KEY with the PEM itself
export ROLL_GITHUB_WEBHOOK_SECRET=…
# People's own authorization (optional; both or neither):
# export ROLL_GITHUB_CLIENT_ID=Iv23…
# export ROLL_GITHUB_CLIENT_SECRET=…
# GitHub Enterprise Server only:
# export ROLL_GITHUB_API_URL=https://ghe.example.com/api/v3
# export ROLL_GITHUB_WEB_URL=https://ghe.example.com
rolld
```

rolld logs `roll code: GitHub App configured`, and `GET /v1/code/github` returns
`{"configured": true, "app_slug": …, "install_url": …, "user_auth": …}` (`user_auth` is true with
the client id and secret).

Also set `ROLL_WEB_URL` (where the web app runs) and `ROLL_CODE_PUBLIC_URL` (where rolld is
reachable). PR comments and the setup redirect link there.

## 3. Install and connect

1. In the dashboard, open a project's **Add a repository** and press **Continue with GitHub**.
   GitHub asks to authorize roll; if the App is installed nowhere you reach, it goes straight on
   to installing it, where you pick the repositories. Either way you land back in the same list,
   now showing your repositories. A missing one is **Add repositories on GitHub**, which comes
   back too.
2. Pick a repository (**Import**). roll imports its history, its open issues and its open PRs; progress shows
   on the repo page. Commit ids match GitHub's exactly.
3. On GitHub, protect the default branch and allow only the roll App to push:
   - Settings → Branches → the rule for `main`
   - *Restrict who can push*, with the App added
   roll is the landing authority. If people push to `main` directly, roll ingests the push, but
   the mirror pauses if both sides changed the same files.

Agents then work through roll: claim work items, land changes over the API or with
`git push origin HEAD:refs/land/main`. GitHub stays in sync and receives one push every few
seconds, however many changes land in between.

## Checks

A branch protection rule needs one check: **`roll`**. It says whether everything roll had to check
on the pull request's head passed, with what was checked and what wasn't under it. It's there
whatever checks `roll.toml` has, so a check roll didn't have to run never leaves a pull request
waiting.

- A change with at most 20 checks also has a check run for each once it ended. A bigger one has
  them only for the checks that failed; the rest are on the change in roll, which `roll` links to.
- A check another system reported to roll (`POST /v1/code/changes/{id}/checks`) always has its own.

GitHub allows an App only so many requests an hour, and few writes a minute. So roll waits up to 3
seconds and sends what's due for a repository's pull requests together, up to 25 check runs a
request (GraphQL's `createCheckRun` and `updateCheckRun`), and only those whose words changed.

## 4. When either side is down

- **GitHub down**: roll keeps landing; the mirror catches up within about 30 s of GitHub coming
  back, and every comment, close, check run and review roll owes GitHub waits in roll's delivery
  queue until GitHub answers.
- **roll down**: GitHub's failed deliveries are redelivered and the repos reconciled when roll is
  back. Meanwhile `roll land -R`, `roll change create` and agent threads open pull requests
  on GitHub with the user's own GitHub login (`gh auth login`, `GH_TOKEN`, or git's credential
  helper); they land through roll once it's back. See
  [architecture.md](architecture.md#connected-repositories).
