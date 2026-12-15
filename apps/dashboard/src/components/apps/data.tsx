import { Database, Download, Link2, Pencil, Play, Save, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { appsApi, type QueryAsk, type QueryLink, type QueryRun, type QueryVersion, type SavedQuery, type ServiceTemplate, type TemplateQuery, type TemplateTable } from "@/lib/apps-api";
import { api as pgApi, type Branch, type Project } from "@/lib/roll-api";
import { Link } from "../link";
import { btn, CopyButton, input, LoadError, Panel, panel, primary, useCopy } from "../ui";
import { SkeletonLines } from "../loading";
import { QueryBox } from "./query-box";
import { clock, message, SureButton, until } from "./shared";

/** The rows a table opens with. */
const FIRST = 100;
/** The most a query from the box answers (the route's cap). */
const MOST = 500;

const quoted = (name: string) => "`" + name.replaceAll("`", "``") + "`";

/** What opening `t` runs: its first rows. */
export function firstRows(template: ServiceTemplate, t: TemplateTable): string {
  if (template === "mysql") return `SELECT * FROM ${quoted(t.database)}.${quoted(t.name)} LIMIT ${FIRST}`;
  return JSON.stringify({ find: t.name, database: t.database, limit: FIRST });
}

/** What running the box asks for: the saved query it holds by its id (audited as that one), or its text. */
export function askFor(query: string, saved: SavedQuery | null | undefined): QueryAsk {
  return saved && saved.query === query ? { saved: saved.id } : { query };
}

/** A value as the table shows it: MySQL's strings as they are, MongoDB's others as JSON; null is null. */
export function cell(v: unknown): string | null {
  if (v === null || v === undefined) return null;
  return typeof v === "string" ? v : JSON.stringify(v);
}

/** A roll Postgres the service links: its project (the link's ref), and the environment's own branch of it when it has data of its own. */
export interface LinkedPg {
  ref: string;
  branch?: string;
}

/**
 * The Data tab (docs/apps/README.md, "Data tab"): each roll Postgres the service links, with a way
 * to its console and a read-only query, then a template database's own rows.
 */
export function DataTab({ service, env, template, postgres = [] }: { service: string; env: string; template?: ServiceTemplate; postgres?: readonly LinkedPg[] }) {
  return (
    <div className="space-y-4">
      {postgres.length > 0 && <LinkedPostgres links={postgres} />}
      {template && <TemplateData service={service} env={env} template={template} />}
    </div>
  );
}

/** The branch a link reaches in this environment: its own (`data: "branch"`), else the main one. */
export function reachedBranch(project: Project, link: LinkedPg): Branch | null {
  return project.branches.find((b) => (link.branch ? b.id === link.branch : b.parent_id === null)) ?? null;
}

/**
 * The service's linked roll Postgres databases, one row each: its name and branch, "Open in
 * Postgres" (the console, on that branch) and "Query (read-only)", which runs through roll
 * postgres' own query route with `read_only` (a role that can only read, at `read` on the
 * endpoint), as the viewer: never roll apps' runner. A database the viewer can't read keeps only
 * its link out.
 */
function LinkedPostgres({ links }: { links: readonly LinkedPg[] }) {
  return (
    <Panel title="Postgres" aside={<span className="text-[12px] text-muted">Linked roll Postgres: its rows are in its console</span>}>
      <ul className="divide-y divide-line">
        {links.map((l) => (
          <PgRow key={l.ref} link={l} />
        ))}
      </ul>
    </Panel>
  );
}

function PgRow({ link }: { link: LinkedPg }) {
  const [project, setProject] = useState<Project | null | "unread">(null);
  const [open, setOpen] = useState(false);
  const [sql, setSql] = useState("");
  const [answer, setAnswer] = useState<Shown | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  useEffect(() => {
    pgApi.project(link.ref).then(setProject, () => setProject("unread"));
  }, [link.ref]);
  const p = project && project !== "unread" ? project : null;
  const branch = p ? reachedBranch(p, link) : null;
  const href = `/dashboard/databases?project=${encodeURIComponent(link.ref)}${branch ? `&branch=${encodeURIComponent(branch.id)}` : ""}`;
  const ep = branch?.endpoint ?? null;
  const run = async () => {
    if (!ep || running || !sql.trim()) return;
    setRunning(true);
    setError(null);
    try {
      const out = await pgApi.query(ep.id, sql, { read_only: true });
      const last = out.results.findLast((r) => r.columns.length > 0);
      setAnswer({ columns: last?.columns ?? [], rows: last?.rows ?? [], cut: null, limit: last?.rows.length ?? 0, took_ms: out.took_ms });
    } catch (e) {
      setAnswer(null);
      setError(message(e));
    } finally {
      setRunning(false);
    }
  };
  return (
    <li className="px-5 py-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[13px]">
        <Database className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} />
        {project === null ? (
          <span className="w-40"><SkeletonLines rows={1} /></span>
        ) : (
          <span className="font-mono">{p?.name ?? link.ref}</span>
        )}
        {branch && <span className="font-mono text-[12px] text-muted">{branch.name}</span>}
        {project === "unread" && <span className="text-[12px] text-subtle">its console says whether you can read it</span>}
        <span className="ml-auto flex items-center gap-2">
          {ep && (
            <button type="button" className={btn} aria-expanded={open} onClick={() => setOpen((o) => !o)}>
              Query (read-only)
            </button>
          )}
          <Link href={href} className="text-[13px] text-accent hover:underline">
            Open in Postgres
          </Link>
        </span>
      </div>
      {open && ep && (
        <form
          className="mt-3 space-y-2"
          onSubmit={(e) => {
            e.preventDefault();
            void run();
          }}
        >
          <textarea
            className={`${input} min-h-20 w-full resize-y font-mono text-[12.5px]`}
            value={sql}
            onChange={(e) => setSql(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                e.preventDefault();
                void run();
              }
            }}
            placeholder="SELECT * FROM users LIMIT 10"
            spellCheck={false}
            aria-label={`Query ${p?.name ?? link.ref}`}
          />
          <div className="flex flex-wrap items-center gap-2">
            <span className="mr-auto text-[12px] text-subtle">As a role that can only read: Postgres refuses a write. It wakes the branch&apos;s compute if it&apos;s asleep.</span>
            <button type="submit" className={primary} disabled={running || !sql.trim()}>
              <Play className="size-3.5" strokeWidth={1.5} /> {running ? "Running…" : "Run"}
            </button>
          </div>
          {error && <p className="whitespace-pre-wrap break-words font-mono text-[12.5px] text-danger">{error}</p>}
          {answer && <Rows answer={answer} />}
        </form>
      )}
    </li>
  );
}

/**
 * A template database's rows without a client (Railway's Data tab, Heroku's Dataclips): its tables
 * or collections, each opening on its first rows, and a box for one read of your own. RabbitMQ
 * lists its queues. Every read runs in the live instance, woken for it as a shell's is, and says so.
 * "Recent" is the viewer's own last runs there (none for a token of no one's).
 */
function TemplateData({ service, env, template }: { service: string; env: string; template: ServiceTemplate }) {
  const [tables, setTables] = useState<{ list: TemplateTable[]; cut: boolean } | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [opened, setOpened] = useState<string | null>(null);
  const [answer, setAnswer] = useState<TemplateQuery | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  const [saved, setSaved] = useState<SavedQuery[]>([]);
  // The saved query the box was loaded from (run by its id while the text is still its own).
  const [current, setCurrent] = useState<string | null>(null);
  // Naming the box's query to save it (""), or renaming a saved one (its id).
  const [naming, setNaming] = useState<{ id: string | null; name: string } | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  // The viewer's own recent runs; null when they keep none (a token of no one's).
  const [recent, setRecent] = useState<QueryRun[] | null>(null);
  const reread = () => appsApi.queryHistory(service, env).then(setRecent, () => setRecent(null));
  // Only the last read's answer shows (one table opened after another).
  const last = useRef(0);
  const chosen = saved.find((q) => q.id === current);
  const readTables = () =>
    appsApi.templateTables(service, env).then(
      (t) => {
        setTables({ list: t.tables, cut: t.cut });
        setFailed(null);
      },
      (e: unknown) => setFailed(message(e)),
    );
  useEffect(() => {
    void readTables();
    if (template !== "rabbitmq") {
      appsApi.savedQueries(service, env).then(setSaved, () => setSaved([]));
      void reread();
    }
  }, [service, env]);
  const act = async (f: () => Promise<unknown>) => {
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(message(e));
    }
  };
  const name = async () => {
    const id = naming?.id;
    const n = naming?.name.trim();
    if (!n) return;
    await act(async () => {
      if (id) {
        const q = await appsApi.changeQuery(service, env, id, { name: n });
        setSaved((l) => l.map((x) => (x.id === q.id ? q : x)));
      } else {
        const q = await appsApi.saveQuery(service, env, n, query);
        setSaved((l) => [...l, q].sort((a, b) => a.name.localeCompare(b.name)));
        setCurrent(q.id);
      }
      setNaming(null);
    });
  };
  // The box's text changed since it was loaded from `chosen`: kept in place (its links run it from
  // then on) or under a new name.
  const edited = !!chosen && query.trim() !== "" && query !== chosen.query;
  const update = () =>
    act(async () => {
      if (!chosen) return;
      const q = await appsApi.changeQuery(service, env, chosen.id, { query });
      setSaved((l) => l.map((x) => (x.id === q.id ? q : x)));
    });
  const download = (format: "csv" | "json") =>
    act(async () => {
      const blob = await appsApi.downloadQuery(service, env, askFor(query, chosen), format);
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${(chosen?.name ?? "query").replace(/[^\w-]+/g, "-")}.${format}`;
      a.click();
      // After the click's download has started (Firefox and Safari cancel one revoked at once).
      setTimeout(() => URL.revokeObjectURL(url), 0);
    });
  const run = async (ask: QueryAsk, limit: number) => {
    const n = ++last.current;
    setRunning(true);
    setError(null);
    try {
      const a = await appsApi.templateQuery(service, env, ask, limit);
      if (n === last.current) setAnswer(a);
    } catch (e) {
      if (n === last.current) {
        setAnswer(null);
        setError(message(e));
      }
    } finally {
      if (n === last.current) setRunning(false);
      void reread();
    }
  };
  /** A recent run's text in the box (not run), or named to keep it as a saved query. */
  const load = (r: QueryRun, keep: boolean) => {
    setCurrent(null);
    setOpened(null);
    setQuery(r.query);
    if (keep) setNaming({ id: null, name: "" });
  };
  const open = (t: TemplateTable) => {
    const q = firstRows(template, t);
    setOpened(`${t.database}/${t.name}`);
    setCurrent(null);
    setQuery(q);
    void run({ query: q }, FIRST);
  };
  const several = new Set(tables?.list.map((t) => t.database)).size > 1;
  const what = template === "mysql" ? "Tables" : template === "mongodb" ? "Collections" : "Queues";

  if (failed && !tables) return <Panel title={what}><LoadError what={what.toLowerCase()} error={failed} onRetry={() => void readTables()} /></Panel>;

  if (template === "rabbitmq")
    return (
      <Panel title="Queues" aside={<span className="text-[12px] text-muted">RabbitMQ holds messages, not rows; reading them wakes it</span>}>
        {!tables ? (
          <div className="px-5 py-4"><SkeletonLines rows={3} /></div>
        ) : tables.list.length === 0 ? (
          <p className="px-5 py-4 text-[13px] text-muted">No queues in its vhost yet.</p>
        ) : (
          <ul className="divide-y divide-line">
            {tables.list.map((t) => (
              <li key={t.name} className="flex items-center gap-3 px-5 py-2 text-[13px]">
                <span className="min-w-0 truncate font-mono">{t.name}</span>
                <span className="ml-auto font-mono text-[12px] tabular-nums text-muted">{t.rows ?? "–"} messages</span>
              </li>
            ))}
          </ul>
        )}
      </Panel>
    );

  return (
    <div className="grid gap-4 lg:grid-cols-[15rem_minmax(0,1fr)]">
      <Panel title={what}>
        {!tables ? (
          <p className="px-5 py-4 text-[13px] text-muted">Reading its {what.toLowerCase()}, waking it if it&apos;s asleep…</p>
        ) : tables.list.length === 0 ? (
          <p className="px-5 py-4 text-[13px] text-muted">None yet.</p>
        ) : (
          <ul className="max-h-[32rem] overflow-y-auto py-1">
            {tables.list.map((t) => {
              const key = `${t.database}/${t.name}`;
              return (
                <li key={key}>
                  <button
                    type="button"
                    onClick={() => open(t)}
                    aria-current={opened === key ? "true" : undefined}
                    className={`flex w-full items-baseline gap-2 px-5 py-1.5 text-left text-[13px] transition-colors ${opened === key ? "text-fg" : "text-muted hover:text-fg"}`}
                  >
                    <span className="min-w-0 truncate font-mono">
                      {several && <span className="text-subtle">{t.database}.</span>}
                      {t.name}
                    </span>
                    <span className="ml-auto shrink-0 font-mono text-[11.5px] tabular-nums text-subtle">{t.kind === "view" ? "view" : (t.rows ?? "")}</span>
                  </button>
                </li>
              );
            })}
            {tables.cut && <li className="px-5 py-1.5 text-[12px] text-subtle">The first 1,000.</li>}
          </ul>
        )}
        {saved.length > 0 && (
          <div className="border-t border-line py-1">
            <p className="px-5 pb-1 pt-2 text-[11px] text-subtle">Saved</p>
            <ul>
              {saved.map((q) => (
                <li key={q.id} className="group flex flex-wrap items-center gap-1 pr-3">
                  <button
                    type="button"
                    onClick={() => {
                      setCurrent(q.id);
                      setOpened(null);
                      setQuery(q.query);
                      void run({ saved: q.id }, MOST);
                    }}
                    aria-current={current === q.id ? "true" : undefined}
                    className={`min-w-0 flex-1 truncate px-5 py-1.5 text-left text-[13px] transition-colors ${current === q.id ? "text-fg" : "text-muted hover:text-fg"}`}
                  >
                    {q.name}
                  </button>
                  <button type="button" aria-label={`Rename ${q.name}`} onClick={() => setNaming({ id: q.id, name: q.name })} className="text-subtle opacity-0 transition hover:text-fg focus:opacity-100 group-hover:opacity-100">
                    <Pencil className="size-3.5" strokeWidth={1.5} />
                  </button>
                  <button
                    type="button"
                    aria-label={deleting === q.id ? `Delete ${q.name} for good` : `Delete ${q.name}`}
                    onClick={() =>
                      deleting === q.id
                        ? void act(async () => {
                            await appsApi.deleteQuery(service, env, q.id);
                            setSaved((l) => l.filter((x) => x.id !== q.id));
                            if (current === q.id) setCurrent(null);
                          })
                        : setDeleting(q.id)
                    }
                    onBlur={() => setDeleting(null)}
                    className={`transition ${deleting === q.id ? "text-danger" : "text-subtle opacity-0 hover:text-fg focus:opacity-100 group-hover:opacity-100"}`}
                  >
                    <Trash2 className="size-3.5" strokeWidth={1.5} />
                  </button>
                  {current === q.id && q.version > 1 && (
                    <History
                      service={service}
                      env={env}
                      saved={q}
                      onRestored={(r) => {
                        setSaved((l) => l.map((x) => (x.id === r.id ? r : x)));
                        setQuery(r.query);
                      }}
                    />
                  )}
                  {current === q.id && <Links service={service} env={env} saved={q.id} />}
                </li>
              ))}
            </ul>
          </div>
        )}
        {recent && recent.length > 0 && (
          <div className="border-t border-line py-1">
            <div className="flex items-baseline px-5 pb-1 pt-2 text-[11px] text-subtle">
              <p>Recent</p>
              <SureButton className="ml-auto hover:text-fg" title="Your own runs here: no one else sees them" sure="Clear yours?" onSure={() => void act(async () => {
                await appsApi.clearQueryHistory(service, env);
                setRecent([]);
              })}>
                Clear
              </SureButton>
            </div>
            <ul className="max-h-64 overflow-y-auto">
              {recent.map((r) => (
                <li key={r.id} className="group flex items-center gap-1 pr-3">
                  <button type="button" title={r.query} onClick={() => load(r, false)} className="min-w-0 flex-1 px-5 py-1 text-left text-muted transition-colors hover:text-fg">
                    <span className="block truncate font-mono text-[12px]">{r.query.replace(/\s+/g, " ")}</span>
                    <span className="block text-[11px] tabular-nums text-subtle">
                      {clock(r.at, true)} · {r.failed ? <span className="text-danger">failed</span> : `${r.rows} ${r.rows === 1 ? "row" : "rows"}`} · {r.took_ms} ms
                    </span>
                  </button>
                  <button type="button" aria-label="Save as a saved query" title="Save as a saved query" onClick={() => load(r, true)} className="text-subtle opacity-0 transition hover:text-fg focus:opacity-100 group-hover:opacity-100">
                    <Save className="size-3.5" strokeWidth={1.5} />
                  </button>
                </li>
              ))}
            </ul>
          </div>
        )}
      </Panel>
      <div className="min-w-0 space-y-4">
        <form
          className={`${panel} p-3`}
          onSubmit={(e) => {
            e.preventDefault();
            if (query.trim()) void run(askFor(query, chosen), MOST);
          }}
        >
          <QueryBox
            service={service}
            env={env}
            dialect={template === "mysql" ? "mysql" : "mongodb"}
            tables={tables?.list ?? []}
            value={query}
            onChange={setQuery}
            onRun={() => void run(askFor(query, chosen), MOST)}
            placeholder={template === "mysql" ? "SELECT * FROM users WHERE id = 1" : '{"find": "users", "filter": {"active": true}}'}
          />
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <span className="mr-auto text-[12px] text-subtle">{template === "mysql" ? "One statement that reads" : "A find or an aggregate"}, run read-only in the instance (woken if it&apos;s asleep, as opening this tab wakes it); at most {MOST} rows here, 50,000 in a download.</span>
            {naming ? (
              <>
                <input
                  autoFocus
                  className={`${input} w-48 py-1 text-[12px]`}
                  value={naming.name}
                  onChange={(e) => setNaming({ ...naming, name: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void name();
                    } else if (e.key === "Escape") setNaming(null);
                  }}
                  placeholder="Its name"
                  aria-label={naming.id ? "New name" : "Name"}
                  maxLength={100}
                />
                <button type="button" className={btn} disabled={!naming.name.trim()} onClick={() => void name()}>
                  {naming.id ? "Rename" : "Save"}
                </button>
              </>
            ) : (
              <>
                {edited && (
                  <button type="button" className={btn} onClick={() => void update()} title={`Keep this text as ${chosen?.name ?? "it"}: its links run it from now on`}>
                    <Save className="size-3.5" strokeWidth={1.5} /> Update
                  </button>
                )}
                <button type="button" className={btn} disabled={!query.trim() || (!!chosen && !edited)} onClick={() => setNaming({ id: null, name: "" })}>
                  <Save className="size-3.5" strokeWidth={1.5} /> {edited ? "Save as…" : "Save"}
                </button>
              </>
            )}
            {(["csv", "json"] as const).map((f) => (
              <button key={f} type="button" className={btn} disabled={!query.trim()} onClick={() => void download(f)} aria-label={`Download as ${f.toUpperCase()}`}>
                <Download className="size-3.5" strokeWidth={1.5} /> {f.toUpperCase()}
              </button>
            ))}
            <button type="submit" className={primary} disabled={running || !query.trim()}>
              <Play className="size-3.5" strokeWidth={1.5} /> {running ? "Running…" : "Run"}
            </button>
          </div>
        </form>
        {error && <p className="whitespace-pre-wrap break-words font-mono text-[12.5px] text-danger">{error}</p>}
        {answer && <Rows answer={answer} />}
      </div>
    </div>
  );
}

/**
 * "Edited N times · History" under a loaded saved query: its earlier versions in a `pop` list (who
 * wrote each and when), one's text read-only on a click, and Restore (its text back, the one it
 * has kept as a version).
 */
function History({ service, env, saved, onRestored }: { service: string; env: string; saved: SavedQuery; onRestored: (q: SavedQuery) => void }) {
  const [open, setOpen] = useState(false);
  const [versions, setVersions] = useState<QueryVersion[] | null>(null);
  const [shown, setShown] = useState<QueryVersion | null>(null);
  const [error, setError] = useState<string | null>(null);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    setVersions(null);
    setShown(null);
    setError(null);
    appsApi.queryVersions(service, env, saved.id).then(setVersions, (e: unknown) => setError(message(e)));
    const away = (e: MouseEvent) => {
      if (!box.current?.contains(e.target as Node)) setOpen(false);
    };
    const esc = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", away);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("mousedown", away);
      document.removeEventListener("keydown", esc);
    };
  }, [open, service, env, saved.id, saved.version]);
  const act = (f: () => Promise<unknown>) => {
    setError(null);
    f().catch((e: unknown) => setError(message(e)));
  };
  const edits = saved.version - 1;
  return (
    <div ref={box} className="relative w-full pb-1 pl-5 text-[12px] text-subtle">
      Edited {edits} {edits === 1 ? "time" : "times"} ·{" "}
      <button type="button" className="hover:text-fg" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        History
      </button>
      {open && (
        <div className="pop pop-in absolute left-5 top-full z-20 w-80 max-w-[calc(100vw-2rem)] rounded-lg py-1" style={{ transformOrigin: "top left" }} role="dialog" aria-label={`${saved.name}'s history`}>
          {error && <p className="px-3 py-1 text-danger">{error}</p>}
          {shown ? (
            <div className="px-3 py-1">
              <p className="pb-1 text-muted">v{shown.number}{shown.created_by ? ` by ${shown.created_by}` : ""}, {clock(shown.created_at, true)}</p>
              {shown.query === undefined ? (
                <SkeletonLines rows={2} />
              ) : (
                <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-words rounded-md bg-fg/[0.04] p-2 font-mono text-[11.5px] text-fg">{shown.query}</pre>
              )}
              <div className="mt-1.5 flex items-center gap-3">
                <button type="button" className="hover:text-fg" onClick={() => setShown(null)}>Back</button>
                <SureButton className="ml-auto hover:text-fg" sure="Restore it?" onSure={() => act(async () => {
                  const r = await appsApi.restoreQueryVersion(service, env, saved.id, shown.id);
                  onRestored(r);
                  setOpen(false);
                })}>
                  Restore
                </SureButton>
              </div>
            </div>
          ) : !versions ? (
            !error && <div className="px-3 py-1"><SkeletonLines rows={2} /></div>
          ) : versions.length === 0 ? (
            <p className="px-3 py-1">No earlier version is kept.</p>
          ) : (
            <ul className="max-h-56 overflow-y-auto">
              {versions.map((v) => (
                <li key={v.id}>
                  <button
                    type="button"
                    className="flex w-full items-baseline gap-2 px-3 py-1 text-left text-muted hover:bg-fg/[0.06] hover:text-fg"
                    onClick={() => {
                      setShown(v);
                      act(async () => setShown(await appsApi.queryVersion(service, env, saved.id, v.id)));
                    }}
                  >
                    <span className="font-mono tabular-nums">v{v.number}</span>
                    <span className="min-w-0 truncate">{v.created_by ?? "someone"}</span>
                    <span className="ml-auto shrink-0 tabular-nums">{clock(v.created_at, true)}</span>
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

/** How long a link's last result answers its reads (`max_age`), the share's choices. */
const AGES: [number, string][] = [
  [0, "read"],
  [60, "minute"],
  [300, "5 minutes"],
  [3600, "hour"],
  [86400, "day"],
];

/** A link's `max_age` as its row says it. */
export function keptFor(s: number): string {
  if (s === 0) return "runs every read";
  const [n, unit] = s % 86400 === 0 ? [s / 86400, "d"] : s % 3600 === 0 ? [s / 3600, "h"] : s % 60 === 0 ? [s / 60, "min"] : [s, "s"];
  return `kept ${n} ${unit}`;
}

/**
 * A saved query's live links (admin: hidden from anyone it refuses): who made each, when it
 * expires, how long its last result answers, and Revoke; "Share link" makes one for 7 days that
 * refreshes at most as often as chosen, and shows its URL once.
 */
function Links({ service, env, saved }: { service: string; env: string; saved: string }) {
  const [links, setLinks] = useState<QueryLink[] | null>(null);
  const [maxAge, setMaxAge] = useState(300);
  const [refused, setRefused] = useState(false);
  const [url, setUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { copied, copy } = useCopy();
  useEffect(() => {
    setLinks(null);
    setUrl(null);
    appsApi.queryLinks(service, env, saved).then(setLinks, () => setRefused(true));
  }, [service, env, saved]);
  if (refused) return null;
  const act = (f: () => Promise<unknown>) => {
    setError(null);
    f().catch((e: unknown) => setError(message(e)));
  };
  return (
    <div className="w-full pb-1.5 pl-5 text-[12px] text-subtle">
      {!links ? (
        <SkeletonLines rows={1} />
      ) : (
        links.map((l) => (
          <div key={l.id} className="flex flex-wrap items-center gap-x-2 py-0.5">
            <span className="min-w-0 truncate" title={`Made ${clock(l.created_at, true)}${l.created_by ? ` by ${l.created_by}` : ""}, read ${l.reads} times`}>
              {l.created_by ?? "Link"}
            </span>
            <span className="ml-auto shrink-0 tabular-nums" title="How long its last result answers before it runs again (running the query here refreshes it)">{keptFor(l.max_age)}</span>
            <span className="shrink-0 tabular-nums">expires {until(l.expires_at)}</span>
            <SureButton className="shrink-0 hover:text-fg" sure="Revoke?" onSure={() => act(async () => {
              await appsApi.deleteQueryLink(service, env, saved, l.id);
              setLinks((ls) => ls?.filter((x) => x.id !== l.id) ?? null);
            })}>
              Revoke
            </SureButton>
            {l.stale_from !== null && <span className="w-full">Serving a result from {clock(l.stale_from, true)} while the database wakes</span>}
          </div>
        ))
      )}
      {url && (
        <div className="mt-1">
          <p>Its URL, shown once: whoever holds it reads these rows for 7 days{maxAge > 0 ? `, at most ${AGES.find(([s]) => s === maxAge)?.[1] ?? `${maxAge} s`} old` : ""}.</p>
          <div className="flex items-center gap-1">
            <code className="min-w-0 flex-1 truncate font-mono text-[11.5px] text-fg" title={url}>{url}</code>
            <CopyButton id="link" text={url} copied={copied} onCopy={copy} label="Copy the link" />
          </div>
        </div>
      )}
      <div className="mt-0.5 flex flex-wrap items-center gap-2">
        <button
          type="button"
          className="inline-flex items-center gap-1 hover:text-fg"
          onClick={() => act(async () => {
            const l = await appsApi.addQueryLink(service, env, saved, { max_age: maxAge });
            setUrl(l.url);
            setLinks((ls) => [l, ...(ls ?? [])]);
          })}
        >
          <Link2 className="size-3.5" strokeWidth={1.5} /> Share link
        </button>
        <label className="inline-flex items-center gap-1" title="A read within this answers the last result without waking the database; running the query here refreshes it">
          Refresh at most every
          <select value={maxAge} onChange={(e) => setMaxAge(Number(e.target.value))} className="h-6 rounded-md border border-line bg-panel px-1 text-[12px] outline-none">
            {AGES.map(([s, label]) => (
              <option key={s} value={s}>{label}</option>
            ))}
          </select>
        </label>
      </div>
      {error && <p className="text-danger">{error}</p>}
    </div>
  );
}

/** What a table of rows shows: a template's answer, or a linked Postgres' last result. */
type Shown = Pick<TemplateQuery, "columns" | "rows" | "cut" | "limit" | "took_ms">;

/** An answer as a plain table, and what was cut. */
function Rows({ answer }: { answer: Shown }) {
  const n = answer.rows.length;
  const cut = answer.cut === "rows" ? `, the first ${answer.limit}: there are more` : answer.cut === "bytes" ? ", up to 1 MiB of output: there are more" : "";
  return (
    <section className={`${panel} overflow-hidden`}>
      {n === 0 ? (
        <p className="px-5 py-4 text-[13px] text-muted">No rows.</p>
      ) : (
        <div className="max-h-[36rem] overflow-auto">
          <table className="w-full border-collapse font-mono text-[12.5px]">
            <thead className="sticky top-0 bg-panel">
              <tr className="border-b border-line">
                {answer.columns.map((c) => (
                  <th key={c} scope="col" className="whitespace-nowrap px-3 py-2 text-left font-normal text-muted">
                    {c}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {answer.rows.map((r, i) => (
                <tr key={i} className="border-b border-line last:border-0">
                  {r.map((v, j) => {
                    const s = cell(v);
                    return (
                      <td key={j} title={s ?? undefined} className="max-w-[28rem] truncate px-3 py-1.5 align-top">
                        {s === null ? <span className="text-subtle">NULL</span> : s}
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {n > 0 && (
        <p className="border-t border-line px-3 py-2 text-[12px] text-subtle">
          {n} {n === 1 ? "row" : "rows"}
          {cut} · {answer.took_ms} ms
        </p>
      )}
    </section>
  );
}
