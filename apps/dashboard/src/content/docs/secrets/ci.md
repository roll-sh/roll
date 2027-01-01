---
title: Use secrets in CI
name: In CI
description: Give a GitHub Actions or GitLab job its secrets without storing a key there. The job proves who it is, and roll lets it in.
---

GitHub and GitLab can prove which repository and branch a job belongs to. roll checks that proof and gives the job the values of one environment. No key of roll's is stored in your CI.

## GitHub Actions

Say once which repository and branch may log in, and to which environment:

```sh
roll secrets identities add ci --github acme/shop --claim ref=refs/heads/main --for-env staging
```

It prints an id that starts with `idn_`. The id isn't secret. Then add this to the workflow:

```yaml
jobs:
  test:
    runs-on: ubuntu-latest
    permissions:
      contents: read
      id-token: write
    steps:
      - uses: actions/checkout@v5
      - uses: roll-sh/roll/sdk/github-action@main
        with:
          api-url: https://api.roll.sh
          identity: idn_...
          environment: staging
      - run: npm test
```

The later steps have the values as environment variables, and GitHub's log hides them. `id-token: write` is what lets the job prove who it is.

Without `--claim`, every workflow of the repository may log in, on any branch.

## GitLab CI

```sh
roll secrets identities add gitlab --issuer https://gitlab.com --subject "project_path:acme/shop:ref_type:branch:ref:main" --for-env staging
```

```yaml
test:
  id_tokens:
    ROLL_OIDC_TOKEN:
      aud: https://api.roll.sh
  variables:
    ROLL_API_URL: https://api.roll.sh
    ROLL_IDENTITY: idn_...
    ROLL_ENV: staging
  script:
    - curl -fsSL https://roll.sh/install.sh | sh
    - ~/.local/bin/roll run -- npm test
```

`roll run` logs in with the job's proof and gives the command its values.

## Any other CI

Where there's no such proof, make a token that reads one environment, and store it in the CI's own secrets as `ROLL_TOKEN`:

```sh
roll secrets tokens create ci --for-env staging
```

It's printed once and works for 90 days. With `ROLL_API_URL` set to `https://api.roll.sh` too, `roll run -e staging -- npm test` works there.

## Find secrets before they're committed

```sh
roll secrets scan --staged
```

It fails when a file you're about to commit holds one of the project's values or something that looks like a key. Run it in a pre-commit hook.
