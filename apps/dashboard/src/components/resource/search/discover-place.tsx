import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ArrowDown, ArrowUp, Braces, Check, ChevronDown, Columns3, Download, Ellipsis, Globe, Link2, ListTree, Pause, Play, RefreshCw, Search as Find, SquareTerminal, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { startExport, stopExport, useExportJob } from "@/components/search/discover-export";
import { useLiveTail } from "@/components/search/discover-live";
import { useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { copyOrSay, showNotice } from "@/lib/notice";
import { ApiError } from "@/lib/roll-api";
import { esJson, type SavedSearch } from "@/lib/search-api";
import { addFilter, dateFields, fromSpec, initialState, keepZone, localTime, MODES, piped, pipedTable, requestText, shownZone, stateToHash, viewerZone, viewFields, viewRequest, viewSearch, withFilter, type DiscoverMode, type DiscoverState, type ViewField } from "@/lib/search-discover";
import { cellText, formatJson, nextSort, sortField, timeBuckets, timeFieldOf, toggleColumn, type TimeBucket, type TimeRange } from "@/lib/search-docs";
import { hitKey, liveProblem } from "@/lib/search-tail";
import { keyTaken } from "@/lib/opened";
import { useNarrow } from "@/lib/use-narrow";
import { asksFor, openHref, usePageAddress } from "../address";
import { Grid, type GridColumn, type GridItem, type GridRow } from "../grid";
import { PlaceTools } from "../named";
import { looksLikeAKey } from "../service/log-model";
import { WholeRow } from "../nosql/table-rows";
import { Button, Heard, Say } from "../states";
import { Asleep } from "./asleep";
import { BranchMenu } from "./branch-menu";
import { useCame } from "./came";
import { useIndexes, useRecorded, useSearch, why } from "./data";
import { askedOf, cellsOf, findable, inZone, isMoment, markOf, messageOf, narrowed, rangeWords, saidOf, searchHits, timeOfHit, usualColumns, type Found } from "./discover";
import { useAround, type Side } from "./discover-around";
import { keepColumns, keptColumns } from "./discover-kept";
import { FieldList, OneField, type Narrow } from "./discover-fields";
import { When } from "./discover-when";
import { One } from "./document-one";
import { cellType, read as readable } from "./documents";
import { IndexList } from "./index-list";
import { gathered, inOrder } from "./indexes";
import { Saved } from "./saved";
import { Several, Which } from "./which";
import { Times } from "./times";
import { NotSaved, useUnsavedDocuments } from "./unsaved";
import type { Hit } from "./documents-view";
// Before service.css, which changes some of it.
import "../values.css";
import "../service/service.css";
import "../nosql/tables.css";
import "./indexes.css";
import "./discover.css";

/** More than these are found by searching, not by going on. */
const MOST = 2000;
const CELL = 240;
/** As in discover.css: no room for the fields beside the documents. */
const FIELDS_ALONE = "(max-width: 860px)";
const SAYS: Record<DiscoverMode, string> = {
  kql: "Search, as in status >= 500 and host: web-*",
  dql: "Search, as in status >= 500 and host: web-*",
  esql: "What to do with them, as in WHERE status >= 500 | STATS count = COUNT(*) BY host",
  ppl: "What to do with them, as in where status >= 500 | stats count() by host",
};
/** `rest`: it gets the room the others leave. `mark`: which of its values get a dot. */
type Column = GridColumn & { rest?: boolean; mark?: (value: string) => "warn" | "bad" | undefined };
type Read = { /** What was asked for. */ of: string; took: number } & ({ hits: Found[]; total: number; more: boolean; times: TimeBucket[]; table?: undefined } | { table: ReturnType<typeof pipedTable> });

/** Documents over time, across as many indexes as a pattern names: logs, orders, events. */
export function Discover() {
  const { cluster: c } = useSearch();
  const { asked } = usePageAddress();
  const came = useCame(c, !asked.branch || asksFor(asked)(c) || (asked.branch === "main" && !c.parent_id));
  return came ? <Here key={c.id} /> : <div className="ns-place se-discover" aria-busy />;
}

function Here() {
  const recorded = useRecorded();
  const { cluster: c, can, write, again: heard } = useSearch();
  const awake = c.status.state === "loaded";
  const flavor = c.flavor === "opensearch" ? "opensearch" : "elasticsearch";
  // ES|QL and PPL go through a request only admins may send.
  const modes = MODES[flavor].filter((m) => !piped(m.value) || can.manage);
  const every = MODES[flavor].map((m) => m.value);
  const [state, setState] = useDraft<DiscoverState>("discover:" + c.id, () => initialState(flavor));
  const [opened, keep] = useDraft<SavedSearch | undefined>("discover-saved:" + c.id, () => undefined);
  /** Somebody asked for documents since the place was opened. Coming back shows what was looked for, and reads nothing. */
  const [on, begin] = useState(false);
  const [typed, type] = useState(state.query);
  const [live, follow] = useDraft("discover-live:" + c.id, () => false);
  const [zone, setZone] = useState(shownZone);
  const [one, open] = useState<{ hit: string; /** As it was read, for when no search finds it any more. Not once it's saved. */ was?: Hit } | { field: string } | { row: number }>();
  const { all: typing, keep: keepTyped, here } = useUnsavedDocuments(c.id, state.view);
  const [listed, list] = useState(false);
  const change = useCallback((to: Partial<DiscoverState>) => (open(undefined), begin(true), setState((s) => ({ ...s, ...to }))), [setState]);
  const table = piped(state.mode);

  // The fields first: they say which one is the time.
  const [fields, setFields] = useState<{ of: string; all?: ViewField[]; wrong?: string; refused?: boolean }>();
  const [tries, retry] = useState(0);
  useEffect(() => {
    if (!on || !awake || !state.view) return;
    let here = true;
    esJson(c.id, "GET", `${viewSearch(state.view, {}).path.replace(/_search$/, "_field_caps")}?fields=*&ignore_unavailable=true&allow_no_indices=true`).then(
      (caps) => {
        if (!here) return;
        const all = viewFields(caps);
        setFields({ of: state.view, all });
        setState((s) => (s.view === state.view && s.timeField === undefined ? { ...s, timeField: timeFieldOf(all) } : s));
      },
      (e) => here && setFields({ of: state.view, wrong: why(e), refused: e instanceof ApiError && e.status === 403 }),
    );
    return () => {
      here = false;
    };
  }, [c.id, on, awake, state.view, tries, setState]);
  const known = fields?.of === state.view ? fields : undefined;
  const all = useMemo(() => known?.all ?? [], [known]);
  const time = state.timeField ?? null;
  // Only admins may list the fields. Everybody else reads all the same, once a link or a saved search says which one is the time.
  const ready = on && (!!known?.refused || !!all.length) && state.timeField !== undefined && (!table || can.manage);
  const following = live && ready && !liveProblem(state);

  // What was asked before stays, dimmed, until the next is here.
  const asked = askedOf(state);
  const [read, set] = useState<Read>();
  const [failed, fail] = useState<{ of: string; why: string }>();
  const [asking, ask] = useState(false);
  const turn = useRef(0);
  const latest = useRef(state);
  latest.current = state;
  const get = useCallback(
    async (after?: Read & { hits: Found[] }) => {
      const mine = ++turn.current;
      const s = latest.current;
      const of = askedOf(s);
      ask(true);
      fail(undefined);
      try {
        const request = viewRequest(s, Date.now(), after?.hits.length ?? 0, zone);
        let next: Read;
        if (piped(s.mode)) next = { of, took: 0, table: pipedTable(await esJson(c.id, request.method, request.path, request.body)) };
        else {
          // With its number, a change says which one it's of: somebody else's in between isn't written over.
          const r = await searchHits(c.id, s.view, { ...(request.body as Record<string, unknown>), seq_no_primary_term: true });
          const hits = [...(after?.hits ?? []), ...r.hits];
          const total = r.total?.value ?? hits.length;
          next = { of, took: r.took, hits, total, more: r.hits.length > 0 && hits.length < total, times: after ? (after as { times: TimeBucket[] }).times : timeBuckets(r.value) };
        }
        if (mine !== turn.current) return;
        set(next);
        if (!after) void heard();
      } catch (e) {
        if (mine === turn.current) fail({ of, why: why(e) });
      } finally {
        if (mine === turn.current) ask(false);
      }
    },
    [c.id, zone, heard],
  );
  const run = useRef(get);
  run.current = get;
  useEffect(() => {
    if (ready && !following) void run.current();
    return () => void turn.current++;
  }, [ready, following, asked, zone]);

  const nanos = all.some((f) => f.name === time && f.types.includes("date_nanos"));
  const search = useCallback((body: Record<string, unknown> | string) => searchHits(c.id, state.view, body).then((r) => r.hits), [c.id, state.view]);
  const count = useCallback((body: Record<string, unknown>) => searchHits(c.id, state.view, body).then((r) => r.total?.value ?? 0), [c.id, state.view]);
  const tail = useLiveTail<Found>({ on: following, state, tf: time, nanos, search, count });
  const { hold } = tail;
  /** What scrolls in the list, once somebody scrolled it. */
  const scrolls = useRef<HTMLElement | null>(null);
  const newest = () => {
    scrolls.current?.scrollTo({ top: 0 });
    tail.showHeld();
  };
  const { around, look, more: further, close: leave, busy: looking, wrong: lost } = useAround(c.id, state.view, time, state.filters, nanos);
  useEffect(() => hold("open", !!one || !!around), [hold, one, around]);
  // Where the fields stand in the documents' place, Escape closes them and not the page.
  useEffect(() => {
    if (!listed || one) return;
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || keyTaken(e) || !window.matchMedia(FIELDS_ALONE).matches) return;
      e.preventDefault();
      list(false);
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [listed, one]);

  const wrong = failed?.of === asked && !following ? failed.why : "";
  const now = wrong && read?.of !== asked ? undefined : read;
  const hits = useMemo(() => (around ? [...[...around.newer].reverse(), around.anchor, ...around.older] : following ? tail.rows : (now && !now.table && now.hits) || []), [around, following, tail.rows, now]);
  const answered = !following && !around ? now?.table : undefined;
  const cells = useMemo(() => hits.map(cellsOf), [hits]);
  const phone = useNarrow();
  const names = usualColumns(cells, time, state.columns, phone);
  const choose = (columns: string[]) => (keepColumns(c.id, state.view, columns), setState((s) => ({ ...s, columns })));
  const shape = names.join("\n");
  const columns = useMemo((): Column[] => {
    if (answered) return answered.columns.map((name, i) => ({ name, type: isMoment(answered.types[i]) ? "timestamp" : cellType(answered.types[i]), mark: markOf(name) }));
    const types = new Map(all.map((f) => [f.name, f.type]));
    const said = shape.split("\n").filter(Boolean);
    const message = time ? messageOf(said) : undefined;
    return [time ? { name: time, type: "timestamp" } : { name: "_id", type: "text", unsorted: "It can't be put in order by its id" }, ...said.map((name) => ({ name, rest: name === message, mark: markOf(name), type: isMoment(types.get(name)) ? "timestamp" : cellType(types.get(name)), unsorted: sortField(name, all) ? undefined : "It can't be put in order by this" }))];
  }, [answered, all, time, shape]);
  const rows = useMemo(
    (): GridRow[] =>
      answered
        ? answered.rows.map((r) => r.map((v, x) => (v === null || v === undefined ? null : isMoment(answered.types[x]) && typeof v === "string" ? inZone(v, zone) : readable(cellText(v, Infinity)))))
        : hits.map((h, y) => columns.map((col, x) => (x ? valueOf(cells[y].get(col.name), col.type === "timestamp" ? zone : undefined) : time ? timeOfHit(h, time, cells[y], zone) : h._id))),
    [answered, hits, cells, columns, time, zone],
  );
  const at = !one || "field" in one ? undefined : "row" in one ? one.row : hits.findIndex((h) => hitKey(h) === one.hit);
  const found = at !== undefined && at >= 0 && !answered ? hits[at] : undefined;
  const hit = found ?? (one && "hit" in one ? one.was : undefined);

  const narrow: Narrow = (field, value, not) => {
    if (!table) return change({ filters: addFilter(state.filters, { field, value, negate: not }) });
    const query = withFilter(state.mode, state.query, field, value, not);
    type(query);
    change({ query });
  };
  const within = (range: TimeRange) => ("gte" in range && follow(false), leave(), change({ range }));
  const visit = (view: string) => {
    follow(false);
    if (view === state.view) return change({});
    keep(undefined);
    change({ view, timeField: undefined, columns: keptColumns(c.id, view), sort: null });
  };
  const everything = () => (type(""), change({ query: "", filters: [], range: { last: null } }));
  // In the hash, which a browser sends to nobody. The page it opens takes it out of the address.
  const link = () => window.location.origin + openHref(`search:${c.id}`, { place: "discover" }) + stateToHash(state, opened?.id, live);
  const private_ = [state.query, ...state.filters.map((f) => String(f.value))].some(looksLikeAKey);
  const clear = () => (type(""), state.query && change({ query: "" }));
  const runs = tail.status === "live" || tail.status === "starting" || tail.status === "hidden";
  const job = useExportJob();
  const saving = job?.cluster.id === c.id ? job : undefined;
  const dates = dateFields(all);
  const save = (format: "csv" | "ndjson") => void startExport({ ...state, columns: names }, { id: c.id, name: c.name }, format, (body) => searchHits(c.id, state.view, body));
  const shown = !!hits.length || !!answered;
  const count_ = hits.length;

  return (
    <div className="ns-place se-discover">
      <PlaceTools
        of={
          <>
            <BranchMenu />
            {state.view && awake && <Which view={state.view} visit={visit} />}
          </>
        }
      >
        {state.view && (
          <Saved
            state={state}
            opened={opened}
            keep={keep}
            open={(s) => {
              const next = fromSpec(s.search, every);
              keep(s);
              type(next.query);
              follow(false);
              change(next);
            }}
          />
        )}
      </PlaceTools>
      {!state.view ? (
        awake ? <Begin visit={visit} saved={<Saved state={state} opened={opened} keep={keep} open={(s) => (keep(s), type(s.search.query), change(fromSpec(s.search, every)))} />} /> : <Asleep>Its documents can be read while it&apos;s awake.</Asleep>
      ) : (
        <>
          <div className="ap-tools se-looking">
            <form
              role="search"
              onSubmit={(e) => {
                e.preventDefault();
                leave();
                if (typed === state.query && on) void (following ? undefined : get());
                else change({ query: typed });
              }}
            >
              <Find />
              <input
                aria-label="Search the documents"
                placeholder={SAYS[state.mode]}
                autoComplete="off"
                spellCheck={false}
                enterKeyHint="search"
                data-code={table || undefined}
                value={typed}
                onChange={(e) => type(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key !== "Escape" || !typed) return;
                  e.preventDefault();
                  e.stopPropagation();
                  clear();
                }}
              />
              {typed && (
                <button type="button" aria-label="Clear" onClick={clear}>
                  <X />
                </button>
              )}
            </form>
            {modes.length > 1 && <Choose label="Written in" value={state.mode} options={modes.map((m) => [m.value, m.label] as const)} pick={(mode) => (type(""), leave(), follow(false), change({ mode, query: "", filters: [], sort: null }))} />}
            {dates.length > 1 && <Choose label="By which time" value={time ?? ""} options={[...dates.map((d) => [d, d] as const), ["", "Not by time"] as const]} pick={(v) => change({ timeField: v || null, sort: null })} />}
            {time && <When range={state.range} zone={zone} pick={within} />}
            {time && !table && !("gte" in state.range) && (
              <button type="button" className="ap-pick" data-on={following || undefined} title={!following ? "Show new documents as they arrive. Keeps it awake" : runs ? "Pause" : "Go on"} onClick={() => (!following ? (leave(), begin(true), follow(true)) : runs ? tail.pause() : tail.resume())}>
                {following && runs ? <Pause /> : <Play />}
                {following && !runs ? "Paused" : "Live"}
              </button>
            )}
            <Menu>
              <MenuTrigger className="ap-pick" aria-label="More">
                <Ellipsis />
              </MenuTrigger>
              <MenuPopup align="end" className="w-60">
                {can.manage && (
                  <MenuItem onClick={() => write(requestText(viewRequest(state, Date.now(), 0, zone)))}>
                    <SquareTerminal />
                    Write this search in Console
                  </MenuItem>
                )}
                <MenuItem disabled={private_} onClick={() => void copyOrSay(link()).then((did) => did && showNotice({ text: "Copied. It holds what you search for, and opens it for whoever may read this cluster." }))}>
                  <Link2 />
                  {private_ ? "No link: it looks like a key" : "Copy a link to this search"}
                </MenuItem>
                {!table && (
                  <>
                    <MenuSeparator />
                    <MenuItem disabled={!ready || job?.state === "running"} onClick={() => save("csv")}>
                      <Download />
                      Save all of these as CSV
                    </MenuItem>
                    <MenuItem disabled={!ready || job?.state === "running"} onClick={() => save("ndjson")}>
                      <Download />
                      Save all of these as JSON
                    </MenuItem>
                  </>
                )}
                {!table && state.columns.length > 0 && (
                  <>
                    <MenuSeparator />
                    <MenuItem onClick={() => choose([])}>
                      <Columns3 />
                      Show the usual columns
                    </MenuItem>
                  </>
                )}
                {viewerZone() !== "UTC" && (
                  <>
                    <MenuSeparator />
                    <MenuItem onClick={() => (keepZone(zone !== "UTC"), setZone(shownZone()))}>
                      <Globe />
                      {zone === "UTC" ? `Show times in ${viewerZone().split("/").at(-1)!.replace(/_/g, " ")}` : "Show times in UTC"}
                    </MenuItem>
                  </>
                )}
              </MenuPopup>
            </Menu>
          </div>
          {!!state.filters.length && (
            <div className="se-pills" role="group" aria-label="Filters">
              {state.filters.map((f, i) => {
                const [field, is, value] = saidOf(f);
                return (
                  <span key={`${f.field} ${typeof f.value} ${f.value}`}>
                    <button title={f.negate ? "Only these instead" : "All but these instead"} onClick={() => change({ filters: state.filters.map((x, j) => (j === i ? { ...x, negate: !x.negate } : x)) })}>
                      {field} {is} <b>{value}</b>
                    </button>
                    <button aria-label={`Take away: ${field} ${is} ${value}`} title="Take it away" onClick={() => change({ filters: state.filters.filter((_, j) => j !== i) })}>
                      <X />
                    </button>
                  </span>
                );
              })}
            </div>
          )}
          {around ? (
            <div className="se-strip">
              <span>
                What came around <b>{around.anchor._id}</b>
                {state.filters.length ? ", with your filters but not your search" : ", whatever you searched for"}
              </span>
              <Further way="newer" done={around.done.includes("newer")} busy={looking} more={further} />
              <button className="rp-place" onClick={() => (open(undefined), leave())}>
                Back to the search
              </button>
            </div>
          ) : following ? (
            <Following tail={tail} zone={zone} within={within} stop={() => follow(false)} />
          ) : (
            time && on && <Times by={time} of={now && !now.table && !table ? now.times : []} range={state.range} pick={within} zone={zone} />
          )}
          {lost && !around && (
            <div className="se-strip" role="alert">
              <span data-bad="">{`Couldn't look around it: ${lost}`}</span>
              <button className="rp-place" onClick={leave}>
                Close
              </button>
            </div>
          )}
          <div className="ns-rowsof" data-asking={(asking && !!now && !following) || undefined} data-listed={listed || undefined}>
            {!on ? (
              awake ? (
                <Say title={`Look through ${state.view}`} action={<Button data-main onClick={() => change({})}>Show the documents</Button>}>
                  {`${opened ? `${opened.name}. ` : ""}${[live && "Live", state.query.trim() && "with this search", state.filters.length && (state.filters.length === 1 ? "with this filter" : "with these filters"), time !== null && rangeWords(state.range)].filter(Boolean).join(", ").replace(/^./, (l) => l.toUpperCase()) || "All of them"}.`}
                </Say>
              ) : (
                <Asleep>Its documents can be read while it&apos;s awake.</Asleep>
              )
            ) : table && !can.manage ? (
              <Say title={`This search is in ${state.mode === "ppl" ? "PPL" : "ES|QL"}`} action={<Button onClick={() => (type(""), change({ mode: modes[0].value, query: "" }))}>Show the documents</Button>}>
                Only an admin can run that here. You can look through the documents without it.
              </Say>
            ) : known?.refused && !ready ? (
              <Say title="Open a saved search instead" action={<Button onClick={() => visit("")}>Choose another</Button>}>
                {`Only an admin can start with an index. A saved search or a service's logs also open ${state.view} for you, because they say which field is the time.`}
              </Say>
            ) : !ready && (known?.wrong || (known && !all.length)) ? (
              <Say title={known.wrong ? `Couldn't read ${state.view}` : `Nothing is called ${state.view}`} action={<Button onClick={() => (known.wrong ? retry(tries + 1) : visit(""))}>{known.wrong ? "Try again" : "Choose another"}</Button>}>
                {known.wrong ?? "Or it's there and has no fields yet. Fields come with its first document."}
              </Say>
            ) : !awake && !shown && !asking ? (
              <Asleep>Its documents can be read while it&apos;s awake.</Asleep>
            ) : wrong && !now ? (
              <Say title={state.query ? "That search didn't work" : `Couldn't read ${state.view}`} action={<Button disabled={asking} onClick={() => (state.query || state.filters.length ? everything() : void get())}>{state.query || state.filters.length ? "Show every document" : "Try again"}</Button>}>
                {wrong}
              </Say>
            ) : (
              <>
                {!!all.length && <FieldList fields={all} shown={answered ? [] : names} current={one && "field" in one ? one.field : undefined} open={(field) => open(one && "field" in one && one.field === field ? undefined : { field })} toggle={(n) => choose(toggleColumn(names, n))} />}
                {now || following || around ? (
                  <div className="se-grid" onScrollCapture={(e) => {
                      scrolls.current = e.target as HTMLElement;
                      if (following) hold("scroll", scrolls.current.scrollTop > 60);
                    }}
                  >
                    <Grid
                      label={state.view}
                      columns={columns}
                      rows={rows}
                      cut={CELL}
                      sort={answered || around ? null : state.sort ? { column: state.sort.column, desc: state.sort.order === "desc" } : time ? { column: time, desc: true } : null}
                      onSort={
                        answered || around || following
                          ? undefined
                          : (column) => {
                              const field = sortField(column, all);
                              if (field) change({ sort: column === time ? (state.sort?.column === time ? null : { column, field, order: "asc" }) : nextSort(state.sort, column, field) });
                            }
                      }
                      current={at !== undefined && at >= 0 ? at : around && !one ? around.newer.length : undefined}
                      open={(y) => open(answered ? { row: y } : { hit: hitKey(hits[y]), was: hits[y] })}
                      unsaved={answered ? undefined : (y) => hitKey(hits[y]) in typing}
                      items={(y, x): GridItem[] => (answered ? [] : itemsOf(y, x))}
                      end={!following && !around && !answered && now && !now.table && now.more && !asking && !wrong && awake && count_ < MOST ? () => void get(now) : undefined}
                    >
                      {!rows.length && (
                        <p className="ns-norows">
                          {following ? (tail.status === "starting" ? "Looking for the newest" : "Nothing yet. New documents show up here as they arrive.") : `Nothing matches${rangeWords(state.range) && ` ${rangeWords(state.range)}`}`}
                          {!following && narrowed(state) && (state.query.trim() || state.filters.length ? <button onClick={everything}>Show every document</button> : <button onClick={() => within({ last: null })}>Look at all time</button>)}
                        </p>
                      )}
                      {around && <div className="ns-norows">{lost ? <span data-bad="">{lost}</span> : <Further way="older" done={around.done.includes("older")} busy={looking} more={further} />}</div>}
                    </Grid>
                    {following && tail.held > 0 && (
                      <button type="button" className="ap-new" onClick={newest}>
                        <ArrowUp />
                        {tail.held === 1 ? "1 new document" : `${formatCount(tail.held)} new documents`}
                      </button>
                    )}
                  </div>
                ) : (
                  <div className="ns-coming" aria-busy="true" style={{ gridTemplateColumns: "repeat(5, 1fr)" }}>
                    {Array.from({ length: 45 }, (_, i) => (
                      <i key={i} style={{ width: `${34 + ((i * 37) % 48)}%` }} />
                    ))}
                  </div>
                )}
                {one && "field" in one && all.length > 0 ? (
                  <OneField cluster={c.id} state={state} fields={all} name={one.field} zone={zone} narrow={narrow} within={within} shown={names.includes(one.field)} toggle={() => choose(toggleColumn(names, one.field))} close={() => open(undefined)} />
                ) : (
                  answered && at !== undefined && rows[at] && <WholeRow title={`Row ${at + 1}`} columns={columns.map((col) => ({ name: col.name, type: "" }))} row={rows[at]} close={() => open(undefined)} />
                )}
              </>
            )}
            {hit && (
              <One
                key={hitKey(hit)}
                hit={hit}
                typed={typing[hitKey(hit)]}
                keep={(...to) => keepTyped(hitKey(hit), ...to)}
                saved={() => {
                  open((was) => (was && "hit" in was && was.hit === hitKey(hit) ? { hit: was.hit } : was));
                  if (ready && !following) void get();
                }}
                close={() => open(undefined)}
                around={time && !around && found ? () => (open(undefined), void look(found)) : undefined}
                narrow={(name, value) => {
                  const field = findable(all, name, value);
                  return field ? (not) => (leave(), narrow(field, value, not)) : undefined;
                }}
              />
            )}
          </div>
          <footer className="ns-foot">
            {!!all.length && (
              <button className="rp-place se-listed" aria-pressed={listed} onClick={() => list(!listed)}>
                <ListTree />
                Fields
              </button>
            )}
            <span role="status">{around ? "" : following ? (rows.length ? `The newest ${formatCount(rows.length)}` : "") : asking && !now ? "Reading" : answered ? `${formatCount(answered.rows.length)} ${answered.rows.length === 1 ? "row" : "rows"}` : now && !now.table ? (now.more ? `${formatCount(count_)} of ${formatCount(now.total)}` : `${formatCount(count_)} ${count_ === 1 ? "document" : "documents"}`) : ""}</span>
            <NotSaved here={here.filter((k) => typing[k].hit)} current={hit && hitKey(hit)} open={(hit) => open({ hit, was: typing[hit].hit })} />
            {!following && !around && !answered && count_ >= MOST && now && !now.table && now.more && <span>Search to find the others</span>}
            {wrong && now && (
              <span data-bad="" title={wrong}>
                {wrong}
              </span>
            )}
            {saving && <Saving job={saving} />}
            <span className="ns-kept">{on ? recorded : ""}</span>
            {on && !following && !around && (
              <button className="rp-place rp-more" title={awake ? "Read again" : "Read again. Wakes it"} aria-label="Read again" disabled={asking} onClick={() => void get()}>
                <RefreshCw data-turning={asking || undefined} />
              </button>
            )}
          </footer>
        </>
      )}
    </div>
  );

  function itemsOf(y: number, x: number): GridItem[] {
    const col = columns[x];
    const value = cells[y]?.get(col.name);
    const field = value === undefined ? undefined : findable(all, col.name, value);
    const said = col.name.length > 18 ? "this" : col.name;
    return [
      ...(field && col.name !== time ? [{ name: `Only where ${said} is this`, icon: ArrowDown, run: () => (leave(), narrow(field, value!, false)) }, { name: `Not where ${said} is this`, icon: X, run: () => (leave(), narrow(field, value!, true)) }] : []),
      ...(time && !around ? [{ name: "What came around it", icon: ListTree, run: () => (open(undefined), void look(hits[y])) }] : []),
      { name: "Copy as JSON", icon: Braces, run: () => void copyOrSay(formatJson(hits[y].source ?? "null")) },
    ];
  }
}

const valueOf = (v: string | undefined, zone?: string) => (v === undefined || v === "null" ? null : zone ? inZone(readable(v), zone) : readable(v));

function Further({ way, done, busy, more }: { way: Side; done: boolean; busy: boolean; more: (way: Side) => void }) {
  const Icon = way === "newer" ? ArrowUp : ArrowDown;
  return done ? (
    <span>{way === "newer" ? "Nothing newer" : "Nothing older"}</span>
  ) : (
    <button className="rp-place" disabled={busy} onClick={() => more(way)}>
      <Icon />
      {way === "newer" ? "5 newer" : "5 older"}
    </button>
  );
}

/** What keeps new ones from coming, what's missing between them, and the way back. */
function Following({ tail: t, zone, within, stop }: { tail: ReturnType<typeof useLiveTail<Found>>; zone: string; within: (r: TimeRange) => void; stop: () => void }) {
  const gap = t.gaps[0];
  const says = t.error
    ? `${t.error}. Trying again in ${Math.max(1, Math.round(t.delay / 1000))} s`
    : { starting: "Looking for the newest", hidden: "Waiting until you're back", paused: "Paused", stopped: "Paused: nothing new came for 15 minutes", watching: "Paused after an hour", live: t.holding ? "Standing still while you read" : "New documents show up on top. It stays awake for this" }[t.status];
  const clock = (ms: number) => localTime(ms, zone).slice(11, 19);
  return (
    <div className="se-strip">
      <i data-on={(t.status === "live" && !t.holding && !t.error) || undefined} />
      <span role="status" data-bad={t.error ? "" : undefined}>
        {says}
      </span>
      {gap && (
        <button type="button" className="rp-place" onClick={() => within({ gte: Math.floor(gap.from), lt: Math.floor(gap.to) + 1 })}>
          {`Too many came between ${clock(gap.from)} and ${clock(gap.to)} to show${gap.count === null ? "" : `: ${formatCount(gap.count)}`}. Look at those`}
        </button>
      )}
      <button type="button" className="rp-place" onClick={stop}>
        Stop following
      </button>
    </div>
  );
}

function Choose<T extends string>({ label, value, options, pick }: { label: string; value: T; options: readonly (readonly [T, string])[]; pick: (v: T) => void }) {
  return (
    <Menu>
      <MenuTrigger className="ap-pick" aria-label={label}>
        <span>{options.find(([v]) => v === value)?.[1] ?? value}</span>
        <ChevronDown />
      </MenuTrigger>
      <MenuPopup align="end">
        {options.map(([v, name]) => (
          <MenuItem key={v} onClick={() => v !== value && pick(v)}>
            {name}
            {v === value && <Check className="ml-auto" />}
          </MenuItem>
        ))}
      </MenuPopup>
    </Menu>
  );
}

function Saving({ job }: { job: NonNullable<ReturnType<typeof useExportJob>> }) {
  const rows = `${formatCount(job.rows)} ${job.rows === 1 ? "document" : "documents"}`;
  return (
    <span role="status" data-bad={job.state === "failed" ? "" : undefined}>
      {job.state === "running" ? (
        <>
          Saving, {rows} so far{" "}
          <button className="ns-follow" onClick={stopExport}>
            Stop
          </button>
        </>
      ) : job.state === "done" ? (
        `Saved ${rows}${job.full || job.rows >= job.cap ? ", as many as one file takes" : ""}`
      ) : job.state === "cancelled" ? (
        "Stopped. Nothing was saved"
      ) : (
        `Saving stopped after ${rows}: ${job.error}`
      )}
    </span>
  );
}

/** Nothing is read until one is chosen. */
function Begin({ visit, saved }: { visit: (view: string) => void; saved: ReactNode }) {
  const { cluster: c } = useSearch();
  const heard = useIndexes(c);
  return (
    <div className="se-begin">
      <header>
        <div>
          <h2>Look through documents over time</h2>
          <p>Choose an index, or type a part of a name to look in several at once.</p>
        </div>
        {saved}
      </header>
      <Heard of={heard} what="its indexes">
        {(value) => {
          const all = inOrder(gathered(value), "size").filter((h) => !h.system && !h.closed);
          return (
            <IndexList indexes={all} pick={(h) => visit(h.name)}>
              {(term) => <Several term={term} names={all.map((h) => h.name)} visit={visit} />}
            </IndexList>
          );
        }}
      </Heard>
    </div>
  );
}
