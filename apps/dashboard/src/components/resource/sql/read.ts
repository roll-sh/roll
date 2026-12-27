import { useCallback, useEffect, useRef, useState } from "react";
import { useKnown } from "@/lib/known";
import type { GridRow } from "../grid";
import { useSql, type Parts, type Tables } from "./host";
import type { Table } from "./tables";

/** What a page asks of the branch by itself, while that's awake: until then, only what's known already. */
function useAsked<T>(what: string | null, read: () => Promise<T>) {
  const { path, asleep, sleeping } = useSql();
  const heard = useKnown<T>(what === null ? null : `${path}#${what}`, { still: asleep, read });
  // That's the branch's to say, not an error of what was asked.
  return sleeping?.(heard.error) ? { ...heard, error: undefined } : heard;
}

export function useTables() {
  const { tables } = useSql();
  return useAsked<Tables>("tables", () => tables());
}
/** Those with this in their name, one that's called so first: also the ones past where the list ends. Null asks nothing. */
export function useNamed(name: string | null) {
  const { tables } = useSql();
  return useAsked<Tables>(name && "tables:" + name, () => tables(name!));
}
/** What a table is made of, without what its author wrote into it. */
export function useDetail(t: Table) {
  const { parts } = useSql();
  return useAsked<Parts>("table:" + t.id, () => parts(t, false));
}
/**
 * What its author wrote: defaults, an enum's words, comments, an index's condition. That can hold a value,
 * so it's asked for once somebody wants it, and lives here only. Give the component the table's id as its key.
 */
export function useDefinitions(t: Table) {
  const { at, parts } = useSql();
  const id = at.id;
  const [heard, set] = useState<{ of?: string; value?: Parts; error?: Error }>({});
  const asked = useRef("");
  const read = useRef(parts);
  read.current = parts;
  const table = useRef(t);
  table.current = t;
  const ask = useCallback(() => {
    if (asked.current === id) return;
    asked.current = id;
    set({ of: id });
    read.current(table.current, true).then(
      (value) => asked.current === id && set({ of: id, value }),
      (error: Error) => {
        if (asked.current !== id) return;
        asked.current = "";
        set({ of: id, error });
      },
    );
  }, [id]);
  const mine = heard.of === id ? heard : {};
  return { value: mine.value, error: mine.error, asking: !!mine.of && !mine.value && !mine.error, ask };
}
export type Definitions = ReturnType<typeof useDefinitions>;

type Read = { sql: string; rows?: readonly GridRow[]; error?: Error };
/**
 * Rows that somebody asked for. They live here and nowhere else: they're gone with whatever shows them.
 * `null` asks nothing.
 */
export function useRows(sql: string | null) {
  const { at, look, again: hear } = useSql();
  const id = at.id;
  const [read, set] = useState<Read | null>(null);
  const [asking, setAsking] = useState(false);
  const turn = useRef(0);
  const again = useCallback(async () => {
    const mine = ++turn.current;
    if (sql === null) return set(null);
    setAsking(true);
    try {
      const rows = await look(sql);
      if (mine === turn.current) set({ sql, rows });
    } catch (e) {
      if (mine === turn.current) set({ sql, error: e as Error });
    }
    if (mine === turn.current) setAsking(false);
    void hear();
  }, [sql, look, hear]);
  useEffect(() => {
    void again();
    return () => void turn.current++;
  }, [again]);
  // Another branch's rows are never shown as this one's.
  const of = useRef(id);
  if (of.current !== id) {
    of.current = id;
    if (read) set(null);
  }
  return { rows: read?.rows, error: read?.sql === sql ? read?.error : undefined, asking, again };
}
