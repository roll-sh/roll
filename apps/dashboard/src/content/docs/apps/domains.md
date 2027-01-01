---
title: Your app's address and your own domain
name: Addresses and domains
description: Every app gets a name on up.roll.site with HTTPS. Add a domain of your own with two DNS records, and its certificate comes and renews by itself.
---

Every app gets an address with HTTPS as soon as it's live: `https://<name>.up.roll.site`. Each environment has one of its own.

```sh
roll apps open
roll domains list
```

The first opens the address in your browser. The second prints all of an app's addresses.

## Choose the name

```sh
roll domains rename lampshop
```

The app is now at `https://lampshop.up.roll.site`, if nobody else has that name. The old address stops answering at once.

## Use your own domain

```sh
roll domains add www.example.com
```

It prints the DNS records to add where your domain's DNS is. In the dashboard they're under **Domains** on the app, with a button to copy each.

| Record | Name | What it does |
| --- | --- | --- |
| CNAME | `www.example.com` | leads visitors to roll |
| TXT | `_roll-challenge.www.example.com` | proves the domain is yours |

roll looks for them every minute. To look now:

```sh
roll domains verify www.example.com
```

Once the CNAME is there, the certificate takes a minute or two. It renews by itself, and `http://` addresses go to `https://`.

If your domain's DNS is on Cloudflare, turn the proxy off for the CNAME (the grey cloud).

## The top of a domain

`example.com`, with nothing in front, can't have a CNAME. Use what your DNS provider has for it: it's called ALIAS, ANAME or CNAME flattening. The certificate then needs one more TXT record, `_cf-custom-hostname.example.com`, and roll shows it with the others. On Cloudflare you don't need that one.

If your provider has nothing like it, use `www.example.com` on roll and let the provider redirect `example.com` there.

To add both names at once, with `www` going to the top:

```sh
roll domains add example.com --www
```

## Move a domain from another host

The domain doesn't open from the moment its DNS points at roll until the certificate is there, which takes a minute or two. Pick a quiet moment.

1. Put the app on roll and look at it at its `up.roll.site` address.
2. Lower the TTL of the domain's record to 60 seconds where its DNS is, and wait as long as the old TTL was.
3. Run `roll domains add`, and add the TXT record first.
4. Change the CNAME.
5. Once the domain opens from roll, remove it from the other host.

## Limits

- An app can have 50 domains of its own.
- A file sent to your own domain can be up to 100 MB. The `up.roll.site` address doesn't have that limit.
- An answer that sends nothing for more than 100 seconds can be cut off on your own domain. Send something now and then, or use the `up.roll.site` address.
- A wildcard such as `*.example.com` doesn't work. Add the names one by one.
