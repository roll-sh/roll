# @roll/storage

storage-js pointed at roll storage's developer API, plus roll's extras under `.roll`. It re-exports
everything from `@supabase/storage-js`. ESM only, for Node 18 and later.

## Install

The package isn't published yet. Build it from this repository, and install the file that makes:

```sh
git clone --depth 1 https://github.com/roll-sh/roll
(cd roll/packages/storage && npm install && npm run build && npm pack)
cd your-app && npm install ../roll/packages/storage/roll-storage-0.1.0.tgz
```

docs/storage/api.md, "Clients", shows how to use it.
