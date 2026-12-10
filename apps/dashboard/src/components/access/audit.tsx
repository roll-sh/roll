import { ChevronRight, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { accessApi, ACTIONS, auditDays, auditWhat, auditWho, decidedByText, namedId, productName, type AuditEvent, type AuditFilter } from "@/lib/access-api";
import { accountsApi } from "@/lib/accounts-api";
import { btn, Connecting, EmptyPanel, ErrorNote, input } from "../ui";
import { AccessShell, relative } from "./shell";
import { Sinks } from "./sinks";

const PAGE = 100;

type Named = { id: string; names: (string | null | undefined)[] };

/**
 * `/dashboard/access/audit`: every request a token made, every MCP tool call and every change a
 * signed-in person made, newest first, with the decision, the resource, and the arguments as
 * stored (secrets redacted). Tokens and people are picked by name (or id), and a day range.
 */
export function Audit({ grant, product, resource }: { grant?: string; product?: string; resource?: string }) {
  const [filter, setFilter] = useState<Omit<AuditFilter, "grant" | "user">>({ product, resource });
  const [tokenText, setTokenText] = useState(grant ?? "");
  const [personText, setPersonText] = useState("");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  // What names resolve against: the tokens and connections, and the people (an admin's: others see none).
  const [tokens, setTokens] = useState<Named[]>([]);
  const [people, setPeople] = useState<Named[]>([]);
  // The newest page, refreshed every 15 s, and the older pages asked for, kept apart: a refresh
  // never takes away what was paged back to (as a service's deployments keep theirs).
  const [newest, setNewest] = useState<AuditEvent[] | null>(null);
  const [older, setOlder] = useState<AuditEvent[]>([]);
  const [more, setMore] = useState(false);
  const [olderMore, setOlderMore] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // A token's name is looked up on the server as it's typed (the list pages; it's never read whole).
  useEffect(() => {
    const t = tokenText.trim();
    if (!t) return;
    const timer = setTimeout(() => {
      accessApi.tokens({ q: t, limit: 50 }).then(
        (page) => setTokens(page.tokens.map((g) => ({ id: g.id, names: [g.name] }))),
        () => {},
      );
    }, 250);
    return () => clearTimeout(timer);
  }, [tokenText]);
  useEffect(() => {
    accountsApi.users().then(
      (list) => setPeople(list.map((u) => ({ id: u.id, names: [u.handle, u.name, u.email] }))),
      () => {},
    );
  }, []);
  const token = namedId(tokenText, tokens, "token");
  const person = namedId(personText, people, "person");
  const problem = token.problem ?? person.problem ?? null;
  const { since, before: until } = auditDays(from, to);
  const query = useMemo<AuditFilter>(() => ({ ...filter, grant: token.id, user: person.id, since, before: until }), [filter, token.id, person.id, since, until]);

  const load = useCallback(async () => {
    // A name that matches nothing narrows to nothing, rather than showing every row.
    if (problem) {
      setNewest([]);
      setMore(false);
      return;
    }
    try {
      const page = await accessApi.audit({ ...query, limit: PAGE });
      setNewest(page);
      setMore(page.length === PAGE);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [query, problem]);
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
    return [...newest, ...older.filter((e) => !fresh.has(e.id))].sort((a, b) => b.at - a.at);
  }, [newest, older]);
  const loadOlder = async () => {
    const before = events?.[events.length - 1]?.at;
    if (before === undefined) return;
    try {
      const page = await accessApi.audit({ ...query, before, limit: PAGE });
      setOlder((o) => [...o, ...page]);
      setOlderMore(page.length === PAGE);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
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
      const blob = await accessApi.auditExport({ ...query, limit: 1000 }, format);
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `roll-audit.${format}`;
      a.click();
      URL.revokeObjectURL(url);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  const set = (k: keyof typeof filter) => (e: { target: { value: string } }) => setFilter((f) => ({ ...f, [k]: e.target.value || undefined }));
  return (
    <AccessShell tab="audit">
      <div className="space-y-4">
        <Sinks />
        <div className="flex flex-wrap gap-2">
          <input value={tokenText} onChange={(e) => setTokenText(e.target.value)} list="audit-tokens" placeholder="Token (name or id)" aria-label="Token" className={`${input} w-44`} />
          <datalist id="audit-tokens">
            {tokens.map((t) => (
              <option key={t.id} value={t.names[0] ?? t.id} />
            ))}
          </datalist>
          <input value={personText} onChange={(e) => setPersonText(e.target.value)} list="audit-people" placeholder="Person (handle or email)" aria-label="Person" className={`${input} w-44`} />
          <datalist id="audit-people">
            {people.map((p) => (
              <option key={p.id} value={p.names[0] ?? p.id} />
            ))}
          </datalist>
          <input value={filter.product ?? ""} onChange={set("product")} placeholder="Product" className={`${input} w-32`} />
          <input value={filter.resource ?? ""} onChange={set("resource")} placeholder="Resource (who touched it)" className={`${input} w-52 font-mono text-[12px]`} />
          <select value={filter.action ?? ""} onChange={set("action")} className={input} aria-label="Action">
            <option value="">Any action</option>
            {ACTIONS.map((a) => (
              <option key={a} value={a}>
                {a}
              </option>
            ))}
          </select>
          <select value={filter.decision ?? ""} onChange={set("decision")} className={input} aria-label="Decision">
            <option value="">Any decision</option>
            <option value="allow">Allowed</option>
            <option value="ask">Asked</option>
            <option value="ask (flow guard)">Asked by the flow guard</option>
            <option value="ask (unusual)">Asked as unusual</option>
            <option value="deny">Denied</option>
          </select>
          <select value={filter.source ?? ""} onChange={set("source")} className={input} aria-label="Which calls">
            <option value="">Everything</option>
            <option value="mcp">MCP tool calls</option>
            <option value="api">API requests</option>
            <option value="session">People's changes</option>
            <option value="product">Products' events</option>
            <option value="access">Changes to tokens and access</option>
            <option value="accounts">Sign-ins and accounts</option>
            <option value="gateway">Sign-ins to MCP servers</option>
          </select>
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            From
            <input type="date" value={from} max={to || undefined} onChange={(e) => setFrom(e.target.value)} className={`${input} font-mono text-[12px]`} />
          </label>
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            to
            <input type="date" value={to} min={from || undefined} onChange={(e) => setTo(e.target.value)} className={`${input} font-mono text-[12px]`} />
          </label>
          {filter.connection && (
            <button
              onClick={() => setFilter((f) => ({ ...f, connection: undefined }))}
              className={`${input} flex items-center gap-1.5 font-mono text-[12px]`}
              title="Showing one MCP connection's calls: clear"
            >
              {filter.connection}
              <X className="size-3.5 text-subtle" strokeWidth={1.5} />
            </button>
          )}
          <button onClick={() => void download("csv")} className={`${btn} ml-auto`} title="The newest 1,000 matching events, a row each, for a spreadsheet">
            Export CSV
          </button>
          <button onClick={() => void download("jsonl")} className={btn} title="The newest 1,000 matching events, one JSON object per line, for a log tool">
            JSON lines
          </button>
        </div>
        {problem && <p className="text-[12px] text-muted">{problem}.</p>}
        <ErrorNote error={error} />
        {events === null ? (
          !error && <Connecting />
        ) : events.length === 0 ? (
          <EmptyPanel>
            <h2 className="text-[15px] font-medium">Nothing yet</h2>
            <p className="max-w-md text-[13px] text-muted">Requests made with tokens, every MCP tool call and what people change signed in appear here, kept for 90 days.</p>
          </EmptyPanel>
        ) : (
          <div className="overflow-hidden rounded-xl border border-line bg-panel">
            <ul className="divide-y divide-line">
              {events.map((e) => (
                <Row
                  key={e.id}
                  e={e}
                  onResource={(resource) => {
                    setFilter((f) => ({ ...f, resource }));
                    setTokenText("");
                  }}
                  // The client sends its connection id back, so another token could send this one:
                  // one session is this connection by this token.
                  onConnection={(connection) => {
                    setFilter({ connection });
                    setTokenText(e.grant_id ?? "");
                    setPersonText("");
                  }}
                />
              ))}
            </ul>
            {(older.length ? olderMore : more) && (
              <div className="border-t border-line p-3">
                <button onClick={() => void loadOlder()} className={btn}>
                  Older
                </button>
              </div>
            )}
          </div>
        )}
      </div>
    </AccessShell>
  );
}

const DECISION: Record<string, string> = { allow: "text-muted", sign_in: "text-muted", ask: "text-accent", "ask (flow guard)": "text-accent", "ask (unusual)": "text-accent", deny: "text-danger", revoke: "text-danger", revoke_client: "text-danger" };

function Row({ e, onResource, onConnection }: { e: AuditEvent; onResource: (resource: string) => void; onConnection: (connection: string) => void }) {
  const [open, setOpen] = useState(false);
  const what = auditWhat(e);
  const who = auditWho(e);
  const resource = `${e.product ? productName(e.product) : ""} ${e.resource_handle ?? e.resource ?? ""}`.trim();
  return (
    <li>
      <button onClick={() => setOpen((o) => !o)} aria-expanded={open} className="flex w-full items-center gap-3 px-4 py-2 text-left text-[12px] hover:bg-fg/[0.02] max-sm:flex-wrap max-sm:gap-y-0.5">
        <ChevronRight className={`size-3.5 shrink-0 text-subtle transition-transform duration-150 ${open ? "rotate-90" : ""}`} />
        <span className="w-16 shrink-0 text-subtle">{relative(e.at)}</span>
        <span className={`w-24 shrink-0 truncate ${DECISION[e.decision] ?? "text-subtle"}`} title={e.decision}>{e.rule?.kind === "never" ? "deny (policy)" : e.decision}</span>
        <span title={who} className="w-28 shrink-0 truncate max-sm:w-auto max-sm:min-w-0 max-sm:flex-1 max-sm:shrink">{who}</span>
        {/* On a phone the action takes a line of its own under the row: the fixed columns left it none. */}
        <span title={what} className="min-w-0 flex-1 truncate font-mono text-[11px] max-sm:order-last max-sm:basis-full max-sm:pl-[1.625rem]">{what}</span>
        <span title={resource || undefined} className="hidden w-40 shrink-0 truncate text-muted sm:block">
          {resource}
        </span>
        <span className={`w-10 shrink-0 text-right font-mono ${e.status >= 400 ? "text-danger" : "text-subtle"}`}>{e.status}</span>
      </button>
      {open && (
        <div className="rise space-y-2 px-11 pb-3 text-[12px] text-muted">
          <p className="font-mono text-[11px]">
            {e.method} {e.route} · {e.action ?? "—"} · {e.source} · {e.duration_ms} ms{e.ip ? ` · ${e.ip}` : ""}
            {e.client && (
              <>
                {" · says it's "}
                <bdi>{e.client}</bdi>
              </>
            )}
            {e.approval ? ` · approval ${e.approval}` : ""} · {new Date(e.at).toISOString()}
            {e.resource && (
              <>
                {" · "}
                <button onClick={() => onResource(e.resource!)} className="text-accent hover:underline">
                  who else touched {e.resource}
                </button>
              </>
            )}
            {e.connection && (
              <>
                {" · "}
                <button onClick={() => onConnection(e.connection!)} className="text-accent hover:underline" title={e.connection}>
                  this session's actions
                </button>
              </>
            )}
          </p>
          {e.rule && (
            <p title={e.rule.kind === "rule" ? `index ${e.rule.index} · rules ${e.rule.hash}` : undefined}>
              {decidedByText(e.rule)}
            </p>
          )}
          {e.args !== null && e.args !== undefined && (
            <pre className="max-h-48 overflow-auto rounded-lg border border-line bg-bg p-2.5 font-mono text-[11px]">{JSON.stringify(e.args, null, 2)}</pre>
          )}
        </div>
      )}
    </li>
  );
}
