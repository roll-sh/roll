# @roll/previews

For a team's own tests against roll previews (docs/previews.md, "Automation" and "Snapshots from
the team's own tests"). No dependencies: Playwright's page is taken by the few methods used.

## Install

The package isn't published yet. Build it from this repository, and install the file that makes:

```sh
git clone --depth 1 https://github.com/roll-sh/roll
(cd roll/packages/previews && npm install && npm run build && npm pack)
cd your-app && npm install ../roll/packages/previews/roll-previews-0.1.0.tgz
```

## Into a private preview

`bypass(page, baseURL)` sets the project's bypass secret (`ROLL_PREVIEW_BYPASS`) on every request
to the preview's own origin, and on none elsewhere.

With the project's previews trusting CI's OIDC tokens (the rules' `bypass_issuers`, or "GitHub
Actions in this project's repos" in the dashboard's preview rules), nothing long-lived is kept in
CI: `bypass(page, baseURL, { oidc: true })` sends the job's own token in `x-roll-preview-oidc`
instead. In GitHub Actions it asks GitHub for it (audience `roll-previews`, or `audience:`), keeps
it, and asks again a minute before it expires, so a suite longer than a token lasts keeps getting
in. Elsewhere it sends `ROLL_PREVIEW_OIDC` as it is. The token is never logged, nor put in an error.

```yaml
permissions:
  id-token: write # the job may ask GitHub for its OIDC token
```

```js
import { bypass, bypassHeaders, snapshot } from "@roll/previews";
test.beforeEach(async ({ page, baseURL }) => bypass(page, baseURL, { oidc: true }));
// a test's own request to the preview: await fetch(url, { headers: await bypassHeaders({ oidc: true }) })
```

## Snapshots

`snapshot(page, name)` sends the page's picture to the preview's visual review, with the head the
test ran against (`ROLL_PREVIEW_HEAD`, a pull request event's head commit, then `GITHUB_SHA`);
`sendSnapshot(baseURL, name, png)` takes a file's bytes. Both take `{ oidc: true }` as `bypass`
does. A refused one fails the test, saying why.
