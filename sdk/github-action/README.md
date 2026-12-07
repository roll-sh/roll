# roll secrets for GitHub Actions

An environment of roll secrets in a job: logged in with the job's own OIDC token through a
workload identity (no stored token), every value masked, exported to the later steps.

```yaml
permissions:
  id-token: write
steps:
  - uses: roll-sh/roll/sdk/github-action@main
    with:
      api-url: https://api.roll.example
      identity: idn_…   # roll secrets identities add ci --github owner/repo --for-env staging
      environment: staging
  - run: make test
```

Inputs: `api-url`, `environment`, `identity` or `token`, and optionally `project`, `path` (a
folder), `audience`, `export` (`false`: to the step's outputs instead of the environment),
`dynamic` and `allow`. Output: `keys`, the names it exported.

Dynamic credentials (keys linked in `dynamic` mode) are left out and named: each read issues one,
and nothing would revoke it when the job ends. `dynamic: true` reads them; each then works until
its lease's TTL. No call to roll follows a redirect: a 3xx fails the step, so the job's OIDC token
goes nowhere else.

Each value is masked whole and line by line, escaped as the runner reads a workflow command back
(`%`, CR and LF, as `@actions/core`'s `setSecret`), so a value holding `%25` is masked as itself.
A plain `http://` `api-url` to anything but loopback is refused, since the job's tokens would
cross the network in the clear, unless `insecure-http: true` (or `ROLL_INSECURE_HTTP=1`).

A value whose name steers the runner's own programs (`PATH`, `NODE_OPTIONS`, `LD_PRELOAD`,
`BASH_ENV`, `GIT_*`, `*_OPTS`…: `roll run`'s list, `steering.json`) isn't exported to later steps,
since whoever can write the environment would run code with everything the job holds. Nor is one
that's the runner's own (`ACTIONS_*`, which holds the job's OIDC request, `INPUT_*`, later actions'
inputs, and `RUNNER_*`), which only the Action leaves out (`action_prefixes` in `steering.json`). It's
named, never shown, and still masked. `allow: NODE_OPTIONS` (comma- or space-separated, any case)
exports one anyway. GitHub's runner refuses `NODE_OPTIONS` from `GITHUB_ENV` for the same reason
([changelog](https://github.blog/changelog/2023-10-05-github-actions-node_options-is-now-restricted-from-github_env/),
[workflow commands](https://docs.github.com/en/actions/reference/workflow-commands-for-github-actions)).

## Sign the job in to roll

For any product, not only secrets: the job signs in as a trusted machine client with its own OIDC
token, and later steps get `ROLL_TOKEN` (masked before it's written anywhere). Nothing is stored
in GitHub.

```yaml
permissions:
  id-token: write
steps:
  - uses: roll-sh/roll/sdk/github-action@main
    with:
      api-url: https://api.roll.example
      client-id: mcl_…   # roll token client create deploy --product apps --allow read,deploy --github owner/repo --environment production
  - run: roll apps deploy …   # the CLI reads ROLL_TOKEN
```

With an `environment` too, it signs in that way and then exports the environment's values as
above. `client-id` can't be combined with `identity` or `token`. A refusal names the client and
roll's reason ("the token's ref isn't the one this client trusts"), never the token.

## Leak scanning

```yaml
on: pull_request
jobs:
  secrets:
    runs-on: ubuntu-latest
    permissions: { contents: read, id-token: write }
    steps:
      - uses: actions/checkout@v5
        with: { fetch-depth: 0 }
      - uses: roll-sh/roll/sdk/github-action@main
        with: { api-url: https://api.roll.example, identity: idn_…, scan: true }
```

The lines the pull request adds are checked against the project's stored values by fingerprint;
each one found fails the check with an annotation on its file and line, naming the key and the
environment, never the value. Output: `leaks`.

Test: `node --test test.js` (a fake rolld and a fake OIDC endpoint).
