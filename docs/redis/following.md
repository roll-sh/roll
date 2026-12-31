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
4. When your apps are ready, stop writing to the old server, compare a few numbers (`DBSIZE`), then
   `REPLICAOF NO ONE`. The database is a primary of its own from here on: point your apps at it.

## What to know

- **Once the link is up, the data is stored**, like everything else in the database: it's there after the
  database slept or moved, and in its history. You can branch from or go back to a moment before the copy,
  within the database's restore window.
- **The copy has to fit**: at most the memory your database may have. If it doesn't,
  the database keeps what it has, and `INFO replication` says why (`master_sync_refused:…`). It asks again
  every minute, so raise the database's memory, or make room on the old server.
- **Following ends when the database sleeps, or moves to another node**, as with each release of roll. It
  keeps all it had by then, but it's a primary of its own and gets nothing more from your server. So look
  at `ROLE` before you switch. If it says `master`, start again at step 1. That takes a new copy.
- A database sleeps when nobody has been connected to it for its idle timeout (five minutes, unless you
  changed it), also while it follows. Keep a client connected while you move, or set a longer one.
- All logical databases (`SELECT`) and function libraries come along. A library whose code takes over half
  a second to load is refused, and the copy with it.
- Read replicas of the database take the copy over by themselves, a few seconds later.
