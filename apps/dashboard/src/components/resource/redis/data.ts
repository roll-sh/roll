import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { ahead, saving, setKnown, useKnown, type Heard } from "@/lib/known";
import { noRoute } from "@/lib/not-open";
import { dataApi, redisApi, RespError, respArray, respText, type RedisArchive, type RedisDb, type RedisKey, type RedisKeys, type RedisReply, type RedisSettings, type Resp } from "@/lib/redis-api";
import { call } from "@/lib/roll-api";
import { asksFor, usePageAddress } from "../address";
import { begun, reworded, wrong, type Doing } from "../doing";
import { none, numbersAhead, spendAhead, useNumbers, useSpend, type OrNone, type Window } from "../numbers";
import type { Can } from "../page";
import { momentAt, theLast } from "../trace";

const LIST = "/v1/redis/databases";
export const pathOf = (id: string) => `${LIST}/${encodeURIComponent(id)}`;

/** A database as the page keeps it, without what opens it. */
export type Db = Omit<RedisDb, "redis_url" | "rest_token" | "replicas"> & { replicas: Omit<RedisDb["replicas"][number], "redis_url" | "rest_token">[] };
type Secret = { redis_url?: string; rest_token?: string; password?: string };
function without<T extends object>(from: T): Omit<T, keyof Secret> {
  const { redis_url: _, rest_token: __, password: ___, ...rest } = from as T & Secret;
  return rest;
}
/** Every database there is for this person: a branch is one of its own. Passwords are left out (`accessOf` asks when somebody copies). */
async function read(): Promise<Db[]> {
  const all = await call<RedisDb[]>("GET", LIST);
  return all.map((d) => ({ ...without(d), replicas: d.replicas.map(without) }));
}
export const useDatabases = () => useKnown<Db[]>(LIST, { every: 5000, read });
/** Reads roll's own records only: nothing is woken and no key is looked at. */
export function databaseAhead(ref: string) {
  ahead(LIST, read);
  numbersAhead(pathOf(ref));
  spendAhead(pathOf(ref));
}

/** A server that has no such route yet answers as one that keeps no numbers. */
function orNone<T>(heard: Heard<OrNone<T>>): Heard<OrNone<T>> {
  return noRoute(heard.error) ? { ...heard, value: none, error: undefined } : heard;
}
export const useRedisNumbers = (id: string | null, window: Window) => orNone(useNumbers(id && pathOf(id), window));
export const useBill = (id: string, month?: string) => orNone(useSpend(pathOf(id), month));
export const useArchives = (id: string) => useKnown<RedisArchive[]>(`${pathOf(id)}/archives`, { read: () => redisApi.archives(id) });

export type Access = { url: string; rest: string; token: string };
/** How code signs in, with the password: asked for the moment it's copied or shown, and kept nowhere. */
export async function accessOf(id: string, replica?: string): Promise<Access> {
  const d = await redisApi.get(id);
  const of = replica ? d.replicas.find((r) => r.id === replica) : d;
  if (!of) throw new Error("This copy is gone.");
  // Whoever may not see it gets the answer without it.
  if (!of.redis_url || !of.rest_token) throw new Error("Your role can't see its password.");
  return { url: of.redis_url, rest: of.rest_url, token: of.rest_token };
}
export { isFull, partOf, redisLook as lookOf } from "@/lib/redis-databases";
export const addressOf = (d: { host: string; port: number }) => `${d.host}:${d.port}`;

/** Runs one command. It wakes the database when it sleeps. */
export async function run(id: string, command: readonly string[]): Promise<RedisReply> {
  const said = await redisApi.command(id, command);
  if (said.error !== undefined) throw new Error(said.error);
  return said.result;
}

/** Runs one command as any client does: with its own password, read for this and kept nowhere. */
export async function asClient(id: string, command: readonly string[]): Promise<RedisReply> {
  const { rest, token } = await accessOf(id);
  const said = await dataApi({ rest_url: rest, rest_token: token }).run([...command]);
  if (said.t === "error") throw new RespError(said.v);
  return told(said);
}
/** Bytes that aren't text are written out, and a number too big for one stays as it was sent. */
function told(r: Resp): RedisReply {
  if (r.t === "array" || r.t === "map") return respArray(r).map(told);
  if (r.t === "bool") return r.v;
  if (r.t === "error") return `(error) ${r.v}`;
  if (r.t === "int" && Number.isSafeInteger(Number(r.v))) return Number(r.v);
  return respText(r);
}

const SOME = 100;
/** Some of its keys, asked for as any client does: with its own password, read for this and kept nowhere. */
export async function keysOf(id: string, { match, type, cursor }: { match: string; type: string; cursor: string }): Promise<RedisKeys> {
  const { rest, token } = await accessOf(id);
  const api = dataApi({ rest_url: rest, rest_token: token });
  const found: Resp[] = [];
  let next = cursor;
  // A name few keys have takes many looks. After these, somebody says whether to look on.
  for (let looks = 0; looks < 50 && found.length < SOME; looks++) {
    const said = await api.run(["SCAN", next, "COUNT", "500", ...(match ? ["MATCH", match] : []), ...(type ? ["TYPE", type] : [])]);
    if (said.t === "error") throw new RespError(said.v);
    const [at, keys] = respArray(said);
    found.push(...respArray(keys));
    next = respText(at) ?? "0";
    if (next === "0") break;
  }
  const names = found.map((k) => ({ key: respText(k) ?? "", ...(isText(k) ? {} : { binary: true as const }) }));
  const text = names.filter((n) => !n.binary);
  const about = await api.pipeline(text.flatMap(({ key }) => [["TYPE", key], ["PTTL", key], ["MEMORY", "USAGE", key]]));
  const known = text.flatMap(({ key }, i): RedisKey[] => {
    const [kind, ttl, size] = about.slice(i * 3, i * 3 + 3).map(respText);
    // It went meanwhile.
    if (ttl === "-2") return [];
    return [{ key, type: kind ?? "", ttl_ms: Number(ttl) < 0 ? null : Number(ttl), bytes: Number(size) || 0 }];
  });
  return { cursor: next === "0" ? null : next, keys: [...known, ...names.filter((n) => n.binary).map((n) => ({ ...n, type: "", ttl_ms: null, bytes: 0 }))] };
}
function isText(name: Resp) {
  if (name.t !== "bulk") return true;
  try {
    new TextDecoder("utf-8", { fatal: true }).decode(name.v);
    return true;
  } catch {
    return false;
  }
}

/** A new password, and with `cut` the end of every connection that was opened with the one before. */
export async function newPassword(id: string, cut: boolean) {
  const { status } = await redisApi.rotatePassword(id).catch((e) => Promise.reject(reworded(e, "It has no new password. " + why(e))));
  // Asleep it has no connections, and asking would wake it.
  if (cut && status.state === "active") await run(id, ["CLIENT", "KILL", "USER", "default"]).catch((e) => Promise.reject(new Error("It has a new password, but the open connections are still open. " + why(e))));
}

export const why = (e: unknown) => {
  const said = e instanceof Error ? e.message : String(e);
  return said.charAt(0).toUpperCase() + said.slice(1);
};
export const awake = (d: Db) => d.status.state === "active";

/** A branch somebody is naming. `at`: as it was then; `archive`: what it held before a restore. */
export type Draft = { at?: number; archive?: RedisArchive };
export type Settings = Partial<RedisSettings> & { name?: string; protected?: boolean };

export type Redis = {
  /** The one the page is about. */
  db: Db;
  /** The card's own. */
  root: Db;
  /** The card's own first, then its branches and theirs. */
  all: readonly Db[];
  /** What this person may do with the one that's open. */
  can: Can;
  pick: (db: Db) => void;
  doing: Readonly<Record<string, Doing>>;
  wake: (db: Db) => Promise<void>;
  sleep: (db: Db) => Promise<void>;
  draft: Draft | null;
  setDraft: (draft: Draft | null) => void;
  /** Answers why not, or nothing once it's there. */
  create: (name: string, draft: Draft) => Promise<unknown>;
  /** `held`: what it holds until then can be opened afterwards. */
  restore: (at: number, held: boolean) => Promise<void>;
  /** The last one brought back here, and to when. */
  restored: { id: string; at: number; before: string } | null;
  remove: (db: Db) => Promise<void>;
  /** Shows it at once and sends it. */
  change: (to: Settings) => Promise<void>;
  /** Opens Keys looking for these, which are never in the address. */
  look: (match: string) => void;
  looking: { match: string } | null;
  /** Opens the console with this in it, and doesn't run it. */
  write: (line: string) => void;
  written: { line: string } | null;
  again: () => Promise<void>;
};
export const RedisHere = createContext<Redis | null>(null);
export function useRedis() {
  const here = useContext(RedisHere);
  if (!here) throw new Error("useRedis is for a Redis database's own page");
  return here;
}

/** The card's database and everything that was branched from it. */
export function familyOf(all: readonly Db[], id: string): Db[] {
  const root = all.find((d) => d.id === id);
  if (!root) return [];
  const under = (d: Db): Db[] => [d, ...all.filter((b) => b.parent_id === d.id).sort((a, z) => z.created_at - a.created_at).flatMap(under)];
  return under(root);
}
/** It has no environment of its own: its mark alone says whether it is one that only admins open. */
/** What this person may do with one database: a branch has a mark of its own, which rolld answers for by name. */
export const markOf = (d: Db) => ({ name: d.protected ? "protected" : "open" });
export const rightsOf = (can: Can, d: Db): Can => can.in(markOf(d));

/** Everything the page does to its databases, in one place for its buttons, "…", ⌘K and its keys. */
export function useActions(ref: string, list: readonly Db[] | undefined, again: () => Promise<void>, can: Can): Redis | null {
  const { asked, go } = usePageAddress();
  const [doing, set] = useState<Record<string, Doing>>({});
  const [draft, setDraft] = useState<Draft | null>(null);
  const [restored, setRestored] = useState<Redis["restored"]>(null);
  const [looking, setLooking] = useState<Redis["looking"]>(null);
  const [written, setWritten] = useState<Redis["written"]>(null);

  const say = useCallback(
    (id: string, now?: Doing) =>
      set((was) => {
        const { [id]: _, ...rest } = was;
        return now ? { ...rest, [id]: now } : rest;
      }),
    [],
  );
  const act = useCallback(
    async (d: Db, says: string, what: () => Promise<unknown>) => {
      say(d.id, begun(says));
      try {
        await what();
        await again();
        say(d.id);
      } catch (e) {
        say(d.id, wrong(e, why(e), () => void act(d, says, what), () => (say(d.id), void again())));
        void again();
      }
    },
    [again, say],
  );
  const all = useMemo(() => familyOf(list ?? [], ref), [list, ref]);
  const root = all[0];
  const db = all.find(asksFor(asked)) ?? root;
  const open = useRef(db?.id);
  open.current = db?.id;
  useEffect(() => setDraft(null), [db?.id]);

  return useMemo(() => {
    if (!db || !root) return null;
    const show = (to: Settings) => setKnown<Db[]>(LIST, (was) => was.map((d) => (d.id === db.id ? { ...d, ...to } : d)));
    return {
      db,
      root,
      all,
      can: rightsOf(can, db),
      pick: (d) => go({ branch: d.id === root.id ? null : d.name }),
      doing,
      wake: (d) => act(d, "Waking", () => run(d.id, ["PING"])),
      sleep: async (d) => {
        const open = d.status.connections ?? 0;
        if (open && !(await confirmAction(`Put ${d.name} to sleep? ${open === 1 ? "The connection that's open is" : `The ${open} open connections are`} closed. The next one wakes it.`, { action: "Put to sleep", danger: false }))) return;
        await act(d, "Going to sleep", () => redisApi.unload(d.id));
      },
      draft,
      setDraft,
      create: async (name, { at, archive }) => {
        try {
          const made = await redisApi.branch(db.id, name, at, archive?.archive);
          await again();
          setDraft(null);
          go({ branch: made.name, place: null, at: null, to: null });
        } catch (e) {
          return e;
        }
      },
      restored,
      restore: async (at, held) => {
        const sure = await confirmAction(
          `Restore ${db.name} to ${momentAt(at)}? Everything written to it in the last ${theLast(Date.now() / 1000 - at)} is taken back, whoever wrote it. ${held ? "What it holds now can be opened as a branch for as long as its history is kept. " : ""}Its connections are closed, and its address stays the same.`,
          { action: `Restore ${db.name}`, danger: true, word: db.name },
        );
        if (!sure) return;
        await act(db, "Restoring", async () => {
          const { previous_state } = await redisApi.restore(db.id, at);
          setRestored({ id: db.id, at, before: previous_state });
        });
      },
      remove: async (d) => {
        if (!(await confirmAction(`Delete ${d.name}? Its keys and its history go with it, and that can't be undone.`, { danger: true, word: d.name }))) return;
        await act(d, "Deleting", async () => {
          await redisApi.remove(d.id);
          if (open.current === d.id) go({ branch: null }, true);
        });
      },
      change: async (to) => {
        show(to);
        await saving(LIST, () => redisApi.update(db.id, to)).finally(() => void again());
      },
      looking,
      look: (match) => {
        setLooking({ match });
        go({ place: "keys" });
      },
      written,
      write: (line) => {
        setWritten({ line });
        go({ place: "console" });
      },
      again,
    };
  }, [db, root, all, can, go, doing, act, draft, restored, looking, written, again]);
}
