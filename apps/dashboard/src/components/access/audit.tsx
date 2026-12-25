import { Calendar, ChevronRight, Download, MoreHorizontal, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { accessApi, ACTION_HELP, ACTIONS, approvalsApi, auditDays, decidedByText, productName, type AuditEvent, type AuditFilter } from "@/lib/access-api";
import { findThings, thingsOf, type Thing } from "@/lib/access-things";
import { called, type Names } from "@/lib/access-words";
import { errorText } from "@/lib/error-text";
import { useWorkspace } from "@/lib/workspace-store";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../agents/ui/menu";
import { Popover, PopoverPopup, PopoverTrigger } from "../agents/ui/popover";
import { Segmented } from "../agents/ui/toggle-group";
import { Portrait } from "../repo/avatar";
import { wentOf } from "../resource/mcp_upstream/words";
import { btn, Connecting, EmptyPanel, ErrorNote, input } from "../ui";
import { Find, FoundThing, Letter } from "./find";
import { Sentence, useNames, usePeople, type Person } from "./names";
import { WorthALook } from "./overview";
import { AccessShell, clock, Unread } from "./shell";
import { Sinks } from "./sinks";
import { usePoll } from "./use-access";
import { useProducts } from "./use-products";

const PAGE = 100;

/** The log's four views. The rest of what it can be narrowed by is found in the search field. */
const VIEWS = [
  { value: "all", label: "Everything" },
  { value: "refused", label: "Refused" },
  { value: "asked", label: "Asked" },
  { value: "changes", label: "Changes" },
] as const;
type View = (typeof VIEWS)[number]["value"];

const ASKS = ["ask", "ask (flow guard)", "ask (unusual)"];
const CHANGES = ["write", "delete", "deploy", "admin"];

/** What the log is asked for a view: it narrows by one value of a kind at a time, so a view of several is as many questions, put together. */
function questions(view: View, picked: Picked): AuditFilter[] {
  const base = Object.fromEntries(Object.values(picked).map((f) => [f.by, f.value])) as AuditFilter;
  if (view === "refused") return ["deny", "refused"].map((decision) => ({ ...base, decision }));
  if (view === "asked") return base.decision ? [base] : ASKS.map((decision) => ({ ...base, decision }));
  if (view === "changes") return base.action ? (CHANGES.includes(base.action) ? [base] : []) : CHANGES.map((action) => ({ ...base, action }));
  return [base];
}

/** One thing the log is narrowed to, by the name it was picked by. */
interface Facet {
  by: "grant" | "user" | "resource" | "product" | "action" | "source" | "decision" | "connection";
  value: string;
  label: string;
  /** What it is, beside its name. */
  hint: string;
  mark?: ReactNode;
  thing?: Thing;
}
type Picked = Partial<Record<Facet["by"], Facet>>;

const SOURCES: [string, string][] = [
  ["mcp", "What agents did"],
  ["api", "Requests with a token"],
  ["session", "What people did signed in"],
  ["product", "What products noted themselves"],
  ["access", "Changes to tokens and access"],
  ["accounts", "Sign-ins and accounts"],
  ["gateway", "Sign-ins to MCP servers"],
];

/** What can be found by name: tokens, people, things on the canvases, and then the log's own kinds. */
function useFacets(typed: string, people: Person[]): Facet[] {
  const ws = useWorkspace();
  const products = useProducts().filter((p) => p !== "*");
  const things = useMemo(() => thingsOf(ws.inventory.values(), ws.projects, products), [ws.inventory, ws.projects, products.join()]);
  // A token's name is looked up on the server as it's typed (the list pages; it's never read whole).
  const [tokens, setTokens] = useState<{ id: string; name: string }[]>([]);
  const text = typed.trim();
  useEffect(() => {
    let on = true;
    const timer = setTimeout(() => {
      accessApi.tokens({ q: text || undefined, limit: text ? 50 : 6 }).then(
        (page) => on && setTokens(page.tokens),
        () => {},
      );
    }, 250);
    return () => {
      on = false;
      clearTimeout(timer);
    };
  }, [text]);
  return useMemo(() => {
    const t = text.toLowerCase();
    const has = (...of: string[]) => !t || of.some((x) => x.toLowerCase().includes(t));
    const found: Facet[] = [
      ...tokens.filter((g) => has(g.name, g.id)).map((g): Facet => ({ by: "grant", value: g.id, label: g.name, hint: "Token" })),
      ...people.filter((p) => has(...p.names, p.id)).slice(0, t ? 20 : 6).map((p): Facet => ({ by: "user", value: p.id, label: p.name, hint: "Person", mark: <Portrait name={p.name} size={20} /> })),
      ...findThings(things, text).slice(0, t ? 30 : 8).map((x): Facet => ({ by: "resource", value: x.id, label: x.name, hint: "", thing: x })),
      ...SOURCES.filter(([, label]) => has(label)).map(([value, label]): Facet => ({ by: "source", value, label, hint: "" })),
      ...products.filter((p) => has(productName(p), p)).map((p): Facet => ({ by: "product", value: p, label: `All of ${productName(p)}`, hint: "Kind" })),
      ...ACTIONS.filter((a) => has(a, ACTION_HELP[a])).map((a): Facet => ({ by: "action", value: a, label: ACTION_HELP[a], hint: a })),
      ...([["ask", "Asked by a rule"], ["ask (flow guard)", "Asked by the flow guard"], ["ask (unusual)", "Asked because it was unusual"]] as const).filter(([, label]) => has(label)).map(([value, label]): Facet => ({ by: "decision", value, label, hint: "Asked" })),
    ];
    // What isn't on a canvas (deleted, or an index of a cluster) is found by the id the log has for it.
    if (text && !found.some((f) => f.value === text)) found.push(byId(text));
    return found;
  }, [text, tokens, people, things, products.join()]);
}

/** What a pasted id is: a token's, a person's or a session's by how it starts, else a resource's. */
function byId(text: string): Facet {
  const by = /^(tok|cli)_/.test(text) ? "grant" : text.startsWith("usr_") ? "user" : text.startsWith("conn_") ? "connection" : "resource";
  return { by, value: text, label: text, hint: by === "resource" ? "By this id" : "" };
}

const newestFirst = (a: AuditEvent, b: AuditEvent) => b.at - a.at;

/**
 * `/dashboard/access/audit`: every request a token made, every MCP tool call and every change a
 * signed-in person made, as sentences by day, newest first; a row opens to the request itself, with
 * its arguments as stored (secrets redacted).
 */
export function Audit({ grant, product, resource }: { grant?: string; product?: string; resource?: string }) {
  const people = usePeople();
  const asks = usePoll(() => approvalsApi.approvals(), 15_000);
  const names = useNames(people, asks.data ?? []);
  const cards = [...useWorkspace().inventory.values()];
  const [view, setView] = useState<View>("all");
  const [picked, setPicked] = useState<Picked>(() => ({
    ...(grant && { grant: { by: "grant", value: grant, label: grant, hint: "Token" } }),
    ...(product && { product: { by: "product", value: product, label: `All of ${productName(product)}`, hint: "Kind" } }),
    ...(resource && { resource: { by: "resource", value: resource, label: resource, hint: "" } }),
  }));
  const [typed, setTyped] = useState("");
  const facets = useFacets(typed, people);
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  // A link names a token by its id: its name once it's known.
  useEffect(() => {
    if (!grant) return;
    accessApi.token(grant).then(
      (g) => setPicked((p) => (p.grant?.value === grant ? { ...p, grant: { ...p.grant, label: g.name } } : p)),
      () => {},
    );
  }, [grant]);
  // The newest page, refreshed every 15 s, and the older pages asked for, kept apart: a refresh
  // never takes away what was paged back to (as a service's deployments keep theirs).
  const [newest, setNewest] = useState<AuditEvent[] | null>(null);
  const [older, setOlder] = useState<AuditEvent[]>([]);
  const [more, setMore] = useState(false);
  const [olderMore, setOlderMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);

  const { since, before: until } = auditDays(from, to);
  const asked = useMemo(() => questions(view, picked).map((q): AuditFilter => ({ ...q, since, before: until })), [view, picked, since, until]);
  /** One page of what every question answers, newest first. */
  const read = useCallback(
    async (before?: number) => {
      const pages = await Promise.all(asked.map((q) => accessApi.audit({ ...q, ...(before !== undefined && { before }), limit: PAGE })));
      const all = [...new Map(pages.flat().map((e) => [e.id, e])).values()].sort(newestFirst);
      return { page: all.slice(0, PAGE), more: all.length > PAGE || pages.some((p) => p.length === PAGE) };
    },
    [asked],
  );
  // Only the newest question's answer is shown: a slower one before it is dropped.
  const latest = useRef(0);
  const load = useCallback(async () => {
    const call = ++latest.current;
    try {
      const got = await read();
      if (call !== latest.current) return;
      setNewest(got.page);
      setMore(got.more);
      setError(null);
    } catch (e) {
      if (call === latest.current) setError(errorText(e));
    }
  }, [read]);
  // Once older pages are open, an event new ones push out of the newest page stays (kept with
  // them), so the list has no gap between the two.
  useEffect(() => {
    if (!newest || !older.length) return;
    setOlder((o) => {
      const have = new Set(o.map((e) => e.id));
      const fell = newest.filter((e) => !have.has(e.id));
      return fell.length ? [...o, ...fell] : o;
    });
  }, [newest, older.length]);
  const events = useMemo(() => {
    if (!newest) return null;
    const fresh = new Set(newest.map((e) => e.id));
    return [...newest, ...older.filter((e) => !fresh.has(e.id))].sort(newestFirst);
  }, [newest, older]);
  const loadOlder = async () => {
    const before = events?.[events.length - 1]?.at;
    if (before === undefined) return;
    try {
      const got = await read(before);
      setOlder((o) => [...o, ...got.page]);
      setOlderMore(got.more);
      setError(null);
    } catch (e) {
      setError(errorText(e));
    }
  };
  useEffect(() => {
    // Another filter: its own pages.
    setOlder([]);
    void load();
    const t = setInterval(() => document.visibilityState === "visible" && void load(), 15_000);
    return () => clearInterval(t);
  }, [load]);

  const download = async (format: "csv" | "jsonl") => {
    try {
      const texts = await Promise.all(asked.map(async (q) => (await accessApi.auditExport({ ...q, limit: 1000 }, format)).text()));
      // Several questions' files are one: a CSV keeps the first one's heading.
      const whole = texts.map((t, i) => (format === "csv" && i > 0 ? t.slice(t.indexOf("\n") + 1) : t)).join("");
      const url = URL.createObjectURL(new Blob([whole], { type: format === "csv" ? "text/csv" : "application/x-ndjson" }));
      const a = document.createElement("a");
      a.href = url;
      a.download = `roll-audit.${format}`;
      a.click();
      URL.revokeObjectURL(url);
      setExportError(null);
    } catch (e) {
      setExportError(errorText(e));
    }
  };

  const pick = (f: Facet) => {
    setPicked((p) => ({ ...p, [f.by]: f }));
    if (f.by === "decision") setView("asked");
    setTyped("");
  };
  const drop = (by: Facet["by"]) => setPicked(({ [by]: _, ...rest }) => rest);
  const only = (...facets: Facet[]) => {
    setPicked(Object.fromEntries(facets.map((f) => [f.by, f])));
    setView("all");
  };
  const look = (v: View) => {
    setView(v);
    if (v !== "asked") drop("decision");
  };
  const chips = Object.values(picked);
  const narrowed = chips.length > 0 || view !== "all" || !!from || !!to;
  const days = useMemo(() => {
    const by = new Map<string, AuditEvent[]>();
    for (const e of events ?? []) by.set(dayOf(e.at), [...(by.get(dayOf(e.at)) ?? []), e]);
    return [...by];
  }, [events]);
  return (
    <AccessShell tab="audit">
      <div className="space-y-4">
        {!grant && !product && !resource && <WorthALook />}
        <div className="space-y-2">
          <div className="flex flex-wrap items-center gap-2">
            <Find
              label="Search the log"
              list="Tokens, people and things"
              found={facets}
              typed={typed}
              placeholder="Token, person or resource"
              onType={setTyped}
              onPick={pick}
              onEnter={() => typed.trim() && pick(facets.find((f) => f.label.toLowerCase() === typed.trim().toLowerCase()) ?? byId(typed.trim()))}
              keyOf={(f) => `${f.by}:${f.value}:${f.thing?.product ?? ""}:${f.thing?.kind ?? ""}`}
              className="min-w-56 flex-1 max-sm:basis-full"
            >
              {(f) =>
                f.thing ? (
                  <FoundThing t={f.thing} />
                ) : (
                  <>
                    {f.mark ?? <Letter of={f.label} />}
                    <span title={f.value} className="min-w-0 flex-1 truncate">{f.label}</span>
                    <span className="shrink-0 text-[12px] text-subtle">{f.hint}</span>
                  </>
                )
              }
            </Find>
            <Segmented label="Which rows" value={view} onChange={look} options={VIEWS} className="max-sm:min-w-0 max-sm:flex-1 max-sm:justify-between max-sm:[&_button]:px-1.5" />
            <span className="flex items-center gap-2">
              <Dates from={from} to={to} setFrom={setFrom} setTo={setTo} />
              <Menu>
                <MenuTrigger className={`${btn} px-1.5`} aria-label="Download the log">
                  <MoreHorizontal className="size-3.5" strokeWidth={1.5} />
                </MenuTrigger>
                <MenuPopup align="end" className="w-64">
                  {(
                    [
                      ["csv", "Download for a spreadsheet", "CSV, the newest 1,000 of what's shown"],
                      ["jsonl", "Download for a log tool", "One JSON object a line, the newest 1,000"],
                    ] as const
                  ).map(([format, label, title]) => (
                    <MenuItem key={format} onClick={() => void download(format)}>
                      <Download className="size-3.5" strokeWidth={1.5} />
                      <span className="leading-tight">
                        {label}
                        <span className="block text-[12px] text-subtle">{title}</span>
                      </span>
                    </MenuItem>
                  ))}
                </MenuPopup>
              </Menu>
            </span>
          </div>
          {chips.length > 0 && (
            <ul className="flex flex-wrap gap-1.5" aria-label="Narrowed to">
              {chips.map((f) => (
                <li key={f.by}>
                  <button onClick={() => drop(f.by)} title={f.value} aria-label={`Stop narrowing to ${f.label}`} className="flex h-6 max-w-64 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2 text-[12px] hover:border-subtle">
                    <span className="truncate">{f.label === f.value ? (cards.find((v) => v.ref === f.value)?.name ?? f.label) : f.label}</span>
                    <X className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
        <Unread reads={[{ what: "the audit log", error, refresh: load, shown: !!events?.length }]} />
        <ErrorNote error={exportError} />
        {events === null ? (
          !error && <Connecting />
        ) : events.length === 0 ? (
          <EmptyPanel>
            <h2 className="text-[15px] font-medium">{narrowed ? "Nothing like that" : "Nothing yet"}</h2>
            <p className="max-w-md text-[13px] text-muted">
              {narrowed ? "No row in the last 90 days matches what you picked." : "What tokens, agents and people do appears here, kept for 90 days."}
            </p>
          </EmptyPanel>
        ) : (
          <div className="overflow-hidden rounded-xl border border-line bg-panel">
            {days.map(([day, rows]) => (
              <section key={day} aria-label={day} className="border-line not-first:border-t">
                <h2 className="px-4 pt-3.5 pb-1 text-[12px] font-medium text-subtle">{day}</h2>
                <ul className="pb-1.5">
                  {rows.map((e) => (
                    <Row
                      key={e.id}
                      e={e}
                      names={names}
                      onResource={() => only({ ...byId(e.resource!), by: "resource", label: called(e.product, e.resource, names).name ?? e.resource! })}
                      // The client sends its connection id back, so another token could send this one:
                      // one session is this connection by this token.
                      onConnection={() =>
                        only({ by: "connection", value: e.connection!, label: "One session", hint: "" }, ...(e.grant_id ? [{ by: "grant", value: e.grant_id, label: e.grant_name ?? e.grant_id, hint: "Token" } as const] : []))
                      }
                    />
                  ))}
                </ul>
              </section>
            ))}
            {(older.length ? olderMore : more) && (
              <div className="border-t border-line p-3">
                <button onClick={() => void loadOlder()} className={btn}>
                  Older
                </button>
              </div>
            )}
          </div>
        )}
        <Sinks />
      </div>
    </AccessShell>
  );
}

/** From and to, behind one button that says what's picked. */
function Dates({ from, to, setFrom, setTo }: { from: string; to: string; setFrom: (d: string) => void; setTo: (d: string) => void }) {
  const short = (d: string) => new Date(`${d}T00:00`).toLocaleDateString("en-US", { month: "short", day: "numeric" });
  const said = from && to ? (from === to ? short(from) : `${short(from)} to ${short(to)}`) : from ? `Since ${short(from)}` : to ? `Until ${short(to)}` : "Any day";
  const field = `${input} w-full font-mono text-[12px]`;
  return (
    <Popover>
      <PopoverTrigger className={`${btn} ${from || to ? "" : "max-sm:px-1.5"}`}>
        <Calendar className="size-3.5" strokeWidth={1.5} /> <span className={from || to ? undefined : "max-sm:sr-only"}>{said}</span>
      </PopoverTrigger>
      <PopoverPopup align="end" className="w-64">
        <div className="w-full space-y-3 p-3 text-[12px] text-muted">
          <label className="block space-y-1">
            <span>From</span>
            <input type="date" value={from} max={to || undefined} onChange={(e) => setFrom(e.target.value)} className={field} />
          </label>
          <label className="block space-y-1">
            <span>To</span>
            <input type="date" value={to} min={from || undefined} onChange={(e) => setTo(e.target.value)} className={field} />
          </label>
          {(from || to) && (
            <button
              onClick={() => {
                setFrom("");
                setTo("");
              }}
              className="text-accent hover:underline"
            >
              Any day
            </button>
          )}
        </div>
      </PopoverPopup>
    </Popover>
  );
}

const DAY = 86_400_000;
/** "Today", "Yesterday", "Monday, December 21". */
function dayOf(ms: number): string {
  const back = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(ms).setHours(0, 0, 0, 0)) / DAY);
  return back === 0 ? "Today" : back === 1 ? "Yesterday" : new Date(ms).toLocaleDateString("en-US", { weekday: "long", month: "long", day: "numeric", ...(back > 300 && { year: "numeric" }) });
}

/** Where a row came from, as a fact of its opened part. */
const CAME: Record<AuditEvent["source"], string> = { mcp: "An agent, through MCP", api: "A request with a token", session: "Somebody signed in", product: "The product itself", access: "A change to tokens and access", leak: "roll, looking for leaked tokens", workload: "A workload proving who it is", accounts: "Sign-ins and accounts", gateway: "A sign-in to an MCP server" };

function Row({ e, names, onResource, onConnection }: { e: AuditEvent; names: Names; onResource: () => void; onConnection: () => void }) {
  const [open, setOpen] = useState(false);
  const server = called(e.product, e.resource, names).name;
  return (
    <li>
      <button onClick={() => setOpen((o) => !o)} aria-expanded={open} className="group flex w-full items-baseline gap-3 px-4 py-1.5 text-left text-[13px] text-muted hover:bg-fg/[0.03] pointer-coarse:py-3">
        <time dateTime={new Date(e.at).toISOString()} className="w-11 shrink-0 text-[12px] whitespace-nowrap text-subtle tabular-nums">{clock(e.at)}</time>
        <span className="min-w-0 flex-1 leading-5 [overflow-wrap:anywhere]">
          <Sentence e={e} names={names} />
        </span>
        <ChevronRight className={`size-3.5 shrink-0 self-center text-subtle transition duration-150 motion-reduce:transition-none ${open ? "rotate-90" : "opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100 pointer-coarse:opacity-60"}`} />
      </button>
      {open && (
        <div className="rise space-y-3 px-4 pt-1.5 pb-4 text-[12px] sm:pl-18">
          <dl className="grid grid-cols-[6.5rem_minmax(0,1fr)] gap-x-3 gap-y-1.5 text-muted [&_dd]:[overflow-wrap:anywhere] [&_dt]:text-subtle">
            <Fact name="When">{new Date(e.at).toLocaleString("en-US", { dateStyle: "medium", timeStyle: "medium", hourCycle: "h23" })}</Fact>
            <Fact name="Decision">{e.rule?.kind === "never" ? "deny, by the policy" : e.decision}</Fact>
            {e.rule && <Fact name="Because">{decidedByText(e.rule, (id) => names.project(id) ?? id, (product, id) => names.thing(product, id) ?? id)}</Fact>}
            {e.tool && <Fact name="Tool" mono>{e.tool}</Fact>}
            <Fact name="Request" mono>{e.method === "-" ? e.route : `${e.method} ${e.route.replace(/^[A-Z]+ /, "")}`}</Fact>
            {e.resource && <Fact name="Resource" mono>{e.resource}</Fact>}
            <Fact name="Answer">
              <span className="font-mono">{e.status}</span>
              {e.duration_ms > 0 && ` after ${e.duration_ms.toLocaleString("en-US")} ms`}
              {e.outcome && <span className={`block ${server ? "" : "first-letter:uppercase"}`}>{wentOf(e.outcome, server ?? "the MCP server")}</span>}
            </Fact>
            <Fact name="Came as">{CAME[e.source] ?? e.source}</Fact>
            {e.client && (
              <Fact name="Says it's">
                <bdi>{e.client}</bdi>
              </Fact>
            )}
            {e.ip && <Fact name="Address" mono>{e.ip}</Fact>}
            {e.grant_id && <Fact name="Token" mono>{e.grant_id}</Fact>}
            {e.approval && <Fact name="Approval" mono>{e.approval}</Fact>}
            <Fact name="Row" mono>{e.id}</Fact>
          </dl>
          {e.args !== null && e.args !== undefined && (
            <pre className="max-h-48 overflow-auto rounded-lg border border-line-2 bg-raised p-2.5 font-mono text-[12px] text-muted">{JSON.stringify(e.args, null, 2)}</pre>
          )}
          {(e.resource || e.connection) && (
            <p className="flex flex-wrap gap-x-4 gap-y-1">
              {e.resource && (
                <button onClick={onResource} className="text-accent hover:underline">
                  Who else touched it
                </button>
              )}
              {e.connection && (
                <button onClick={onConnection} className="text-accent hover:underline">
                  Everything in this session
                </button>
              )}
            </p>
          )}
        </div>
      )}
    </li>
  );
}

function Fact({ name, mono, children }: { name: string; mono?: boolean; children: ReactNode }) {
  return (
    <>
      <dt>{name}</dt>
      <dd className={mono ? "font-mono" : undefined}>{children}</dd>
    </>
  );
}
