import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronDown, Ellipsis, FileText, History, Link2, Play, Table2 } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { confirmAction } from "@/components/confirm-dialog";
import { useMarkBusy } from "@/components/mark-state";
import { appsApi, type QueryLink, type QueryRun, type SavedQuery, type TemplateTable } from "@/lib/apps-api";
import type { Dialect } from "@/lib/data-complete";
import { useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { noticeFailed, showNotice } from "@/lib/notice";
import { Editor, type EditorHandle } from "../nosql/editor";
import { Clock, oneLine, took } from "../nosql/ran";
import { Grid, type GridRow } from "../grid";
import { PlaceTools } from "../named";
import { Button, Failed, Lost, Say } from "../states";
import type { Desk } from "./desk";
import { askFor, beginWith, calledIn, changes, inARow, keyOf, nextOf, shownRows, takesAll, wordsOf, type Source } from "./stored";
import { GetFile, isUp, OneRow } from "./stored-parts";
import { Earlier, Links, NameIt, Rows, SavedPick } from "./stored-saved";
import { ago, envName, refusalOf } from "./words";

const NONE: never[] = [];
/** The most one answer has on screen. A file has more. */
const MOST = 500;
type Ran = { text: string; columns: { name: string }[]; rows: GridRow[]; cut: "rows" | "bytes" | null; ms: number };

/** What was saved here, and what this person ran before. Their texts can hold a value, so they're kept here and nowhere else. */
function useSaved({ app, rights }: Desk, source: Source) {
  const { id, name } = app;
  const [saved, setSaved] = useState<readonly SavedQuery[]>();
  const [error, fail] = useState<Error>();
  /** Not there for a token, which has no runs of its own. */
  const [ran, setRan] = useState<readonly QueryRun[]>();
  const [links, setLinks] = useState<Readonly<Record<string, readonly QueryLink[]>>>({});
  const readRan = useCallback(() => appsApi.queryHistory(id, name, source).then(setRan, () => setRan(undefined)), [id, name, source]);
  const read = useCallback(
    () =>
      appsApi.savedQueries(id, name, source).then(
        (all) => {
          setSaved(all);
          fail(undefined);
        },
        (e: Error) => fail(e),
      ),
    [id, name, source],
  );
  useEffect(() => void Promise.all([read(), readRan()]), [read, readRan]);
  // How many links each has is asked one by one, a few at a time, for who may stop them.
  const all = saved?.map((q) => q.id).join();
  const manage = rights.manage;
  useEffect(() => {
    if (!manage || !all) return;
    let gone = false;
    const left = all.split(",");
    const next = async () => {
      for (let q = left.shift(); q && !gone; q = left.shift()) {
        const of = q;
        await appsApi.queryLinks(id, name, of).then((l) => !gone && setLinks((was) => ({ ...was, [of]: l })), () => {});
      }
    };
    for (let i = 0; i < 4; i++) void next();
    return () => void (gone = true);
  }, [manage, all, id, name]);
  return { saved, setSaved, error, read, ran, setRan, readRan, links, heard: (q: string, l: readonly QueryLink[]) => setLinks((was) => ({ ...was, [q]: l })) };
}
const live = (links: readonly QueryLink[] | undefined) => links?.filter((l) => !l.stopped_at).length ?? 0;
const linked = (n: number) => `${n} ${n === 1 ? "link" : "links"}`;

type Props = {
  desk: Desk;
  dialect: Dialect;
  source: Source;
  /** What's there to name. Of a linked database it's known once something ran, since asking wakes it. */
  tables?: readonly TemplateTable[];
  /** Reads what's there to name, where `tables` doesn't. */
  ran?: () => void;
  /** What's there to name isn't known, and asking for it wakes something, as `says` tells. */
  wakes?: { says: string; run: () => Promise<unknown> };
  /** Written somewhere else, to go on from. */
  handed?: { text: string } | null;
  /** In a place with a tab: what stands first in its bar. */
  before?: ReactNode;
  /** In a place of its own: what it reads, in the line with the place's name. */
  of?: ReactNode;
};
/** Reads of somebody's own: written, run, kept and shared. Nothing runs because of a link. */
export function StoredQueries({ desk, dialect, source, tables = NONE, ran: didRun, wakes, handed, before, of }: Props) {
  const { app, rights, asked, go } = desk;
  const { id, name } = app;
  const kept = useSaved(desk, source);
  const { saved, setSaved, links } = kept;
  const [text, setText] = useDraft(`query:${app.at}:${source ?? ""}`, () => "");
  const chosen = saved?.find((q) => q.id === asked.query);
  const [said, say] = useState<{ ran?: Ran; wrong?: { text: string; says: string; ms: number } }>({});
  /** The columns each saved one gave, for the text it gave them with. */
  const [gave, give] = useState<Readonly<Record<string, { text: string; columns: readonly string[] }>>>({});
  const [running, setRunning] = useState<number>();
  const [row, openRow] = useState<number>();
  const [picking, choose] = useState(false);
  const [naming, setNaming] = useState<"new" | "name">();
  const [beside, show] = useState<"links" | "before">();
  const editor = useRef<EditorHandle>(null);
  const start = useRef<HTMLDivElement>(null);
  const busy = running !== undefined;
  useMarkBusy(busy);

  const up = !!source || isUp(desk);
  const parts = useMemo(() => wordsOf(dialect, text), [dialect, text]);
  const columns = useRef(new Map<string, readonly string[]>());
  const next = (now: string, at: number, wanted: boolean) => {
    const { offer, needs } = nextOf(dialect, now, at, wanted, tables, (t) => columns.current.get(keyOf(t)));
    for (const t of up ? needs : []) {
      if (columns.current.has(keyOf(t))) continue;
      columns.current.set(keyOf(t), NONE);
      appsApi.templateColumns(id, name, t.name, source ? { source, schema: t.database } : { database: t.database }).then((c) => columns.current.set(keyOf(t), c.columns), () => columns.current.delete(keyOf(t)));
    }
    return offer;
  };

  const focus = (at: number) => requestAnimationFrame(() => editor.current?.focus(at));
  /** Something else in the editor. What was typed there and nowhere kept can be had back. */
  const put = (to: string, q?: SavedQuery) => {
    const was = text;
    const from = chosen;
    if (was.trim() && was !== to && was !== from?.query && !kept.ran?.some((r) => r.query === was)) showNotice({ text: "What you had typed was put aside", action: { label: "Bring it back", run: () => (setText(was), go({ query: from?.id ?? null }, true)) } });
    setText(to);
    say({});
    openRow(undefined);
    show(undefined);
    go({ query: q?.id ?? null });
  };
  // What another place wrote, once.
  const used = useRef<typeof handed>(null);
  useEffect(() => {
    if (!handed || used.current === handed) return;
    used.current = handed;
    put(handed.text);
    focus(handed.text.length);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once for each
  }, [handed]);
  // One the address names is there to read. It runs when somebody says so.
  const shown = useRef<string>(undefined);
  useEffect(() => {
    if (!chosen || shown.current === chosen.id) return;
    shown.current = chosen.id;
    if (!text.trim()) setText(chosen.query);
  }, [chosen, text, setText]);

  const exec = async (what = text, as = chosen, beside?: "links") => {
    if (busy || !what.trim()) return;
    openRow(undefined);
    show(beside);
    const word = changes(dialect, what);
    if (word) return say({ wrong: { text: what, says: `${word} changes what's stored, and queries here only read. It wasn't run.`, ms: 0 } });
    const from = performance.now();
    setRunning(from);
    try {
      const a = await appsApi.templateQuery(id, name, askFor(what, as, source), MOST);
      say({ ran: { text: what, columns: a.columns.map((c) => ({ name: c })), rows: shownRows(a.rows), cut: a.cut, ms: a.took_ms } });
      if (as?.query === what) give((was) => ({ ...was, [as.id]: { text: what, columns: a.columns } }));
      didRun?.();
    } catch (e) {
      say({ wrong: { text: what, says: refusalOf(e), ms: performance.now() - from } });
    }
    setRunning(undefined);
    void kept.readRan();
  };
  /** Opened by a press, so it's read as well, unless that wakes something. */
  const openIt = (q: SavedQuery) => {
    shown.current = q.id;
    put(q.query, q);
    if (up) void exec(q.query, q);
  };

  const changed = !!chosen && text !== chosen.query;
  const replace = (q: SavedQuery) => setSaved((all) => [...(all ?? []).filter((x) => x.id !== q.id), q].sort((a, b) => a.name.localeCompare(b.name)));
  const [saving, setSaving] = useState(false);
  /** How many work now. Asked where it isn't known yet, so nobody changes what one shows without being told. */
  const linksTo = async (q: SavedQuery) => {
    if (!rights.manage) return 0;
    if (links[q.id]) return live(links[q.id]);
    const now = await appsApi.queryLinks(id, name, q.id);
    kept.heard(q.id, now);
    return live(now);
  };
  const save = async () => {
    if (!chosen) return setNaming("new");
    setSaving(true);
    try {
      const n = await linksTo(chosen);
      const sees = said.ran?.text === text && said.ran.columns.length ? inARow(said.ran.columns.map((c) => c.name)) : "what the new text finds";
      if (n && !(await confirmAction(`Save ${chosen.name}? Anyone with ${n === 1 ? "the link" : `one of the ${n} links`} to it sees ${sees} from now on, without signing in.`, { action: "Save it" }))) return setSaving(false);
      replace(await appsApi.changeQuery(id, name, chosen.id, { query: text }));
      if (said.ran?.text === text) give((was) => ({ ...was, [chosen.id]: { text, columns: said.ran!.columns.map((c) => c.name) } }));
    } catch (e) {
      noticeFailed("Couldn't save it", e);
    }
    setSaving(false);
  };
  const nameIt = async (called: string) => {
    if (naming === "name" && chosen) replace(await appsApi.changeQuery(id, name, chosen.id, { name: called }));
    else {
      const q = await appsApi.saveQuery(id, name, called, text, source);
      replace(q);
      shown.current = q.id;
      go({ query: q.id }, true);
    }
    setNaming(undefined);
  };
  const remove = async (q: SavedQuery) => {
    try {
      const n = await linksTo(q);
      if (!(await confirmAction(`Delete ${q.name}?${n ? ` ${n === 1 ? "The link to it stops" : `The ${n} links to it stop`} working.` : rights.manage ? "" : " Links to it stop working."}`, { action: "Delete", danger: true }))) return;
      await appsApi.deleteQuery(id, name, q.id);
      setSaved((all) => all?.filter((x) => x.id !== q.id));
      show(undefined);
      if (q === chosen) go({ query: null }, true);
    } catch (e) {
      noticeFailed("Couldn't delete it", e);
    }
  };
  const clear = async () => {
    const was = kept.ran;
    kept.setRan(NONE);
    await appsApi.clearQueryHistory(id, name, source).catch((e: unknown) => (kept.setRan(was), noticeFailed("Couldn't clear it", e)));
  };

  const { ran, wrong } = said;
  const old = kept.ran ?? NONE;
  const several = tables.length > 0 && calledIn(tables)(tables[0]) !== tables[0].name;
  const which = (!!saved?.length || !!text.trim()) && (
    <Popover open={picking} onOpenChange={choose}>
      <PopoverTrigger className="rp-place ns-branch ns-table sd-which" disabled={!saved?.length}>
        <span>{chosen?.name ?? (text.trim() ? "Not saved" : "Saved queries")}</span>
        {changed && <i title="It was changed since" aria-label="Changed" />}
        {!!saved?.length && <ChevronDown />}
      </PopoverTrigger>
      <PopoverPopup align="start" className="ns-pick ns-pick-table">
        <SavedPick
          all={saved ?? NONE}
          value={chosen}
          pick={(q) => {
            choose(false);
            openIt(q);
          }}
        />
      </PopoverPopup>
    </Popover>
  );
  const tools = (
    <>
      {!up && !!text.trim() && !busy && <span className="ns-does">Running it wakes {envName(name)}</span>}
      {chosen && rights.manage && (
        <button type="button" className="rp-place" aria-label={live(links[chosen.id]) ? linked(live(links[chosen.id])) : "Share"} onClick={() => show(beside === "links" ? undefined : "links")}>
          <Link2 />
          <span>{live(links[chosen.id]) ? linked(live(links[chosen.id])) : "Share"}</span>
        </button>
      )}
      {!!old.length && !!(ran || wrong) && <Before all={old} put={put} />}
      <Popover open={!!naming} onOpenChange={(to) => !to && setNaming(undefined)}>
        {/* A saved one's text is what its links read, so only an admin changes it. */}
        {(!chosen || changed) && (
          <PopoverTrigger
            className="rp-place"
            disabled={!text.trim() || saving}
            onClick={(e) => {
              if (!chosen || !rights.manage) return setNaming("new");
              e.preventDefault();
              void save();
            }}
          >
            {saving ? "Saving" : chosen && !rights.manage ? "Save as new" : "Save"}
          </PopoverTrigger>
        )}
        {chosen && (
          <Menu>
            <MenuTrigger className="rp-place rp-more" aria-label={`More for ${chosen.name}`}>
              <Ellipsis />
            </MenuTrigger>
            <MenuPopup align="end">
              <MenuItem onClick={() => setNaming("name")}>Rename</MenuItem>
              <MenuItem onClick={() => setNaming("new")}>Save as a new one</MenuItem>
              {chosen.version > 1 && <MenuItem onClick={() => show("before")}>What it said before</MenuItem>}
              <MenuItem onClick={() => (put(""), focus(0))}>Write a new one</MenuItem>
              <MenuSeparator />
              <MenuItem variant="destructive" onClick={() => void remove(chosen)}>
                Delete
              </MenuItem>
            </MenuPopup>
          </Menu>
        )}
        <PopoverPopup align="end" className="sd-naming">
          <NameIt key={naming} was={naming === "name" ? chosen?.name : ""} verb={naming === "name" ? "Rename" : "Save"} save={nameIt} />
        </PopoverPopup>
      </Popover>
      <Button className="ns-run" data-main="" disabled={busy || !text.trim()} onClick={() => void exec()}>
        <Play />
        {busy ? (
          <>
            Running <Clock from={running} />
          </>
        ) : (
          <>
            Run <kbd>⌘↵</kbd>
          </>
        )}
      </Button>
    </>
  );
  return (
    <>
      {of ? (
        <PlaceTools of={<div className="sd-of">{of}</div>}>
          <div className="sd-tools">
            {which}
            {tools}
          </div>
        </PlaceTools>
      ) : (
        <div className="ns-bar">
          {before}
          {which}
          <div className="ns-end">{tools}</div>
        </div>
      )}
      {asked.query && saved && !chosen && <Lost clear={() => go({ query: null }, true)}>That query isn&apos;t here any more.</Lost>}
      <Editor
        ref={editor}
        label={dialect === "mongodb" ? "A query, as JSON" : "SQL"}
        value={text}
        change={setText}
        run={() => void exec()}
        select={() => {}}
        lost={null}
        parts={parts}
        next={next}
        indents={dialect === "mongodb"}
        hint={dialect === "mongodb" ? `{"find": "${tables[0]?.name ?? "events"}", "sort": {"_id": -1}, "limit": 100}` : `${dialect === "mysql" ? "SELECT * FROM" : "select * from"} ${tables.find((t) => t.kind === "table")?.name ?? "orders"} ${dialect === "mysql" ? "LIMIT" : "limit"} 100;`}
      />
      <div className="sd-under">
        <div className="ns-answer" data-asking={busy || undefined}>
          {wrong ? (
            <div className="ns-wrong" role="alert">
              <p>{wrong.says}</p>
            </div>
          ) : ran ? (
            <div className="ns-rowsof">
              <Grid key={ran.text} label="Answer" columns={ran.columns} rows={ran.rows} cut={200} current={row} open={openRow}>
                {!ran.rows.length && <p className="ns-norows">It found nothing</p>}
              </Grid>
              {row !== undefined && ran.rows[row] && !beside && <OneRow title={`Row ${row + 1}`} columns={ran.columns} row={ran.rows[row]} close={() => openRow(undefined)} />}
            </div>
          ) : kept.error && !saved ? (
            <Failed what="the saved queries" error={kept.error} again={kept.read} />
          ) : (
            <div ref={start} className="ns-start sd-start">
              {!!saved?.length && (
                <Rows title="Saved">
                  {saved.map((q) => (
                    <button type="button" key={q.id} title={q.query} aria-current={q === chosen || undefined} onClick={() => openIt(q)}>
                      <FileText />
                      <strong>{q.name}</strong>
                      <span>{oneLine(q.query)}</span>
                      <small>{live(links[q.id]) > 0 && linked(live(links[q.id]))}</small>
                    </button>
                  ))}
                </Rows>
              )}
              {old.length > 0 ? (
                <Rows title="You ran before" end={<button type="button" onClick={() => void clear()}>Clear</button>}>
                  {old.slice(0, saved?.length ? 8 : 14).map((r) => (
                    <button type="button" key={r.id} title={r.query} onClick={() => (put(r.query), focus(r.query.length))}>
                      <History />
                      <span>{oneLine(r.query)}</span>
                      <small data-bad={r.failed || undefined}>{r.failed ? "Failed" : ago(r.at)}</small>
                    </button>
                  ))}
                </Rows>
              ) : (
                saved &&
                !saved.length &&
                (tables.length > 0 ? (
                  <Rows title="Start with">
                    {tables.slice(0, 6).map((t) => {
                      const q = beginWith(dialect, t, several);
                      return (
                        <button type="button" key={keyOf(t)} onClick={() => (put(q), focus(q.length))}>
                          <Table2 />
                          <span>{q}</span>
                        </button>
                      );
                    })}
                  </Rows>
                ) : (
                  wakes && <Wakes {...wakes} shown={() => requestAnimationFrame(() => start.current?.querySelector("button")?.focus())} />
                ))
              )}
            </div>
          )}
        </div>
        {chosen && beside === "links" && <Links desk={desk} query={chosen} links={links[chosen.id]} heard={(l) => kept.heard(chosen.id, l)} close={() => show(undefined)} gives={gave[chosen.id]?.text === chosen.query ? gave[chosen.id].columns : undefined} all={takesAll(dialect, chosen.query)} run={<Button data-main="" disabled={busy} onClick={() => void exec(chosen.query, chosen, "links")}>{busy ? "Running" : up ? "Run it" : "Wake it and run it"}</Button>} />}
        {chosen && beside === "before" && (
          <Earlier
            desk={desk}
            query={chosen}
            close={() => show(undefined)}
            use={(to) => {
              setText(to);
              focus(to.length);
            }}
          />
        )}
      </div>
      {ran && !wrong && (
        <footer className="ns-foot">
          <span role="status">
            {ran.cut ? "The first " : ""}
            {`${formatCount(ran.rows.length)} ${ran.rows.length === 1 ? "row" : "rows"}`}
          </span>
          {ran.cut && <span>{ran.cut === "rows" ? "A file has more of them" : "That's as much as fits on screen"}</span>}
          <span className="ns-took">{took(ran.ms)}</span>
          <span className="ns-kept" />
          {!!ran.rows.length && <GetFile desk={desk} name={chosen && ran.text === chosen.query ? chosen.name : "answer"} ask={() => askFor(ran.text, chosen, source)} />}
        </footer>
      )}
    </>
  );
}

/** Its tables, once somebody says that it may wake for them. */
function Wakes({ says, run, shown }: NonNullable<Props["wakes"]> & { shown: () => void }) {
  const [asking, ask] = useState(false);
  const show = async () => {
    if (asking) return;
    ask(true);
    await run().then(shown, (e: unknown) => noticeFailed("Couldn't show its tables", e));
    ask(false);
  };
  return (
    <Say title="Write a query, or start from a table" action={<Button aria-disabled={asking || undefined} onClick={() => void show()}><Table2 />{asking ? "One moment…" : "Show tables"}</Button>}>
      {says}
    </Say>
  );
}

/** What this person ran before, once an answer is where the list was. */
function Before({ all, put }: { all: readonly QueryRun[]; put: (text: string) => void }) {
  const [open, show] = useState(false);
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place" aria-label="You ran before" title="You ran before">
        <History />
      </PopoverTrigger>
      <PopoverPopup align="end" className="ns-pick ns-before">
        <div>
          <div role="list" aria-label="You ran before">
            {all.map((r) => (
              <button
                type="button"
                key={r.id}
                title={r.query}
                onClick={() => {
                  show(false);
                  put(r.query);
                }}
              >
                <span>{oneLine(r.query)}</span>
              </button>
            ))}
          </div>
        </div>
      </PopoverPopup>
    </Popover>
  );
}
