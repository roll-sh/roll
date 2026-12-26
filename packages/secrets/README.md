# @roll/secrets

TypeScript client for roll secrets: an environment's values, sealed resolves, digests, watching for
changes, one key's reads and writes, and workload identity logins. ESM only, for Node 20 and later.

## Install

The package isn't published yet. Build it from this repository, and install the file that makes:

```sh
git clone --depth 1 https://github.com/roll-sh/roll
(cd roll/packages/secrets && npm install && npm run build && npm pack)
cd your-app && npm install ../roll/packages/secrets/roll-secrets-0.1.0.tgz
```

## Use

```ts
import { fromEnv } from "@roll/secrets";

const secrets = await fromEnv(); // ROLL_API_URL, ROLL_TOKEN or ROLL_IDENTITY, ROLL_PROJECT
const { values } = await secrets.values("production");
```

docs/secrets.md, "Clients", has the rest.
