---
title: Read secrets from your code
name: The SDKs
description: Read an environment's secrets in TypeScript, Python or Go while your program runs, and get new values without a restart.
---

Most programs don't need this. `roll run` and roll's apps already give them their secrets as environment variables. Use an SDK when a program should read values itself, or pick up a change while it runs.

Every SDK reads the same variables:

| Variable | What it holds |
| --- | --- |
| `ROLL_API_URL` | `https://api.roll.sh` |
| `ROLL_TOKEN` | A token from `roll secrets tokens create` |
| `ROLL_IDENTITY` | In place of a token, the id of an [identity](/docs/secrets/ci) |
| `ROLL_PROJECT` | The project's id, if the token reaches more than one |

## TypeScript

The package isn't on npm yet. Build it from roll's repository and install the file:

```sh
git clone --depth 1 https://github.com/roll-sh/roll
(cd roll/packages/secrets && npm install && npm run build && npm pack)
cd your-app && npm install ../roll/packages/secrets/roll-secrets-0.1.0.tgz
```

```ts
import { fromEnv } from "@roll/secrets";

const secrets = await fromEnv();
const { values } = await secrets.values("production");
console.log(Object.keys(values));
```

It needs Node 20 or later.

## Python

It isn't on PyPI yet either:

```sh
git clone --depth 1 https://github.com/roll-sh/roll
pip install ./roll/sdk/python/roll_secrets
```

```python
import roll_secrets

client = roll_secrets.from_env()
values = client.values("production").values
database = values["DATABASE_URL"]
```

To run something when a value changes:

```python
client.watch("production", lambda v: reload(v.values))
```

## Go

```sh
go get github.com/roll-sh/roll/sdk/go/secrets@latest
```

```go
client, err := secrets.FromEnv(ctx)
if err != nil {
	log.Fatal(err)
}
v, err := client.Values(ctx, "production", "")
if err != nil {
	log.Fatal(err)
}
database := v.Values["DATABASE_URL"]
```

The third argument is a folder. Empty means the top one. It needs Go 1.24.

## Others

There are SDKs for Java, .NET and Ruby in [the sdk folder](https://github.com/roll-sh/roll/tree/main/sdk) of roll's repository, with a README each. A Terraform provider, an Ansible collection and a Kubernetes operator are there too.
