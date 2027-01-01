---
title: One address for your AI accounts
name: The gateway
description: Put your Claude, ChatGPT and other subscriptions and API keys behind one address, give people keys with limits, and see who used what.
---

The gateway is one address that your coding tools and programs send their AI requests to. Behind it are the accounts you connect: subscriptions such as Claude or ChatGPT, and API keys. People get a key of the gateway and never see an account's login.

## Set it up

1. Open [Workspaces](/dashboard/agents) and press **Set up model access**.
2. Choose an account to connect, and sign in to it or paste an API key.

roll makes a small sandbox called `model-access`. Your accounts' logins are kept there and nowhere else at roll, and requests to the AI companies go out from it. You can run the gateway on a computer of your own in its place.

All your sandboxes use the gateway from then on, new ones too.

## Which accounts work

You can sign in with a subscription to Claude, ChatGPT, Gemini, GitHub Copilot, Grok, Kimi, Meta AI, Antigravity and Devin, or use an API key. If you connect several accounts of one kind, they take turns. When one reaches its limit, the next takes over.

Whether a company's terms allow its subscription to be used this way is for you to check. An API key is always meant for it.

## Use it on your own computer

Open the gateway's settings, turn on **Public** under **Connect**, and make a key for each person or computer. A key can have a limit of tokens a day, a list of models and an end date. Then:

```sh
roll connect
```

It asks for the key and sets up Claude Code, Codex and opencode on this computer. [Use the gateway from any tool](/docs/more/gateway-clients) has the settings by hand.

## Limits

- 32 requests at the same time for the whole gateway, and 8 for each key
- 32 MB for one request
- Anything past a key's daily limit is refused until midnight UTC

## Take a key back

Press **Revoke** next to the key. It stops working at once. A person who leaves your organisation loses their keys too.
