---
title: Use the gateway from your tools and code
name: Connect to the gateway
description: Point Claude Code, Codex, opencode, the OpenAI and Anthropic SDKs or curl at your gateway's address, with a key that starts with rgk_.
---

You need the gateway's address, such as `https://acme-k3fd.gateway.roll.sh`, and a key that starts with `rgk_`. Both are in the gateway's settings under **Connect**. [The gateway](/docs/more/gateway) explains how to set it up.

## Claude Code, Codex and opencode

```sh
roll connect
```

It asks for the key without showing it, finds the address by itself and sets up the tools it finds on this computer. To put everything back as it was:

```sh
roll connect --undo
```

In a script, send the key on standard input: `roll connect < key.txt`.

## Which address for which API

| API | Address | How the key is sent |
| --- | --- | --- |
| Anthropic Messages | `<address>/v1/messages` | `Authorization: Bearer` or `x-api-key` |
| OpenAI Responses | `<address>/v1/responses` | `Authorization: Bearer` |
| OpenAI Chat Completions | `<address>/v1/chat/completions` | `Authorization: Bearer` |
| The models you may use | `<address>/v1/models` | `Authorization: Bearer` |

You can reach any model through any of the three. The gateway translates.

## The OpenAI SDK

```python
from openai import OpenAI

client = OpenAI(base_url="https://acme-k3fd.gateway.roll.sh/v1", api_key="rgk_...")
answer = client.chat.completions.create(
    model="a-model-from-the-list",
    messages=[{"role": "user", "content": "Hello"}],
)
```

## The Anthropic SDK

```python
from anthropic import Anthropic

client = Anthropic(base_url="https://acme-k3fd.gateway.roll.sh", api_key="rgk_...")
```

This address has no `/v1`. The SDK adds it.

## curl

```sh
curl https://acme-k3fd.gateway.roll.sh/v1/models -H "Authorization: Bearer $ROLL_GATEWAY_KEY"
```

Use a model name from that list in your requests.

## When a request is refused

| Status | What it means |
| --- | --- |
| 401 | The key is wrong, revoked or past its end date |
| 403 | The key may not use this model |
| 413 | The request is over 32 MB |
| 429 | The day's tokens are used up, too many requests run at once, or every account is at its limit. Wait the seconds in `Retry-After` |
