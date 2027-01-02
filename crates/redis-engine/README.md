# redis-engine

The Redis-compatible data engine behind roll's serverless Redis. It is pure and synchronous: one
`Engine` is one shard (16 logical databases). `redis-server` wraps each shard in a mutex and adds
networking, tenancy, persistence and replication.

The reference is **Valkey 9.2**, and the goal is byte-for-byte reply compatibility with it. Every
reply, error message, encoding name (`OBJECT ENCODING`), keyspace notification and edge case should
match. When in doubt, ask a real Valkey (see Testing) or read its source (BSD-3-Clause,
`LICENSE-BSD-VALKEY`).

## Layout

| file | what |
| --- | --- |
| `engine.rs` | `Engine`: dispatch (arity, ACL, MULTI queueing, OOM, replica read-only), stats, slowlog, WATCH, blocking, eviction, active expiry, effects |
| `cx.rs` | `Cx`, the handler context, and `KeyMut`, the write guard |
| `commands/*.rs` | one module per family, each exports `pub static COMMANDS: &[Command]` |
| `commands/mod.rs` | `Command`, flags, `cmd!` / `container!` macros, `Error`, arg helpers |
| `types/*.rs` | aggregate types (`List`, `Hash`, `Set`, `ZSet`, `Stream`) |
| `dict.rs` | chained hash table with incremental rehash and SCAN cursors that survive it |
| `pack.rs` | `Pack`, a listpack-like compact encoding for small aggregates |
| `value.rs` | `Value`, `Entry`, `Kind`, `Str` (`SmallVec<[u8; 22]>`) |
| `hub.rs` | pub/sub and MONITOR (`Sink` is how out-of-band data reaches a client) |
| `acl/` | users, selectors, permission bitmaps (`index.rs`; `spec.rs` is generated from Valkey's commands), ACL LOG; `commands/acl.rs` is the `ACL` command |
| `config.rs` | `CONFIG GET/SET` parameters |
| `notify.rs` | keyspace notification classes |
| `decimal.rs` | INCRBYFLOAT arithmetic (quad-precision behaviour of Redis on arm64) |

## Writing a command

```rust
pub static COMMANDS: &[Command] = &[
    //    name     arity  flags                     first last step handler group
    cmd!("lpush", -3, WRITE | DENYOOM | FAST, 1, 1, 1, lpush, List),
    // movable keys: a function returning key argument indexes
    cmd!("lmpop", -4, WRITE, keys = lmpop_keys, lmpop, List),
    // containers dispatch on args[1] to `subs`
    container!("xinfo", 0, Stream, XINFO),
];

pub fn lpush(cx: &mut Cx, args: &[Bytes]) -> CmdResult {
    let mut e = cx.get_or_create(&args[1], Kind::List)?;  // WRONGTYPE handled
    for v in &args[2..] { e.list().push_front(v); }
    let len = e.list().len();
    e.notify(notify::LIST, "lpush");                       // before the guard drops
    Ok(Reply::Int(len as i64))
}
```

- `args[0]` is the command name. Arity is checked before the handler runs; arity errors for
  subcommands use `container|sub`.
- Return `Err(Error)` for error replies. Shared errors: `WRONGTYPE`, `NOT_INT`, `NOT_FLOAT`,
  `SYNTAX`, `NO_KEY`, `OVERFLOW`, `OUT_OF_RANGE`; helpers `int()`, `float()`, `eq()` (case-insensitive
  option match), `range()`, `timeout_secs()`.
- Validate **all** arguments before modifying anything, like Redis does.

### Key access (`Cx`)

| call | use |
| --- | --- |
| `cx.get(key)` / `cx.get_list(key)?` … | read (lazy expiry, LRU touch, hit/miss stats); typed getters return WRONGTYPE |
| `cx.peek(key)` | read without touching LRU or stats |
| `cx.check_type(key, Kind)?` | `Ok(false)` if missing, WRONGTYPE if different |
| `cx.get_mut(key)` / `cx.get_mut_typed(key, Kind)?` | `KeyMut` for an existing key |
| `cx.get_or_create(key, Kind)?` | `KeyMut`, creating an empty value (emits `new`) |
| `cx.set(key, Value, keep_ttl)` | overwrite (removes TTL unless `keep_ttl`) |
| `cx.delete(key)` / `cx.take(key)` | delete / remove and return the entry |
| `cx.set_expire(key, at_ms)` / `cx.expire_of(key)` | TTLs (absolute Unix ms, 0 = none) |
| `cx.notify(class, event, key)` | keyspace notification |

**`KeyMut` does the bookkeeping on drop**: memory accounting (each type's `mem()` must be O(1)
and maintained incrementally), marking the key modified (WATCH, blocked clients, propagation), and
deleting aggregates that became empty (with a `del` notification, after your own events, so call
`e.notify(..)` before the guard drops). Call `e.unchanged()` when the command turned out to be a
no-op (e.g. SADD of existing members) so it isn't propagated.

### Propagation (replication and durability)

A command that changed data is propagated **as is** unless the handler rewrites it. Anything
non-deterministic must be rewritten with `cx.propagate_as(args)`:

- relative TTLs → absolute (`SET … PXAT`, `PEXPIREAT`);
- random choices → the concrete effect (`SPOP` → `SREM key members…`);
- `INCRBYFLOAT` → `SET key value KEEPTTL`;
- blocking pops when served → the non-blocking form (`BLPOP` → `LPOP key`, `BLMOVE` → `LMOVE`);
- `XADD *` → the generated ID; `XREADGROUP`/`XCLAIM` → `XCLAIM … JUSTID`-style deterministic forms
  (match what Redis propagates).

A database made with `durability: sync` answers a write once its effects are stored, on a connection
and over HTTP (commands, pipelines, transactions and the console), and so is a command that waited
for a key and then wrote (`BLPOP`, `BLMOVE`, `XREADGROUP`). Reads don't wait, on either: a read can
see a write of somebody else's that isn't stored yet.

Replicas replay effects with `Mode::Replay` (no expiry checks, no rewriting). `cx.no_propagate()`
skips the command itself (EXEC, EVAL propagate their inner effects instead).

### Blocking commands

When there is nothing to return, call `return Ok(cx.block_on(keys, timeout_ms, timeout_reply))`.
Inside MULTI or scripts it returns `timeout_reply` immediately. When a watched key changes, the
engine **re-runs the whole command** for the blocked client (`Mode::Unblock`); if it blocks again
it keeps its place in the queue. So a blocking handler is just "try; if empty, `block_on`".

### Types

Each type in `types/` owns its encodings and reports Redis' `OBJECT ENCODING` names with Redis'
thresholds (from `cx.cfg()`: `hash-max-listpack-entries`, `set-max-intset-entries`, …). Use `Pack`
for small encodings and convert when limits are exceeded (Redis never converts back, except where
it does). `mem()` must be O(1).

## Testing

1. **Unit tests** next to the code (`cargo test -p redis-engine`). Use `Engine::standalone()` and
   `Client::new(1)`; call `engine.call(&mut client, &args)`.
2. **Differential tests against real Valkey**: scripts in `crates/redis-server/tests/compat/*.txt`
   run against `valkey/valkey:9.2.2-alpine` in Docker and against roll; every reply must be identical. See the
   syntax at the top of `crates/redis-server/tests/compat.rs`.

   ```sh
   ROLL_COMPAT_FILTER=lists cargo test -p redis-server --test compat _with_valkey -- --ignored   # one file
   cargo test -p redis-server --test compat _with_valkey -- --ignored                            # all
   ```

   (They need Docker, so without `--ignored` they're listed as ignored.)

   Each run starts its own throwaway container. To poke at real Valkey by hand, start your own
   (`docker run -d --rm --name <unique-name> valkey/valkey:9.2.2-alpine`, then `docker exec <name> valkey-cli …`).

3. **Fuzzing**: `crates/redis-server/tests/fuzz_diff.rs` sends random commands to both servers and
   prints where they differ (`ROLL_FUZZ_REDIS=<host:port of a Valkey>`).

## Not like Valkey

- Path hashes (`PHSET`, `PHGET`, … `PHSCAN`) and `HOTKEYS` aren't implemented.
- Valkey's modules (JSON, Bloom filters, search) aren't part of this engine.
- A number a script stores with `SET` is `embstr` in Valkey, `int` here (`OBJECT ENCODING`).
- `MEMORY USAGE` and `MEMORY STATS` report roll's own memory.
- A text pattern in a script has at most 2,000 items that repeat, may be left out or are captures
  (`pattern too complex`). Valkey's Lua has no such limit. How deep `cjson` and `cmsgpack` go, if a
  script raises their own limits, depends on the thread's stack.
- No string is longer than 512 MB or than the plan's memory, whatever `proto-max-bulk-len` says. A command that makes one more
  than 1 MB longer, `COPY` and `BITOP` are refused (`OOM`) if that doesn't fit under `maxmemory`, before and not after it, also in
  a transaction and in a script, where Valkey lets them through.
- `SRANDMEMBER`, `HRANDFIELD` and `ZRANDMEMBER` with a negative count, `SORT` with many `GET`s and `KEYS` answer with an error
  if the reply would take some hundred MB.
- `MGET`, `HMGET`, `HGETEX`, `XREAD`, `XREADGROUP`, `XCLAIM` and `SORT` answer with an error if all their values together take more
  than 256 MB (`OOM the reply takes …`), and `SORT … STORE` if its list doesn't fit under `maxmemory`. A single value may be as long as
  it is. Past 256 MB of replies in one transaction, commands that answer with what's stored, and scripts, aren't run: each has an error at its
  place (`OOM the command wasn't run …`). All other writes are still done.
- What scripts and functions hold in Lua is part of `used_memory`, which it isn't in Valkey. With `noeviction` it counts towards
  `maxmemory` before a command, without what the last scripts left behind. With the other policies only what functions keep beyond
  128 MB does, so a key goes for nothing else than keys.
- A bare byte 0xff in an inline command, or in the first line of a script or function, is kept, as
  Valkey on arm64 does. Valkey on x86-64 drops it (`sdsparsearg` reads it as "no character").
- A script's answer that is in itself is the error `reached lua stack limit`. One that takes more than 256 MB, as a value can be
  in it many times, is an error, but a single value may be as long as it is. `cjson.encode` and `cmsgpack.pack` end at 256 MB
  or 10 million values, and a command's arguments from a script at 576 MB.
- On a cluster or behind the edge, `MIGRATE`, `REPLICAOF` and `FAILOVER` connect to public addresses
  only (`Config::refused_addr`; rolld's `ROLL_REDIS_ALLOW_PRIVATE` allows the others).
- In a database with a plan what one script or transaction writes has an end, as it's kept until all of it goes out: the plan's memory,
  64 to 128 MB. A `DEL` of a key of 30 bytes takes 200, so that's 300,000 of them on the smallest plan. Past it each write answers
  `OOM command not allowed: this script or transaction writes too much at once. Do it in parts`, and what was written stays. So does a
  `SORT … STORE` of some two million values, and an `XCLAIM` of some 180,000 ids. `XREADGROUP` and `XAUTOCLAIM` give no more than some 180,000 entries at once, the rest the
  next time. (`src/written.rs`)
- The functions of a database with a plan take 8 MB at the most, their names and descriptions. All that one transaction or pipeline loads
  of them has a second together.
- Unordered listings (`KEYS`, `SMEMBERS` of a hash table) come in another order.
- A script can be ended between its commands too, and not only every 100,000 instructions. And after five seconds also
  where `busy-reply-threshold` is 0 or more than that.
- On a node with others, 16 databases of an account run scripts (`EVAL`, `FCALL`, `MIGRATE`, `DEBUG`) at the same time. Those of
  further ones wait, and after five seconds answer `BUSY Scripts of your other databases are running …`.
  The 16 is chosen, not measured (`long::THREADS` in `crates/redis-server`).

A feature comes from Valkey's documentation, source or behaviour. Don't read or port the source of
Redis 7.4 or later, or of its modules: it is under another licence.
