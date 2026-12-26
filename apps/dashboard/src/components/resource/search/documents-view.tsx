import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Braces, Plus, RefreshCw, Search, SquareTerminal } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { copyOrSay } from "@/lib/notice";
import { esJson, esRaw, indexPath } from "@/lib/search-api";
import { hitKey } from "@/lib/search-tail";
import { columnsOf, formatJson, hitSources, nextSort, sortField, sourceCells, timeBuckets, timeFieldOf, visibleColumns, writeRequest, type TableSort, type TimeBucket, type TimeRange } from "@/lib/search-docs";
import { Grid, type GridColumn, type GridItem, type GridRow } from "../grid";
import { Pick } from "../settings";
import { Button, Say } from "../states";
import { Asleep } from "./asleep";
import { Columns } from "./columns";
import { useRecorded, useSearch, why } from "./data";
import { DocumentEditor } from "./document-editor";
import { One } from "./document-one";
import { cellType, leaves, read as readable, searchFor, searchText, type Asked } from "./documents";
import type { Held } from "./indexes";
import type { Made } from "./made";
import { Times } from "./times";
import { NotSaved, useUnsavedDocuments } from "./unsaved";

/** More than these are found by searching, not by going on. */
const MOST = 2000;
const CELL = 240;
export const LASTS = [["", "All time"], ["15m", "Last 15 minutes"], ["1h", "Last hour"], ["24h", "Last 24 hours"], ["7d", "Last 7 days"], ["30d", "Last 30 days"]] as const;

export type Hit = { _index: string; _id: string; _routing?: string; _seq_no?: number; _primary_term?: number; /** As it's stored, never written anew. */ source?: string };
type Answer = { took: number; hits: { total?: { value: number; relation: "eq" | "gte" }; hits: Omit<Hit, "source">[] } };
type Read = { /** What was asked for. */ of: Asked; hits: Hit[]; total: number; more: boolean; took: number; times: TimeBucket[] };

/** Documents by the page. They're kept while they're on screen and nowhere else. */
function useDocuments(index: string, asked: Asked, may: boolean) {
  const { cluster: c, again: heard } = useSearch();
  const [read, set] = useState<Read>();
  const [error, fail] = useState("");
  const [asking, ask] = useState(false);
  const turn = useRef(0);
  const get = useCallback(
    async (after?: Read) => {
      const now = ++turn.current;
      ask(true);
      fail("");
      try {
        const from = after?.hits.length ?? 0;
        const { value, text } = await esRaw<Answer>(c.id, "POST", `${indexPath(index)}/_search`, searchFor(asked, from));
        if (now !== turn.current) return;
        const sources = hitSources(text);
        const hits = [...(after?.hits ?? []), ...value.hits.hits.map((h, i) => ({ ...h, source: sources[i] }))];
        const total = value.hits.total?.value ?? hits.length;
        set({ of: asked, hits, total, more: value.hits.hits.length > 0 && hits.length < total, took: value.took, times: after?.times ?? timeBuckets(value) });
        if (!after) void heard();
      } catch (e) {
        if (now === turn.current) fail(why(e));
      } finally {
        if (now === turn.current) ask(false);
      }
    },
    [c.id, index, asked, heard],
  );
  const latest = useRef(get);
  latest.current = get;
  /** What's on screen, or on its way, is of this. */
  const had = useRef<Asked>(undefined);
  // What was asked before stays, dimmed, until the next is here. Waking up isn't asking again.
  useEffect(() => {
    if (!may || had.current === asked) return;
    had.current = asked;
    void latest.current();
  }, [asked, may]);
  useEffect(
    () => () => {
      turn.current++;
      had.current = undefined;
    },
    [],
  );
  return {
    read,
    error,
    asking,
    again: () => {
      had.current = asked;
      return get();
    },
    more: () => get(read),
  };
}

/** Which columns somebody picked: names of fields, kept in their browser as before. */
const pickedAt = (cluster: string, index: string) => `roll.search.columns.${cluster}/${index}`;
function usePicked(cluster: string, index: string) {
  const at = pickedAt(cluster, index);
  const [picked, set] = useState<string[] | null>(() => {
    try {
      const v = JSON.parse(localStorage.getItem(at) ?? "null");
      return Array.isArray(v) && v.length && v.every((c) => typeof c === "string") ? v : null;
    } catch {
      return null;
    }
  });
  const pick = (to: string[] | null) => {
    set(to?.length ? to : null);
    try {
      if (to?.length) localStorage.setItem(at, JSON.stringify(to));
      else localStorage.removeItem(at);
    } catch {
      // It holds for as long as it's open.
    }
  };
  return [picked, pick] as const;
}

const value = (v: string | undefined) => (v === undefined || v === "null" ? null : readable(v));

/** An index's documents, for somebody who pressed for them. */
export function Documents({ of: h, made }: { of: Held; made: Made }) {
  const recorded = useRecorded();
  const { cluster: c, can, write } = useSearch();
  const time = useMemo(() => timeFieldOf(made.fields), [made.fields]);
  const [asked, set] = useState<Asked>({ words: "", sort: null, time, range: { last: null } });
  const [typed, type] = useState("");
  const asleep = c.status.state !== "loaded";
  const { read: last, error, asking, again, more } = useDocuments(h.name, asked, !asleep);
  // What was there before isn't what this asked for, once it's known that it didn't work.
  const read = error && last?.of !== asked ? undefined : last;
  const [picked, pick] = usePicked(c.id, h.name);
  /** The document that's open, as it was read. `saved`: it was changed since, so only the list says how it is. */
  const [opened, open] = useState<{ hit: Hit; saved?: boolean }>();
  const [making, make] = useState(false);
  const { all: typing, keep, here } = useUnsavedDocuments(c.id, h.name);
  const fresh = `new ${h.name}`;
  const [of, setOf] = useState(asked);
  if (of !== asked) {
    setOf(asked);
    open(undefined);
  }
  const cells = useMemo(() => read?.hits.map((d) => sourceCells(d.source)) ?? [], [read?.hits]);
  const paths = useMemo(() => columnsOf(cells.slice(0, 200).map((m) => m.keys()), Infinity), [cells]);
  const names = visibleColumns(picked, paths);
  const shape = names.join("\n");
  const columns = useMemo(() => {
    const types = new Map(made.fields.map((f) => [f.name, f.type]));
    return [
      { name: "_id", type: "text", key: true, unsorted: "It can't be put in order by its id" },
      ...shape.split("\n").filter(Boolean).map((name): GridColumn => ({ name, type: cellType(types.get(name)), unsorted: sortField(name, made.fields) ? undefined : "It can't be put in order by this" })),
    ];
  }, [shape, made.fields]);
  const rows = useMemo(() => (read?.hits ?? []).map((d, y): GridRow => columns.map((col, x) => (x ? value(cells[y].get(col.name)) : d._id))), [read?.hits, columns, cells]);
  const order = (sort: TableSort | null) => set({ ...asked, sort });
  const range = asked.range;
  const narrowed = "gte" in range;
  const within = (next: TimeRange) => set({ ...asked, range: next });
  const clear = () => {
    type("");
    set({ ...asked, words: "", range: { last: null } });
  };
  // Read again, it's the same document wherever it stands by now, with what's typed in it. Not among them any more, it stays as it was read.
  const at = opened && read ? (read.hits.includes(opened.hit) ? read.hits.indexOf(opened.hit) : read.hits.findIndex((h) => hitKey(h) === hitKey(opened.hit))) : -1;
  const found = read?.hits[at];
  if (opened && found && found !== opened.hit) open({ hit: found });
  const one = found ?? (opened?.saved ? undefined : opened?.hit);
  const count = read?.hits.length ?? 0;
  const only = !!asked.words.trim() || narrowed || (!("gte" in range) && range.last !== null);
  return (
    <>
      <form
        className="ns-find se-find"
        onSubmit={(e) => {
          e.preventDefault();
          if (typed === asked.words) void again();
          else set({ ...asked, words: typed });
        }}
      >
        <Search />
        <input aria-label="Search the documents" placeholder="Search, as in linen shirt or price:>40" spellCheck={false} value={typed} onChange={(e) => type(e.target.value)} onKeyDown={(e) => e.key === "Escape" && typed && (e.preventDefault(), type(""), asked.words && set({ ...asked, words: "" }))} />
        {time && <Pick plain label="When" value={narrowed ? "some" : (range.last ?? "")} options={narrowed ? [["some", "Some of it"], ...LASTS] : LASTS} onChange={(v) => within({ last: v || null })} />}
        <Columns shown={names} all={[...paths, ...leaves(made.fields).filter((n) => !paths.includes(n))]} pick={pick} own={!!picked} />
        {can.change && (
          <button type="button" className="rp-place" title="Add a document" onClick={() => (open(undefined), make(true))}>
            <Plus />
            <span>Add</span>
          </button>
        )}
      </form>
      {time && read && <Times by={time} of={read.times} range={range} pick={within} />}
      <div className="ns-rowsof" data-asking={(asking && !!read) || undefined}>
        {error && !read ? (
          <Say
            title={asked.words ? "That search didn't work" : `Couldn't read ${h.name}`}
            action={only ? <Button onClick={clear}>Show every document</Button> : <Button disabled={asking} onClick={() => void again()}>{asking ? "Trying…" : "Try again"}</Button>}
          >
            {error}
          </Say>
        ) : !read ? (
          asleep && !asking ? (
            <Asleep>{`The documents of ${h.name} can be read while it's awake.`}</Asleep>
          ) : (
            <Coming columns={leaves(made.fields).length + 1} />
          )
        ) : (
          <Grid
            label={h.name}
            columns={columns}
            rows={rows}
            cut={CELL}
            sort={asked.sort && { column: asked.sort.column, desc: asked.sort.order === "desc" }}
            onSort={(column) => {
              const field = sortField(column, made.fields);
              if (field) order(nextSort(asked.sort, column, field));
            }}
            current={at < 0 ? undefined : at}
            unsaved={(y) => hitKey(read.hits[y]) in typing}
            open={(y) => (make(false), open({ hit: read.hits[y] }))}
            items={(y): GridItem[] => [{ name: "Copy as JSON", icon: Braces, run: () => void copyOrSay(formatJson(read.hits[y].source ?? "null")) }]}
            end={read.more && !asking && !error && !asleep && count < MOST ? () => void more() : undefined}
          >
            {!count && (
              <p className="ns-norows">
                {only ? "Nothing matches" : "No documents yet"}
                {only && <button onClick={clear}>Show every document</button>}
              </p>
            )}
          </Grid>
        )}
        {making && <DocumentEditor title="New document" typed={typing[fresh]} keep={(...to) => keep(fresh, ...to)} close={() => make(false)} save={(id, text) => save(id, text)} />}
        {one && !making && <One key={hitKey(one)} hit={one} typed={typing[hitKey(one)]} keep={(...to) => keep(hitKey(one), ...to)} saved={() => (open((was) => (was && hitKey(was.hit) === hitKey(one) ? { ...was, saved: true } : was)), void again())} close={() => open(undefined)} />}
      </div>
      <footer className="ns-foot">
        <span role="status">{read ? (read.more ? `${formatCount(count)} of ${formatCount(read.total)}` : `${formatCount(count)} ${count === 1 ? "document" : "documents"}`) : error || (asleep && !asking) ? "" : "Reading"}</span>
        <NotSaved here={here} current={making ? fresh : one && hitKey(one)} open={(k) => (make(k === fresh), open(typing[k].hit && { hit: typing[k].hit }))} />
        {read?.more && count >= MOST && <span>Search to find the others</span>}
        {read && error && <span data-bad="" title={error}>{error}</span>}
        <span className="ns-kept">{recorded}</span>
        {can.manage && (
          <button className="rp-place rp-more" title="Write this search in Console" aria-label="Write this search in Console" onClick={() => write(searchText(h.name, asked))}>
            <SquareTerminal />
          </button>
        )}
        <button className="rp-place rp-more" title={asleep ? "Read again. Wakes it" : "Read again"} aria-label="Read again" disabled={asking} onClick={() => void again()}>
          <RefreshCw data-turning={asking || undefined} />
        </button>
      </footer>
    </>
  );

  async function save(id: string, text: string) {
    const r = writeRequest(h.name, id || null, { create: true });
    await esJson(c.id, r.method, r.path, text);
    make(false);
    void again();
  }
}

/** They're on their way. */
const Coming = ({ columns }: { columns: number }) => (
  <div className="ns-coming" aria-busy="true" style={{ gridTemplateColumns: `repeat(${Math.min(8, columns)}, 1fr)` }}>
    {Array.from({ length: Math.min(8, columns) * 9 }, (_, i) => (
      <i key={i} style={{ width: `${34 + ((i * 37) % 48)}%` }} />
    ))}
  </div>
);
