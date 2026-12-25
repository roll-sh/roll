import { lookAgain } from "./in-time";

/** Somebody else changed the same entry since it was read. Nothing was saved. */
export class Meanwhile extends Error {
  constructor() {
    super("Somebody else changed it meanwhile, so it stays as it is now.");
  }
}

/** What an entry says, whatever order its fields came in. */
const says = (x: unknown) => JSON.stringify(x, (_, v: unknown) => (v && typeof v === "object" && !Array.isArray(v) ? Object.fromEntries(Object.entries(v).sort(([a], [b]) => (a < b ? -1 : 1))) : v));

/**
 * A list that's saved whole, which somebody else may have changed since it was read: what's there `now` with only what I
 * changed, from `was` (what I saw) to `mine`. The way back is the same the other way round: `onlyMine(mine, was, now)`.
 * `key` is what an entry is called, for those that can be changed and not only added and taken out: when somebody else
 * changed the one I did, it throws `Meanwhile`. While nobody else touched the list, mine is as I made it, its order too.
 */
export function onlyMine<T>(was: readonly T[], mine: readonly T[], now: readonly T[], key?: (x: T) => string | undefined): T[] {
  if (says(now) === says(was)) return [...mine];
  const name = (x: T) => key?.(x) ?? says(x);
  const [w, m, n] = [was, mine, now].map((all) => new Map(all.map((x) => [name(x), x])));
  const same = (a: T | undefined, b: T | undefined) => says(a) === says(b);
  const changed = new Set([...w.keys(), ...m.keys()].filter((k) => !same(w.get(k), m.get(k))));
  for (const k of changed)
    if (!same(n.get(k), w.get(k)) && !same(n.get(k), m.get(k))) {
      // The page shows what they made of it.
      setTimeout(lookAgain);
      throw new Meanwhile();
    }
  return [...now.flatMap((x) => (!changed.has(name(x)) ? [x] : m.has(name(x)) ? [m.get(name(x))!] : [])), ...mine.filter((x) => changed.has(name(x)) && !n.has(name(x)))];
}

type Version = string | number;
/** A list that the server takes whole. */
export type Whole<T> = {
  /** Which one: its changes wait for each other, or the next would be made without the one before. */
  at: string;
  /** As it is now, and its version where the server has one. */
  read: () => Promise<{ list: readonly T[]; version?: Version }>;
  /** Sends it, made from that version (`If-Match`): the server refuses one made from an older with 409 or 412. Answers the list where the server says how it kept it. */
  write: (list: T[], version?: Version) => Promise<readonly T[] | void>;
  key?: (x: T) => string | undefined;
};
const turns = new Map<string, Promise<unknown>>();
/** Reads and saves the same thing one after the other: a second press that read it before the first was saved would lose that. */
export function inTurn<R>(at: string, run: () => Promise<R>): Promise<R> {
  const mine = (turns.get(at) ?? Promise.resolve()).then(run, run);
  turns.set(at, mine);
  return mine;
}
/**
 * Saves one change of it: read right before, changed, and sent. `change` gets the list as it is now, and where the page
 * has made the new one already, that's `(now) => onlyMine(was, mine, now, key)`. Answers the way back, which takes back
 * only this change, and the same way.
 */
export function saveMine<T>(of: Whole<T>, change: (now: readonly T[]) => readonly T[]): Promise<() => Promise<unknown>> {
  return inTurn(of.at, async () => {
    for (let left = 3; ; left--) {
      const { list: was, version } = await of.read();
      const to = [...change(was)];
      const back = (mine: readonly T[]) => () => saveMine(of, (now) => onlyMine(mine, was, now, of.key));
      if (says(to) === says(was)) return back(to);
      try {
        return back((await of.write(to, version)) ?? to);
      } catch (e) {
        // Somebody was faster: read again.
        if (left === 1 || version === undefined || !(e instanceof Error && "status" in e && (e.status === 409 || e.status === 412))) throw e;
      }
    }
  });
}
