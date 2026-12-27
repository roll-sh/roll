import { useCallback, useEffect, useRef, useState } from "react";
import { useKnown } from "@/lib/known";
import { api, type Branch, type BranchHistory, type PgTableParts } from "@/lib/roll-api";
import { useOpenCard } from "../open";
import type { GridRow } from "../grid";
import { branchPath, useDb } from "./data";
import { look, sleeping } from "./run";
import { tablesOf, type Table } from "./tables";

/** The compute SQL runs on, and whether it would have to wake for it. One that's on its way up can't be asked yet either. */
export function useCompute(of?: Branch) {
  const page = useDb();
  const branch = of ?? page.branch;
  const { project } = useOpenCard();
  const e = branch.endpoint;
  return { id: e?.id, asleep: !!e && e.state !== "running", person: !!project.role };
}
/**
 * What the page asks of the branch's compute by itself, while that's awake: until then, only what's known already.
 * One that fell asleep since says so, and is shown as asleep from then on.
 */
export function useAsked<T>(what: string | null, read: (endpoint: string) => Promise<T>, every?: number, /** The page's own when left out. */ of?: Branch) {
  const { card } = useOpenCard();
  const { branch: own, slept } = useDb();
  const branch = of ?? own;
  const { id, asleep } = useCompute(of);
  const heard = useKnown<T>(id && what !== null ? `${branchPath(card.ref, branch.id)}#${what}` : null, {
    still: asleep,
    every,
    read: () =>
      read(id!).catch((e) => {
        if (sleeping(e)) slept(branch);
        throw e;
      }),
  });
  // That's the branch's to say, not an error of what was asked.
  return sleeping(heard.error) ? { ...heard, error: undefined } : heard;
}

/** A branch's tables: names, columns and sizes. The largest thousand, and how many there are. */
export type Tables = { tables: readonly Table[]; total: number };
const tablesAt = async (endpoint: string, name?: string): Promise<Tables> => {
  const { tables, total } = await api.schema(endpoint, name);
  return { tables: tablesOf(tables), total };
};
export const useTables = (of?: Branch) => useAsked<Tables>("tables", tablesAt, undefined, of);
/** Those with this in their name, one that's called so first: also the ones past where the list ends. Null asks nothing. */
export const useNamed = (name: string | null) => useAsked<Tables>(name && "tables:" + name, (endpoint) => tablesAt(endpoint, name!));
/** What a table is made of, without what its author wrote into it. */
export const useDetail = (t: Table) => useAsked<PgTableParts>("table:" + t.id, (endpoint) => api.schemaTable(endpoint, t.id, false));
/**
 * What its author wrote: defaults, an enum's words, comments, an index's condition. That can hold a value,
 * so it's asked for once somebody wants it, and lives here only. Give the component the table's id as its key.
 */
export function useDefinitions(t: Table) {
  const { id } = useCompute();
  const [heard, set] = useState<{ of?: string; value?: PgTableParts; error?: Error }>({});
  const asked = useRef("");
  const ask = useCallback(() => {
    if (!id || asked.current === id) return;
    asked.current = id;
    set({ of: id });
    api.schemaTable(id, t.id, true).then(
      (value) => asked.current === id && set({ of: id, value }),
      (error: Error) => {
        if (asked.current !== id) return;
        asked.current = "";
        set({ of: id, error });
      },
    );
  }, [id, t.id]);
  const mine = heard.of === id ? heard : {};
  return { value: mine.value, error: mine.error, asking: !!mine.of && !mine.value && !mine.error, ask };
}
export type Definitions = ReturnType<typeof useDefinitions>;
/** The moments a branch can go back to. roll's own record: no compute is asked. */
export function useReach(every?: number) {
  const { card } = useOpenCard();
  const { branch } = useDb();
  return useKnown<BranchHistory>(`${branchPath(card.ref, branch.id)}/history`, { every, read: () => api.history(card.ref, branch.id) });
}

type Read = { sql: string; rows?: readonly GridRow[]; error?: Error };
/**
 * Rows that somebody asked for. They live here and nowhere else: they're gone with whatever shows them.
 * `null` asks nothing.
 */
export function useRows(sql: string | null) {
  const { id, person } = useCompute();
  const { again: hear } = useDb();
  const [read, set] = useState<Read | null>(null);
  const [asking, setAsking] = useState(false);
  const turn = useRef(0);
  const again = useCallback(async () => {
    const mine = ++turn.current;
    if (!id || sql === null) return set(null);
    setAsking(true);
    try {
      const rows = await look(id, sql, person);
      if (mine === turn.current) set({ sql, rows });
    } catch (e) {
      if (mine === turn.current) set({ sql, error: e as Error });
    }
    if (mine === turn.current) setAsking(false);
    void hear();
  }, [id, sql, person, hear]);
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
