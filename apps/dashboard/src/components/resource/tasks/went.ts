import { useCallback, useEffect, useRef, useState } from "react";
import { over, read, type Run } from "./data";

/** Runs that began because somebody continued or repeated others, and how each ended. */
export type Went = { ids: readonly string[]; ended: Readonly<Record<string, Run>> };
export const through = (w: Went) => w.ids.every((id) => w.ended[id]);

async function look(base: string, fn: string, w: Went): Promise<Went> {
  const left = new Set(w.ids.filter((id) => !w.ended[id]));
  const ended = { ...w.ended };
  let cursor: string | undefined;
  for (let pages = 0; left.size && pages < 5; pages++) {
    const { list, more } = await read.runs(base, { function: fn, limit: Math.min(1000, Math.max(100, left.size + 50)), cursor });
    for (const r of list) if (left.delete(r.id) && over(r)) ended[r.id] = r;
    // What isn't here any more has no end to tell of.
    if (!more) return { ids: w.ids.filter((id) => !left.has(id)), ended };
    cursor = more;
  }
  return { ids: w.ids, ended };
}

/** Those still going when a page was closed, by its base: opened again, it goes on following them. */
const kept = new Map<string, Readonly<Record<string, Went>>>();

/** Follows such runs, by function, until the last is over: `tell` hears it once. */
export function useWent(base: string, tell: (fn: string, w: Went) => void) {
  const [went, set] = useState<Readonly<Record<string, Went>>>(() => kept.get(base) ?? {});
  const now = useRef({ went, tell });
  now.current = { went, tell };
  const follow = useCallback((fn: string, ids: readonly string[]) => {
    if (!ids.length) return;
    set((all) => {
      const had = all[fn];
      return { ...all, [fn]: had && !through(had) ? { ids: [...had.ids, ...ids], ended: had.ended } : { ids, ended: {} } };
    });
  }, []);
  useEffect(() => void kept.set(base, Object.fromEntries(Object.entries(went).filter(([, w]) => !through(w)))), [base, went]);
  const goes = Object.values(went).some((w) => !through(w));
  useEffect(() => {
    if (!goes) return;
    let gone = false;
    let rounds = 0;
    let timer: ReturnType<typeof setTimeout>;
    const round = async () => {
      if (!document.hidden)
        for (const [fn, w] of Object.entries(now.current.went)) {
          if (through(w)) continue;
          const next = await look(base, fn, w).catch(() => w);
          if (gone) return;
          set((all) => {
            // More of them may have gone on in the meantime.
            const ids = all[fn].ids.filter((id) => next.ids.includes(id) || !w.ids.includes(id));
            return { ...all, [fn]: { ids, ended: next.ended } };
          });
          if (next.ids.length && through(next)) now.current.tell(fn, next);
        }
      timer = setTimeout(round, rounds++ < 24 ? 2500 : 15_000);
    };
    timer = setTimeout(round, 1200);
    return () => {
      gone = true;
      clearTimeout(timer);
    };
  }, [base, goes]);
  return { went, follow };
}
