import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { ahead, saving, setKnown, useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import type { ServerlessChange, ServerlessDb, ServerlessDetail, ServerlessUsage } from "@/lib/serverless-api";
import { serverlessPath } from "@/lib/serverless-databases";
import { usePageAddress } from "../address";
import { begun, wrong, type Doing } from "../doing";
import type { Series } from "../numbers";
import type { Can } from "../page";
import { momentAt, theLast } from "../trace";
import { why } from "../why";
import type { Product } from "./product";

type Db = ServerlessDb;
type Detail = Db & ServerlessDetail;

export const pathOf = (p: Product, id: string) => serverlessPath(p.kind, id);

// ── what's heard ──

const branchesPath = (p: Product, id: string) => `${pathOf(p, id)}/branches`;
/** Reads roll's own records only: nothing is woken and nothing stored in it is looked at. */
export function databaseAhead(p: Product, ref: string) {
  ahead(pathOf(p, ref), () => p.api.get(ref));
  ahead(branchesPath(p, ref), () => p.api.branches(ref));
  daysAhead(p, ref, "30d");
}
const EVERY = { every: 15_000 };
const useDetail = (p: Product, id: string | null) => useKnown<Detail>(id && pathOf(p, id), { ...EVERY, read: () => p.api.get(id!) });
const useBranchesOf = (p: Product, id: string | null) => useKnown<Db[]>(id && branchesPath(p, id), { ...EVERY, read: () => p.api.branches(id!) });
/** The way from a branch the address names up to the card's own database. Nothing when it isn't one of its branches. */
async function wayUp(p: Product, root: string, id: string): Promise<Db[]> {
  const way: Db[] = [];
  for (let at: string | null = id; at && at !== root; at = way.at(-1)!.parent_id) {
    // A branch of a branch of a branch: nobody has more of them than this.
    if (way.length === 20) return [];
    const db = await p.api.get(at);
    if (db.deleted_ms !== null || !db.parent_id) return [];
    way.push(db);
  }
  return way;
}

const DAY = 86_400;
export const spans = { "7d": 7, "30d": 30, "90d": 90 } as const;
export type Span = keyof typeof spans;
export type Days = { series: Series; usage: ServerlessUsage };
const usagePath = (p: Product, id: string, span: Span) => `${pathOf(p, id)}/usage?days=${spans[span]}`;
/** It's metered by the day (UTC), so a step is a day and what's counted is that day's. A day that isn't there had no use. */
export function seriesOf(days: ServerlessUsage["by_day"], span: Span, now = Date.now()): Series {
  const of = new Map(days.map((d) => [d.day, d]));
  const first = Math.floor(now / 1000 / DAY) - spans[span] + 1;
  const rows = Array.from({ length: spans[span] }, (_, i) => of.get(new Date((first + i) * DAY * 1000).toISOString().slice(0, 10)));
  const count = (key: "queries" | "rows_read" | "rows_written") => rows.map((d) => d?.[key] ?? 0);
  return { range: span === "7d" ? "7d" : "30d", step_s: DAY, from: first * DAY, to: (first + spans[span]) * DAY, awake: rows.map(() => 1), series: { queries: count("queries"), rows_read: count("rows_read"), rows_written: count("rows_written") }, totals: {} };
}
const days = async (p: Product, id: string, span: Span): Promise<Days> => {
  const usage = await p.api.usage(id, spans[span]);
  return { usage, series: seriesOf(usage.by_day, span) };
};
export const useDays = (p: Product, id: string, span: Span) => useKnown<Days>(usagePath(p, id, span), { every: 300_000, read: () => days(p, id, span) });
export const daysAhead = (p: Product, id: string, span: Span) => ahead(usagePath(p, id, span), () => days(p, id, span));
export const useInfo = (p: Product) => useKnown(`/v1/${p.kind}`, { read: p.api.info });

// ── what the page does ──

/** A branch somebody is naming. `at`: as it was then, in Unix seconds. */
export type Draft = { at?: number };
export type Page = {
  product: Product;
  /** The one the page is about. What only its own answer has isn't there until that's read. */
  db: Db & Partial<ServerlessDetail>;
  /** The card's own. */
  root: Db;
  /** The card's own first, then its branches. */
  all: readonly Db[];
  /** What this person may do with the one that's open. */
  can: Can;
  pick: (db: Db) => void;
  doing: Readonly<Record<string, Doing>>;
  draft: Draft | null;
  setDraft: (draft: Draft | null) => void;
  /** Answers why not, or nothing once it's there. */
  create: (name: string, draft: Draft) => Promise<unknown>;
  restore: (at: number) => Promise<void>;
  /** The last one brought back here, to when, and the database that has what it held until then. */
  restored: { id: string; at: number; before: string } | null;
  remove: (db: Db) => Promise<void>;
  /** Shows it at once and sends it. */
  change: (to: ServerlessChange) => Promise<void>;
  /** Opens SQL with this in it, and doesn't run it. */
  write: (sql: string) => void;
  written: { sql: string } | null;
  again: () => Promise<void>;
};
export const PageHere = createContext<Page | null>(null);
export function usePage() {
  const here = useContext(PageHere);
  if (!here) throw new Error("usePage is for a serverless database's own page");
  return here;
}
/** What it says beside its name while it's being restored: it can be used, and answers once that's done. */
export const restoringOf = (d: Pick<Db, "restoring_ms" | "restoring_failed_ms">) => (!d.restoring_ms ? "" : d.restoring_failed_ms ? "Couldn't be restored yet, trying again" : "Being restored");
/** It has no environment of its own: its mark alone says whether it's one that only admins change. */
export const markOf = (d: Pick<Db, "protected">) => ({ name: d.protected ? "protected" : "open" });

/** The card's database and its branches, as far as somebody has looked: those made from it, and the way to the one that's open with its own. */
export function useDatabase(p: Product, ref: string, may: Can) {
  const { asked, go } = usePageAddress();
  const own = useDetail(p, ref);
  const direct = useBranchesOf(p, own.value && own.value.deleted_ms === null ? ref : null);
  const near = asked.branch && direct.value?.find((b) => b.id === asked.branch || b.name === asked.branch);
  // One that isn't made from the card's own directly: asked for by its id, once that's known.
  const far = asked.branch && asked.branch !== ref && direct.value && !near ? asked.branch : null;
  const way = useKnown<Db[]>(far && `${pathOf(p, ref)}#way:${far}`, { read: () => wayUp(p, ref, far!) });
  const openId = near ? near.id : far ? (way.value?.[0]?.id ?? null) : ref;
  const detail = useDetail(p, openId !== ref ? openId : null);
  const under = useBranchesOf(p, openId !== ref ? openId : null);
  const root = own.value;
  /** The branch the address names isn't one of these: the card's own is shown, and says so. */
  const lost = !!far && (!!way.error || way.value?.length === 0);
  const waits = !!asked.branch && asked.branch !== ref && !lost && !near && !way.value && !direct.error;
  const db: Page["db"] | undefined = openId === ref || lost ? root : (detail.value ?? (near || way.value?.[0]) ?? root);

  const all = useMemo(() => {
    if (!root) return [];
    const seen = new Map<string, Db>([[root.id, root]]);
    for (const b of [...(direct.value ?? []), ...(way.value ?? []).toReversed(), ...(under.value ?? [])]) if (!seen.has(b.id)) seen.set(b.id, b);
    return [...seen.values()];
  }, [root, direct.value, way.value, under.value]);
  const ownAgain = own.again, directAgain = direct.again, detailAgain = detail.again, underAgain = under.again;
  const again = useCallback(async () => void (await Promise.all([ownAgain(), directAgain(), detailAgain(), underAgain()])), [ownAgain, directAgain, detailAgain, underAgain]);

  const [doing, set] = useState<Record<string, Doing>>({});
  const [draft, setDraft] = useState<Draft | null>(null);
  const [restored, setRestored] = useState<Page["restored"]>(null);
  const [written, setWritten] = useState<Page["written"]>(null);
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
  const isRestoring = !!db?.restoring_ms && db.deleted_ms === null;
  useEffect(() => {
    if (!isRestoring) return;
    const timer = setInterval(() => void again(), 3000);
    return () => clearInterval(timer);
  }, [isRestoring, again]);
  const open = useRef(db?.id);
  open.current = db?.id;
  useEffect(() => setDraft(null), [db?.id]);

  const page = useMemo((): Page | null => {
    if (!db || !root || waits) return null;
    return {
      product: p,
      db,
      root,
      all,
      can: may.in(markOf(db)),
      pick: (d) => go({ branch: d.id === root.id ? null : d.id }),
      doing,
      draft,
      setDraft,
      create: async (name, { at }) => {
        try {
          const made = await p.api.branch(db.id, name, at === undefined ? undefined : at * 1000);
          await again();
          setDraft(null);
          go({ branch: made.id, place: null, at: null, to: null });
        } catch (e) {
          return e;
        }
      },
      restored,
      restore: async (at) => {
        const sure = await confirmAction(
          `Restore ${db.name} to ${momentAt(at)}? Everything written to it in the last ${theLast(Date.now() / 1000 - at)} is taken back, whoever wrote it. What it holds now is kept for some days, as a deleted database you can bring back. Its address stays the same.`,
          { action: `Restore ${db.name}`, danger: true, word: db.name },
        );
        if (!sure) return;
        await act(db, "Restoring", async () => {
          const { previous } = await p.api.restore(db.id, at * 1000);
          setRestored({ id: db.id, at, before: previous });
        });
      },
      remove: async (d) => {
        if (!(await confirmAction(`Delete ${d.name}? What connects to it can't any more. You can bring it back for some days.`, { danger: true, word: d.name }))) return;
        await act(d, "Deleting", async () => {
          await p.api.remove(d.id);
          setKnown<Db[]>(branchesPath(p, d.parent_id ?? root.id), (was) => was.filter((b) => b.id !== d.id));
          if (open.current === d.id) go({ branch: null }, true);
          offerBack(p, d, again);
        });
      },
      change: async (to) => {
        const path = pathOf(p, db.id);
        setKnown<Detail>(path, (was) => ({ ...was, ...to }));
        await saving(path, () => p.api.update(db.id, to)).finally(() => void again());
      },
      written,
      write: (sql) => {
        setWritten({ sql });
        go({ place: "sql" });
      },
      again,
    };
  }, [p, db, root, all, may, waits, go, doing, act, draft, restored, written, again]);
  return { heard: own, page, lost };
}

/** Says that it's deleted, with the way back. `done`: what else has to be as it was. */
export function offerBack(p: Product, d: Pick<Db, "id" | "name">, done: () => unknown) {
  const back = () =>
    void p.api.undelete(d.id).then(
      async () => {
        await done();
        showNotice({ text: `${d.name} is back` });
      },
      (e) => noticeFailed(`Couldn't bring ${d.name} back`, e),
    );
  showNotice({ text: `${d.name} is deleted`, action: { label: "Bring it back", run: back } });
}
