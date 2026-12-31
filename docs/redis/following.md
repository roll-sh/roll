# Following another server

A roll Redis database can follow a Redis or Valkey server of yours (`REPLICAOF <host> <port>`): it takes
a copy of that server's data and then every write, as a replica does. That's how you move a server to
roll without stopping it.

## Moving a server to roll

1. If your server needs a password, set it first: `CONFIG SET masterauth <password>`, and
   `CONFIG SET masteruser <user>` if it has users.
2. Start: `REPLICAOF <host> <port>`. The server needs a public address. **What the database had goes**:
   it becomes a copy.
3. Wait until `INFO replication` says `master_link_status:up` (`ROLE` says `connected`). Only from then
   on does the copy count. Until then the database still has its own data from before.
4. When your apps are ready, stop writing to the old server. Then compare `master_repl_offset` in
   `INFO replication` on both: once it's the same, everything has arrived. (The old server's own PINGs move
   it every ten seconds, so look twice.) Then `REPLICAOF NO ONE`: the database is a primary of its own from
   here on. Point your apps at it.

## What to know

- **Once the link is up, the data is stored**, like everything else in the database: it's there after the
  database slept or moved, and in its history. You can branch from or go back to a moment before the copy,
  within the database's restore window.
- **The copy has to fit**: at most the memory your database may have. If it doesn't,
  the database keeps what it has, and `INFO replication` says why (`master_sync_refused:…`). Raise the
  database's memory, or make room on the old server. It asks again after a minute, then less and less often,
  up to an hour apart; the same `REPLICAOF` once more asks at once.
- **Copies take turns** when many databases want one at once, after a release, say. `INFO replication` says
  so then (`master_sync_waits:…`), and the database has what it had. While others wait, your server has to send
  at least 1 MB a second over a minute, or its copy begins again later; half of that is enough the next
  time, and a quarter after that.
- **What comes later has to fit, too.** If your server grows more than an eighth over the memory your database
  may have, the link ends in the same way, and what the database has by then can still be read. A replica
  removes no keys to make room, whatever its eviction policy: that begins with `REPLICAOF NO ONE`.
- **Following doesn't end by itself.** It goes on when the database moves to another node, as with each
  release of roll, or when its node fails: usually within a minute, also with nobody connected. So the
  database can only be read (a write is answered with `READONLY`) until you say `REPLICAOF NO ONE`, also
  after a release. After a move it goes on where it was. If your server no longer has what was written in
  between (`repl-backlog-size`), it takes a new copy, and has what it had until that's there.
- **A copy you didn't ask for doesn't take your data away.** If your server lost its data and comes back
  empty, or has none of the keys the database has, or was out of reach for over a day and has another
  history since (`master_replid`), the database keeps what it has, and `INFO replication` says why. The
  same `REPLICAOF` once more takes your server's data all the same. (Another server at the same address
  that has some of the same keys, or few keys, can't always be told apart.)
- If your server's password changes, set the new one (`CONFIG SET masterauth …`), then say the same
  `REPLICAOF` once more. Whom the database follows is kept encrypted, the password with it.
- `REPLICAOF` and `REPLICAOF NO ONE` are answered once that's stored. They aren't possible inside `MULTI`.
- A database that follows stays awake, and is billed as awake, also with nobody connected to it. Once it has
  been without its link to your server for a day, it sleeps like any other, until somebody connects.
- What your server runs in one go (`MULTI` … `EXEC`, a script) is there in one go here, too, up to about 16 MB. A
  larger one arrives piece by piece.
- All logical databases (`SELECT`) and function libraries come along. A library whose code takes over half
  a second to load is refused, and the copy with it.
- Read replicas of the database take the copy over by themselves, a few seconds later.
