import { Play } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { appsApi, type ServiceTemplate, type TemplateQuery, type TemplateTable } from "@/lib/apps-api";
import { input, LoadError, Panel, panel, primary } from "../ui";
import { SkeletonLines } from "../loading";
import { message } from "./shared";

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

/** A value as the table shows it: MySQL's strings as they are, MongoDB's others as JSON; null is null. */
export function cell(v: unknown): string | null {
  if (v === null || v === undefined) return null;
  return typeof v === "string" ? v : JSON.stringify(v);
}

/**
 * A template database's rows without a client (Railway's Data tab, Heroku's Dataclips): its tables
 * or collections, each opening on its first rows, and a box for one read of your own. RabbitMQ
 * lists its queues. Every read runs in the live instance, woken for it as a shell's is, and says so
 * (docs/apps/README.md, "Data tab").
 */
export function DataTab({ service, env, template }: { service: string; env: string; template: ServiceTemplate }) {
  const [tables, setTables] = useState<{ list: TemplateTable[]; cut: boolean } | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [opened, setOpened] = useState<string | null>(null);
  const [answer, setAnswer] = useState<TemplateQuery | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  // Only the last read's answer shows (one table opened after another).
  const last = useRef(0);
  const load = () =>
    appsApi.templateTables(service, env).then(
      (t) => {
        setTables({ list: t.tables, cut: t.cut });
        setFailed(null);
      },
      (e: unknown) => setFailed(message(e)),
    );
  useEffect(() => {
    void load();
  }, [service, env]);
  const run = async (q: string, limit: number) => {
    const n = ++last.current;
    setRunning(true);
    setError(null);
    try {
      const a = await appsApi.templateQuery(service, env, q, limit);
      if (n === last.current) setAnswer(a);
    } catch (e) {
      if (n === last.current) {
        setAnswer(null);
        setError(message(e));
      }
    } finally {
      if (n === last.current) setRunning(false);
    }
  };
  const open = (t: TemplateTable) => {
    const q = firstRows(template, t);
    setOpened(`${t.database}/${t.name}`);
    setQuery(q);
    void run(q, FIRST);
  };
  const several = new Set(tables?.list.map((t) => t.database)).size > 1;
  const what = template === "mysql" ? "Tables" : template === "mongodb" ? "Collections" : "Queues";

  if (failed && !tables) return <Panel title={what}><LoadError what={what.toLowerCase()} error={failed} onRetry={() => void load()} /></Panel>;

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
      </Panel>
      <div className="min-w-0 space-y-4">
        <form
          className={`${panel} p-3`}
          onSubmit={(e) => {
            e.preventDefault();
            if (query.trim()) void run(query, MOST);
          }}
        >
          <textarea
            className={`${input} min-h-20 w-full resize-y font-mono text-[12.5px]`}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && query.trim()) {
                e.preventDefault();
                void run(query, MOST);
              }
            }}
            placeholder={template === "mysql" ? "SELECT * FROM users WHERE id = 1" : '{"find": "users", "filter": {"active": true}}'}
            spellCheck={false}
            aria-label="Query"
          />
          <div className="mt-2 flex flex-wrap items-center gap-3">
            <span className="text-[12px] text-subtle">{template === "mysql" ? "One statement that reads" : "A find or an aggregate"}, run read-only in the instance (woken if it&apos;s asleep, as opening this tab wakes it); at most {MOST} rows.</span>
            <button type="submit" className={`${primary} ml-auto`} disabled={running || !query.trim()}>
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

/** An answer as a plain table, and what was cut. */
function Rows({ answer }: { answer: TemplateQuery }) {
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
