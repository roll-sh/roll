---
title: Your app's address and your own domain
name: Addresses and domains
description: Every app gets a name on up.roll.site with HTTPS, and you can change that name. HTTPS on a domain of your own isn't available yet.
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

## Your own domain isn't ready yet

You can't serve an app over HTTPS on a domain of your own yet. `roll domains add` takes the domain and prints the DNS records, but roll doesn't issue a certificate for it, so browsers can't open it. Keep your domain where it is for now and use the `up.roll.site` address.

## Redirect from your domain until then

If your domain's DNS provider or registrar offers redirects, point the domain at your roll address with one. Visitors then see the `up.roll.site` address in their browser.
