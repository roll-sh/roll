import { ChevronRight, Plug, ShieldCheck } from "lucide-react";
import { Suspense, useEffect, useState, type KeyboardEvent, type ReactNode } from "react";
import {
  accessApi,
  CLIENT_NAMES,
  CLIENT_TOOL_LIMIT,
  CLIENT_WHERE,
  CLIENTS,
  installLink,
  describeRule,
  expiringSoon,
  tokenSearch,
  ACTIVE_TOKENS,
  type TokenPage,
  type TokenState,
  mcpConfig,
  byConcern,
  FIX_LABEL,
  SUSPENDED_WHY,
  sponsorOf,
  type Checkup,
  type Activity,
  type Alert,
  describeAlert,
  productName,
  withToolsets,
  APPROVABLE,
  FLOW_ACTABLE,
  FLOW_GUARD_ACTS,
  ACTIONS,
  describeApprovalRule,
  describeAskRule,
  describeNever,
  PRODUCTS,
  type ApprovalRule,
  type AskRule,
  type Never,
  type Action,
  KEEP_OLD,
  startsLater,
  toolsetCost,
  areasOf,
  pickArea,
  productPicked,
  type ToolsetCosts,
  mcpUrl,
  reach,
  statusOf,
  type Catalog,
  type Grant,
  type Policy,
  type FlowGuard,
  type Unusual,
  type McpClient,
  type Rule,
} from "@/lib/access-api";
import { useWorkspace } from "@/lib/workspace-store";
import { Link } from "../link";
import { btn, Connecting, CopyButton, danger, EmptyPanel, enterSubmits, ErrorNote, input, Panel, primary, useCopy } from "../ui";
import { PolicyReview, type PendingEdit } from "./policy-review";
import { WhatWouldChange } from "./what-would-change";
import { MachineClients } from "./machine-clients";
import { McpServers } from "./mcp-servers";
import { WhoCan } from "./who-can";
import { AccessShell, relative, usePoll } from "./shell";
import { onDemand, useWarm } from "../on-demand";

// A grant's rules editor opens on Edit, the enterprise panel is an operator's at the page's foot:
// their code (and accounts' client) loads once the page is idle or when first shown.
const Builder = onDemand(() => import("./builder").then((m) => m.Builder));
const EnterprisePanel = onDemand(() => import("./enterprise").then((m) => m.EnterprisePanel));
const LATER = [Builder, EnterprisePanel];

/** `/dashboard/access`: how to connect a client, and every token and connection with what it may do. */
export function AccessOverview() {
  useWarm(LATER, true);
  // The list pages and searches on the server; only the page shown is polled.
  const [typed, setTyped] = useState("");
  const search = useSettled(typed.trim());
  const [cursors, setCursors] = useState<string[]>([]);
  const after = cursors.at(-1);
  const { data: page, error, refresh } = usePoll(() => accessApi.tokens({ ...tokenSearch(search), status: ACTIVE, after }), 10_000, `${search}\n${after ?? ""}`);
  const { data: me } = usePoll(() => accessApi.me(), 60_000);
  const { data: checkup, refresh: recheck } = usePoll(() => accessApi.checkup(), 60_000);
  const { data: activity } = usePoll(() => accessApi.activity().catch(() => null), 60_000);
  const { data: alerts } = usePoll(() => accessApi.latestAlerts().catch(() => null), 60_000);
  // Machine clients: every one for the operator, a person's own for them (a token is refused: the
  // panel stays hidden). Their grants are listed with them, not among the tokens.
  const { data: machines, refresh: remachine } = usePoll(() => accessApi.machineClients().catch(() => null), 30_000);
  const machineGrants = new Set((machines ?? []).map((c) => c.grant.id));
  return (
    <AccessShell tab="overview">
      <div className="space-y-6">
        {me?.locked === false && (
          <p className="rounded-lg border border-line bg-panel px-4 py-3 text-[13px] text-muted">
            This daemon is open (no <code className="font-mono">ROLL_ADMIN_TOKEN</code>): tokens keep well-behaved clients to their
            rules, but anything on this machine can call the API as the operator. Set <code className="font-mono">ROLL_ADMIN_TOKEN</code>{" "}
            for tokens to protect anything.
          </p>
        )}
        <ConnectPanel />
        <McpServers admin={me?.kind === "operator"} />
        {me?.kind === "operator" && <PolicyPanel removesGuardrails={!me.user} />}
        {me?.kind === "user" && (
          <p className="text-[12px] text-muted">
            Your tokens and connections act as you: they reach what your account does (roll code, agents, your projects and your search clusters), never
            more, and their approvals come to you.
          </p>
        )}
        <ErrorNote error={error} />
        {checkup && checkup.tokens.length > 0 && (
          <Attention
            list={checkup.tokens}
            computedAt={checkup.computed_at}
            refresh={async () => {
              await Promise.all([refresh(), recheck()]);
            }}
          />
        )}
        {activity && activity.calls > 0 && <AgentActivity activity={activity} />}
        {alerts && alerts.length > 0 && <Alerts list={alerts} />}
        {page === null ? (
          !error && <Connecting />
        ) : (
          <Grants
            page={{ ...page, tokens: page.tokens.filter((g) => !machineGrants.has(g.id)) }}
            typed={typed}
            search={search}
            onSearch={(t) => {
              setTyped(t);
              setCursors([]);
            }}
            pageNo={cursors.length + 1}
            newer={cursors.length > 0 ? () => setCursors((c) => c.slice(0, -1)) : undefined}
            older={page.next ? () => setCursors((c) => [...c, page.next as string]) : undefined}
            refresh={refresh}
          />
        )}
        {machines && (
          <MachineClients
            clients={machines}
            refresh={async () => {
              await Promise.all([refresh(), remachine()]);
            }}
          />
        )}
        {me?.kind === "operator" && <WhoCan />}
        {me?.kind === "operator" && (
          <Suspense fallback={null}>
            <EnterprisePanel />
          </Suspense>
        )}
        <Workloads />
      </div>
    </AccessShell>
  );
}

/** One client at a time: its config with the server's address, OAuth first. */
export function ConnectPanel({ token }: { token?: string }) {
  const [client, setClient] = useState<McpClient>("claude-code");
  const { copied, copy } = useCopy();
  // Toolsets: only some products' tools, so the agent's context isn't spent on the rest.
  const [products, setProducts] = useState<string[]>([]);
  const [picked, setPicked] = useState<string[]>([]);
  const [readonly, setReadonly] = useState(false);
  // Search mode from the first render, and whether or not the counts below arrive.
  const [search, setSearch] = useState(true);
  const [lockdown, setLockdown] = useState(false);
  const [costs, setCosts] = useState<ToolsetCosts>({ products: [] });
  useEffect(() => {
    accessApi
      .catalog()
      .then((c) => setProducts(c.products.filter((p) => p !== "access")))
      .catch(() => {});
    accessApi
      .toolsetCosts()
      .then(setCosts)
      .catch(() => {});
  }, []);
  const cost = toolsetCost(costs.products, picked, readonly, search ? costs.search : undefined, costs.areas);
  const limit = CLIENT_TOOL_LIMIT[client];
  // Every client starts in search mode (a tool that finds the others and tools that run them),
  // whenever the client is picked: the whole list costs an agent tens of thousands of tokens of
  // its context before it does anything. The checkbox still turns it off.
  useEffect(() => setSearch(true), [client]);
  const over = limit && cost.tools > limit.tools;
  const url = withToolsets(mcpUrl(), picked, { readonly, search, lockdown });
  const cfg = mcpConfig(client, url, token);
  // One click for the clients that take a link, only without a token (OAuth signs it in).
  const install = token ? null : installLink(client, url);
  return (
    <Panel
      title={
        <span className="flex items-center gap-2">
          <Plug className="size-4 text-muted" /> Connect an MCP client
        </span>
      }
      aside={
        <span className="flex min-w-0 items-center gap-1 rounded-lg border border-line bg-bg px-2 py-1">
          <code title={url} className="truncate font-mono text-[11px] text-muted">{url}</code>
          <CopyButton id="url" text={url} copied={copied} onCopy={copy} />
        </span>
      }
    >
      <div className="flex gap-1 overflow-x-auto scroll-fade-x border-b border-line px-3 [scrollbar-width:none]" role="tablist">
        {CLIENTS.map((c) => (
          <button
            key={c}
            role="tab"
            aria-selected={c === client}
            onClick={() => setClient(c)}
            className={`-mb-px shrink-0 border-b px-2.5 py-2 text-[12px] transition-colors duration-150 ${
              c === client ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"
            }`}
          >
            {CLIENT_NAMES[c]}
          </button>
        ))}
      </div>
      <div className="space-y-3 p-5">
        {products.length > 0 && (
          <div className="space-y-1.5">
            <p className="text-[12px] text-subtle">
              {search
                ? `Search finds ${picked.length ? "these products' tools only" : "every product's tools"}.`
                : `Tools for ${picked.length ? "these products only" : "every product"}: each product's tools take part of the agent's context, so pick the ones it needs.`}
            </p>
            <div className="flex flex-wrap gap-1.5">
              {products.map((p) => {
                const on = productPicked(picked, p);
                return (
                  <button
                    key={p}
                    type="button"
                    aria-pressed={on}
                    onClick={() => setPicked(on ? picked.filter((x) => x !== p && !x.startsWith(`${p}.`)) : [...picked, p])}
                    className={`min-h-6 rounded-full border px-2.5 py-0.5 text-[12px] transition-colors duration-150 ${on ? "border-fg text-fg" : "border-line text-muted hover:border-line-2"}`}
                  >
                    {productName(p)}
                  </button>
                );
              })}
            </div>
            {/* A product too big for some clients on its own (apps) splits into areas: all of it, or the ones the agent works in. */}
            {products
              .filter((p) => productPicked(picked, p) && areasOf(costs, p).length > 0)
              .map((p) => (
                <div key={p} className="flex flex-wrap items-center gap-1.5" role="group" aria-label={`${productName(p)} areas`}>
                  <span className="text-[12px] text-subtle">{productName(p)}:</span>
                  {[null, ...areasOf(costs, p)].map((a) => {
                    const on = a === null ? picked.includes(p) : picked.includes(`${p}.${a}`);
                    return (
                      <button
                        key={a ?? "all"}
                        type="button"
                        aria-pressed={on}
                        onClick={() => setPicked(pickArea(picked, p, a))}
                        className={`min-h-6 rounded-full border px-2.5 py-0.5 text-[12px] transition-colors duration-150 ${on ? "border-fg text-fg" : "border-line text-muted hover:border-line-2"}`}
                      >
                        {a === null ? "All" : a[0].toUpperCase() + a.slice(1)}
                      </button>
                    );
                  })}
                </div>
              ))}
          </div>
        )}
        {costs.products.length > 0 && (
          <p className={`text-[12px] ${over ? "text-danger" : "text-subtle"}`} role={over ? "alert" : undefined}>
            {cost.tools} tools · ~{cost.tokens.toLocaleString("en")} tokens of the agent's context before it does anything
            {over && limit ? `. ${limit.note}: pick the products it needs${costs.search && !search ? ", or turn on search" : ""}.` : ""}
          </p>
        )}
        <label className="flex items-center gap-2 text-[12px] text-muted">
          <input type="checkbox" checked={search} onChange={(e) => setSearch(e.target.checked)} className="accent-accent" />
          Search: the client gets a tool that finds the others and tools that run them, instead of every tool
        </label>
        <label className="flex items-center gap-2 text-[12px] text-muted">
          <input type="checkbox" checked={readonly} onChange={(e) => setReadonly(e.target.checked)} className="accent-accent" />
          Read-only: the client sees and runs only tools that read, whatever its token allows
        </label>
        <label className="flex items-center gap-2 text-[12px] text-muted">
          <input type="checkbox" checked={lockdown} onChange={(e) => setLockdown(e.target.checked)} className="accent-accent" />
          Lockdown: what people who can't push to a repo wrote (issues anyone opened, pull requests from forks) never reaches the agent
        </label>
        <p className="text-[13px] text-muted">{CLIENT_WHERE[client]}</p>
        <div className="relative rounded-lg border border-line bg-bg">
          <pre className="whitespace-pre-wrap [overflow-wrap:anywhere] p-3 pr-10 font-mono text-[12px] leading-relaxed">{cfg.text}</pre>
          <span className="absolute top-2 right-2">
            <CopyButton id={`cfg-${client}`} text={cfg.text} copied={copied} onCopy={copy} />
          </span>
        </div>
        {install && (
          <a href={install.href} className={`${primary} inline-flex`}>
            {install.label}
          </a>
        )}
        {!token && (
          <p className="text-[12px] text-subtle">
            With OAuth you choose what the client may do when it connects, and can narrow or revoke it here. For CI or a client
            without OAuth, <Link href="/dashboard/access/new" className="text-accent hover:underline">make a token</Link> and send it as{" "}
            <code className="font-mono">Authorization: Bearer</code>.
          </p>
        )}
      </div>
    </Panel>
  );
}

/**
 * The checkup: tokens that need attention, why, and the fix (Google's security checkup, GitHub's
 * security overview). Revoking an unused token is right here; the others are on its page.
 */
function Attention({ list, computedAt, refresh }: { list: Checkup[]; computedAt: number | null; refresh: () => Promise<void> }) {
  const [error, setError] = useState<string | null>(null);
  const [all, setAll] = useState(false);
  const shown = byConcern(list).slice(0, all ? undefined : 8);
  const revoke = async (id: string) => {
    setError(null);
    try {
      await accessApi.revoke(id);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <Panel title={`Needs attention (${list.length})`}>
      <ul className="divide-y divide-line">
        {shown.map((c) => (
          <li key={c.grant.id} className="space-y-1 px-5 py-3 text-[12px]">
            <Link href={`/dashboard/access/tokens/${encodeURIComponent(c.grant.id)}`} className="text-[13px] font-medium hover:underline">
              {c.grant.name}
            </Link>
            {c.findings.map((f) => (
              <div key={f.kind} className="flex flex-wrap items-center gap-2">
                <span className="min-w-0 flex-1 text-muted">
                  {f.why[0].toUpperCase() + f.why.slice(1)}.
                  {/* The hourly scan's finding: say when it looked. */}
                  {f.kind === "narrower" && computedAt !== null && (
                    <span title={new Date(computedAt).toLocaleString()}>
                      {" "}
                      As of <span className="font-mono">{new Date(computedAt).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}</span>.
                    </span>
                  )}
                </span>
                {f.fix === "revoke" ? (
                  <button onClick={() => void revoke(c.grant.id)} className={btn}>
                    {FIX_LABEL[f.fix]}
                  </button>
                ) : (
                  <Link href={`/dashboard/access/tokens/${encodeURIComponent(c.grant.id)}${f.fix === "expire" || f.fix === "limit_addresses" || f.fix === "limit_rate" ? "#limits" : ""}`} className={btn}>
                    {FIX_LABEL[f.fix]}
                  </Link>
                )}
              </div>
            ))}
          </li>
        ))}
      </ul>
      {list.length > shown.length && (
        <button onClick={() => setAll(true)} className="block w-full border-t border-line px-5 py-2 text-left text-[12px] text-accent hover:underline">
          {list.length - shown.length} more
        </button>
      )}
      {error && (
        <div className="px-5 pb-3">
          <ErrorNote error={error} />
        </div>
      )}
    </Panel>
  );
}

/**
 * How agents used the MCP server lately (`GET /v1/access/activity`), as Cloudflare's and Stripe's
 * MCP dashboards show it: the busiest tools with what was refused or failed and how slow they were
 * (the 95th percentile).
 * A person's are their own connections'.
 */
function AgentActivity({ activity }: { activity: Activity }) {
  const [all, setAll] = useState(false);
  const shown = activity.tools.slice(0, all ? undefined : 8);
  const refused = activity.tools.reduce((n, t) => n + t.denied, 0);
  const failed = activity.tools.reduce((n, t) => n + t.failed, 0);
  return (
    <Panel title={`Agent activity (${activity.days_asked} days)`}>
      <p className="px-5 pt-3 text-[12px] text-muted">
        <span className="font-mono text-fg">{activity.calls.toLocaleString()}</span> tool calls from {activity.connections.length}{" "}
        {activity.connections.length === 1 ? "connection" : "connections"}
        {refused > 0 && (
          <>
            , <span className="font-mono text-fg">{refused.toLocaleString()}</span> refused
          </>
        )}
        {failed > 0 && (
          <>
            , <span className="font-mono text-fg">{failed.toLocaleString()}</span> failed
          </>
        )}
        .
      </p>
      <div className="scroll-fade-x overflow-x-auto px-5 py-3">
        <table className="w-full text-[12px]">
          <thead className="text-left text-muted">
            <tr>
              <th className="py-1 pr-3 font-normal">Tool</th>
              <th className="py-1 pr-3 text-right font-normal">Calls</th>
              <th className="py-1 pr-3 text-right font-normal">Refused</th>
              <th className="py-1 pr-3 text-right font-normal">Failed</th>
              <th className="py-1 pr-3 text-right font-normal">p95</th>
              <th className="py-1 text-right font-normal">Last</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-line">
            {shown.map((t) => (
              <tr key={t.tool}>
                <td className="max-w-[220px] truncate py-1.5 pr-3 font-mono">{t.tool}</td>
                <td className="py-1.5 pr-3 text-right font-mono">{t.calls.toLocaleString()}</td>
                <td className="py-1.5 pr-3 text-right font-mono text-muted">{t.denied || ""}</td>
                <td className="py-1.5 pr-3 text-right font-mono text-muted">{t.failed || ""}</td>
                <td className="py-1.5 pr-3 text-right font-mono text-muted">{t.p95_ms ?? t.avg_ms} ms</td>
                <td className="py-1.5 text-right text-muted">{relative(t.last_at)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {activity.tools.length > shown.length && (
        <button onClick={() => setAll(true)} className="block w-full border-t border-line px-5 py-2 text-left text-[12px] text-accent hover:underline">
          {activity.tools.length - shown.length} more tools
        </button>
      )}
    </Panel>
  );
}

/**
 * What roll alerted the operator about lately (`GET /v1/access/alerts`, the feed an agent hears as
 * `access.alert`): a failing tool, a decoy used, leaked tokens revoked, the checkup's news. Newest
 * first; an alert about a token links to it. A person sees those about their own tokens.
 */
function Alerts({ list }: { list: Alert[] }) {
  const [all, setAll] = useState(false);
  const shown = list.slice(0, all ? undefined : 5);
  return (
    <Panel title="Alerts">
      <ul className="divide-y divide-line">
        {shown.map((a) => {
          const { text, grant } = describeAlert(a);
          return (
            <li key={a.seq} className="flex flex-wrap items-baseline gap-x-3 gap-y-1 px-5 py-2.5 text-[12px]">
              <span className="min-w-0 flex-1">{text}</span>
              {grant && (
                <Link href={`/dashboard/access/tokens/${encodeURIComponent(grant)}`} className="text-accent hover:underline">
                  Open token
                </Link>
              )}
              <span className="text-muted">{relative(a.at)}</span>
            </li>
          );
        })}
      </ul>
      {list.length > shown.length && (
        <button onClick={() => setAll(true)} className="block w-full border-t border-line px-5 py-2 text-left text-[12px] text-accent hover:underline">
          {list.length - shown.length} more
        </button>
      )}
    </Panel>
  );
}

/** The token list's states: what the panel lists, and what its fold keeps. */
const ACTIVE = ACTIVE_TOKENS;
const OLD: TokenState[] = ["revoked", "expired"];

/** `value` once it has stopped changing for `ms`: a search is asked of the server as typing pauses. */
function useSettled(value: string, ms = 250): string {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setSettled(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return settled;
}

/** Newer and older pages of a list the server pages. */
function Pager({ newer, older }: { newer?: () => void; older?: () => void }) {
  if (!newer && !older) return null;
  return (
    <div className="flex items-center justify-end gap-2 border-t border-line px-5 py-2.5">
      <button onClick={newer} disabled={!newer} className={`${btn} h-7 px-2.5 text-[12px]`}>
        Newer
      </button>
      <button onClick={older} disabled={!older} className={`${btn} h-7 px-2.5 text-[12px]`}>
        Older
      </button>
    </div>
  );
}

function Grants(props: {
  page: TokenPage;
  typed: string;
  search: string;
  onSearch: (typed: string) => void;
  pageNo: number;
  newer?: () => void;
  older?: () => void;
  refresh: () => Promise<void>;
}) {
  const { page, typed, search, onSearch, pageNo, newer, older, refresh } = props;
  const live = page.tokens;
  const [showOld, setShowOld] = useState(false);
  // Nothing live on the first page of everything: whether anything was ever made, asked once.
  const empty = live.length === 0 && !typed && pageNo === 1;
  const [anyOld, setAnyOld] = useState<boolean | null>(null);
  useEffect(() => {
    if (empty) void accessApi.tokens({ status: OLD, limit: 1 }).then((p) => setAnyOld(p.tokens.length > 0), () => setAnyOld(false));
  }, [empty]);
  if (empty && anyOld === false) {
    return (
      <EmptyPanel>
        <ShieldCheck className="size-6 text-muted" />
        <h2 className="text-[15px] font-medium">No tokens or connections yet</h2>
        <p className="max-w-md text-[13px] text-muted">
          A token gives an agent, a CI job or a script exactly what you choose: which products, which projects, which actions, and
          for how long. Connections from MCP clients show up here too.
        </p>
        <Link href="/dashboard/access/new" className={btn}>
          Make a token
        </Link>
      </EmptyPanel>
    );
  }
  const soon = expiringSoon(live);
  const paged = pageNo > 1 || !!older;
  return (
    <Panel title="Tokens and connections" aside={<span className="font-mono text-[12px] text-subtle">{paged ? `page ${pageNo}` : `${live.length} active`}</span>}>
      <div className="border-b border-line px-5 py-2.5">
        <input
          value={typed}
          onChange={(e) => onSearch(e.target.value)}
          placeholder="Search by name, id or hint, or paste a token to find it"
          aria-label="Search tokens"
          spellCheck={false}
          autoComplete="off"
          className={`${input} w-full text-[12px]`}
        />
        {typed && live.length === 0 && <p className="mt-2 text-[12px] text-subtle">No live token matches.</p>}
      </div>
      {soon.length > 0 && (
        <p className="border-b border-line px-5 py-2.5 text-[12px] text-muted">
          {soon.length === 1 ? "One expires" : `${soon.length} expire`} within a week:{" "}
          {soon.map((g, i) => (
            <span key={g.id}>
              {i > 0 && ", "}
              <b className="font-medium text-fg">{g.name}</b> {relative(g.expires_at)}
            </span>
          ))}
          . Edit one to give it longer, or let it go.
        </p>
      )}
      <ul className="divide-y divide-line">
        {live.map((g) => (
          <GrantRow key={g.id} g={g} refresh={refresh} />
        ))}
      </ul>
      <Pager newer={newer} older={older} />
      <div className="border-t border-line">
        <button onClick={() => setShowOld((s) => !s)} aria-expanded={showOld} className="flex w-full items-center gap-1.5 px-5 py-2.5 text-[12px] text-subtle hover:text-fg">
          <ChevronRight className={`size-3.5 transition-transform duration-150 ${showOld ? "rotate-90" : ""}`} />
          Revoked or expired
        </button>
        {showOld && <OldGrants key={search} search={search} />}
      </div>
    </Panel>
  );
}

/** The revoked and expired ones, a page at a time, searched as the list is: asked only while open. */
function OldGrants({ search }: { search: string }) {
  const [cursors, setCursors] = useState<string[]>([]);
  const after = cursors.at(-1);
  const { data, refresh } = usePoll(() => accessApi.tokens({ ...tokenSearch(search), status: OLD, after, limit: 100 }), 30_000, after ?? "");
  if (data === null) return null;
  if (data.tokens.length === 0) return <p className="border-t border-line px-5 py-2.5 text-[12px] text-subtle">None.</p>;
  const next = data.next;
  return (
    <>
      <ul className="divide-y divide-line border-t border-line">
        {data.tokens.map((g) => (
          <GrantRow key={g.id} g={g} refresh={refresh} />
        ))}
      </ul>
      <Pager newer={cursors.length > 0 ? () => setCursors((c) => c.slice(0, -1)) : undefined} older={next ? () => setCursors((c) => [...c, next]) : undefined} />
    </>
  );
}

/** Workload tokens live: each a workload's for minutes (a CI job that proved who it is), listed
 * apart from the tokens people make. Nothing shows when there are none. */
function Workloads() {
  const { data, refresh } = usePoll(() => accessApi.workloads({ status: ACTIVE }), 30_000);
  const live = data?.tokens ?? [];
  if (live.length === 0) return null;
  return (
    <Panel title="Workload tokens" aside={<span className="font-mono text-[12px] text-subtle">{data?.next ? `${live.length}+` : live.length} live</span>}>
      <p className="border-b border-line px-5 py-2.5 text-[12px] text-muted">
        Workloads that proved who they are (a CI job signing in to roll secrets) get a token for minutes, within their identity&apos;s
        scope. They can&apos;t be changed; revoke one to stop it now.
      </p>
      <ul className="divide-y divide-line">
        {live.map((g) => (
          <GrantRow key={g.id} g={g} refresh={refresh} />
        ))}
      </ul>
    </Panel>
  );
}

const REACH_TONE: Record<ReturnType<typeof reach>, string> = {
  "read only": "text-muted border-line",
  "can change things": "text-fg border-line-2",
  "can destroy or ship": "text-accent border-accent/40",
};

/** A token in a list (its name links to its page) or at the top of its own page. */
/** Who's looking, asked once for every row (a pending token's Approve and Deny, a sponsor's Confirm). */
let me: Promise<{ kind: string; user?: { id: string } }> | null = null;
const meOnce = () => (me ??= Promise.resolve().then(() => accessApi.me()).catch(() => ({ kind: "unknown" })));

export function GrantRow({ g, refresh, linked = true, kindLabel }: { g: Grant; refresh: () => Promise<void>; linked?: boolean; kindLabel?: string }) {
  const ws = useWorkspace();
  const projectName = (id: string) => ws.projects.find((p) => p.id === id)?.name ?? id;
  const [open, setOpen] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  const [secret, setSecret] = useState<string | null>(null);
  const { copied, copy } = useCopy();
  const status = statusOf(g);
  const r = reach(g);
  // A pending token: an admin decides it here (a person sees that it waits). Its sponsor confirms
  // it (an access review) and an admin names a sponsor (docs/permissions.md, "Sponsors").
  const [admin, setAdmin] = useState(false);
  const [sponsoring, setSponsoring] = useState(false);
  const [sponsorId, setSponsorId] = useState("");
  const [isSponsor, setIsSponsor] = useState(false);
  useEffect(() => {
    void meOnce().then((m) => {
      setAdmin(m.kind === "operator");
      setIsSponsor(!!g.sponsor && "user" in m && m.user?.id === g.sponsor);
    });
  }, [g.sponsor]);
  const sponsor = sponsorOf(g);
  // Suspend, resume, confirm and name a sponsor: each the grant as it is now, then the list again.
  const act = async (f: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
      setSponsoring(false);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const decide = async (approve: boolean) => {
    setBusy(true);
    setError(null);
    try {
      await (approve ? accessApi.approveToken(g.id) : accessApi.denyToken(g.id));
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  // A rotation can leave the old secret working for a while, so deployments switch first.
  const [keepOld, setKeepOld] = useState(0);
  const [kept, setKept] = useState(0);
  const [rotating, setRotating] = useState(false);
  const rotate = async () => {
    setBusy(true);
    setError(null);
    try {
      setSecret((await accessApi.rotate(g.id, keepOld)).token);
      setKept(keepOld);
      setRotating(false);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const revoke = async () => {
    setBusy(true);
    try {
      await accessApi.revoke(g.id);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      setConfirm(false);
    }
  };
  return (
    <li className={`px-5 py-3.5 ${status === "active" ? "" : "opacity-60"}`}>
      {/* On a phone the actions take their own line under the token, so the row never scrolls sideways. */}
      <div className="flex flex-wrap items-start gap-x-3 gap-y-2">
        <button onClick={() => setOpen((o) => !o)} className="inline-flex size-6 shrink-0 items-center justify-center text-subtle hover:text-fg" aria-expanded={open} aria-label={open ? "Hide rules" : "Show rules"}>
          <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
        </button>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            {linked ? (
              <Link title={g.name} href={`/dashboard/access/tokens/${encodeURIComponent(g.id)}`} className="block truncate text-[14px] leading-6 font-medium hover:underline">
                {g.name}
              </Link>
            ) : (
              <span title={g.name} className="truncate text-[14px] font-medium">{g.name}</span>
            )}
            <span className="rounded border border-line px-1.5 text-[11px] text-subtle">{kindLabel ?? (g.kind === "oauth" ? (g.client?.name ?? "OAuth") : g.kind)}</span>
            {g.pending && status === "active" && <span className="rounded border border-accent/50 px-1.5 text-[11px] text-accent">waits for an admin</span>}
            {g.suspended && status === "active" && (
              <span title={`${SUSPENDED_WHY[g.suspended.why] ?? g.suspended.why}${g.suspended.note ? `: ${g.suspended.note}` : ""}`} className="rounded border border-danger/50 px-1.5 text-[11px] text-danger">
                suspended
              </span>
            )}
            {sponsor === "no sponsor" && status === "active" && <span className="rounded border border-line px-1.5 text-[11px] text-subtle">no sponsor</span>}
            {g.client_changed && status === "active" && (
              <span title={`Held until you decide: ${g.client_changed.fields.join(", ")} changed`} className="rounded border border-accent/50 px-1.5 text-[11px] text-accent">
                changed since you consented
              </span>
            )}
            {g.pending && admin && status === "active" && (
              <span className="flex items-center gap-1.5">
                <button onClick={() => void decide(true)} disabled={busy} className={`${btn} h-6 px-2 text-[11px]`}>
                  Approve
                </button>
                <button onClick={() => void decide(false)} disabled={busy} className={`${btn} h-6 px-2 text-[11px] text-danger`}>
                  Deny
                </button>
              </span>
            )}
            {status === "active" ? (
              <span className={`rounded border px-1.5 text-[11px] ${REACH_TONE[r]}`}>{r}</span>
            ) : (
              <span className="rounded border border-line px-1.5 text-[11px] text-subtle">{status}</span>
            )}
          </div>
          <p className="mt-1 truncate text-[12px] text-muted">{g.rules.map((x) => describeRule(x, projectName)).join("  ·  ")}</p>
          <p className="mt-1 font-mono text-[11px] [overflow-wrap:anywhere] text-subtle">
            {g.id}
            {g.hint ? ` · ${g.hint}` : ""} · {startsLater(g) ? `starts ${relative(startsLater(g))} · ` : ""}used {relative(g.last_used_at)}
            {g.last_used_ip ? ` from ${g.last_used_ip}` : ""} · {g.expires_at === null ? "never expires" : `expires ${relative(g.expires_at)}`}
            {g.ip_allow.length > 0 ? ` · only ${g.ip_allow.join(", ")}` : ""}
            {g.rate_per_minute ? ` · ${g.rate_per_minute.toLocaleString("en")}/min` : ""}
            {g.ask_otherwise ? " · asks for anything else" : ""}
            {g.decoy ? (g.last_used_at ? " · a decoy: it was used" : " · a decoy, never used") : ""}
            {g.approved_at ? ` · approved ${relative(g.approved_at)}${g.decided_by && g.decided_by !== "operator" ? ` by ${g.decided_by}` : ""}` : ""}
            {g.sponsor ? ` · sponsored by ${g.sponsor}` : ""}
            {g.suspended ? ` · suspended ${relative(g.suspended.at)}: ${SUSPENDED_WHY[g.suspended.why] ?? g.suspended.why}` : ""}
          </p>
          {g.revoked_why && <p className="mt-0.5 text-[12px] text-danger">Revoked by roll: its secret was {g.revoked_why}.</p>}
          {g.activity && g.activity.allowed + g.activity.denied + g.activity.asked > 0 && (
            <p className="mt-0.5 font-mono text-[11px] text-subtle">
              last day: {g.activity.allowed} allowed
              {g.activity.asked > 0 && <span className="text-accent"> · {g.activity.asked} asked</span>}
              {g.activity.denied > 0 && <span className="text-danger"> · {g.activity.denied} denied</span>}
            </p>
          )}
        </div>
        {status === "active" && !confirm && (
          <span className="flex shrink-0 flex-wrap gap-1.5 max-sm:basis-full max-sm:pl-6.5">
            {/* A waiting token's rules are fixed until an admin decides (the API answers 409). */}
            {g.kind !== "workload" && !g.pending && (
              <button onClick={() => setEditing((e) => !e)} className={btn} aria-expanded={editing}>
                Edit
              </button>
            )}
            {g.kind === "token" && (
              <button onClick={() => setRotating((r) => !r)} disabled={busy} className={btn} aria-expanded={rotating} title="A new secret with the same rules">
                Rotate
              </button>
            )}
            {(admin || isSponsor) && g.sponsor && !g.pending && (!g.suspended || g.suspended.why === "review_missed") && (
              <button onClick={() => void act(() => accessApi.confirmReview(g.id))} disabled={busy} className={btn} title="Its access review: it still needs what it has">
                Confirm
              </button>
            )}
            {admin && sponsor !== null && (
              <button onClick={() => setSponsoring((v) => !v)} className={btn} aria-expanded={sponsoring} title="Who answers for it">
                Sponsor
              </button>
            )}
            {g.suspended ? (
              <button onClick={() => void act(() => accessApi.resume(g.id))} disabled={busy} className={btn} title="It works again from its next request">
                Resume
              </button>
            ) : (
              <button onClick={() => void act(() => accessApi.suspend(g.id))} disabled={busy} className={btn} title="Stop it now, keeping everything; resume it later">
                Suspend
              </button>
            )}
            <button onClick={() => setConfirm(true)} className={btn}>
              Revoke
            </button>
          </span>
        )}
        {confirm && (
          <span className="flex shrink-0 flex-wrap gap-1.5 max-sm:basis-full max-sm:pl-6.5">
            <button onClick={revoke} disabled={busy} className={danger}>
              {busy ? <span className="shimmer">Revoking…</span> : "Revoke now"}
            </button>
            <button onClick={() => setConfirm(false)} className={btn}>
              Keep
            </button>
          </span>
        )}
      </div>
      {sponsoring && (
        <div className="rise mt-3 ml-6 flex flex-wrap items-center gap-2 text-[12px] text-muted">
          The person who answers for it (someone who can sign in)
          <input value={sponsorId} onChange={(e) => setSponsorId(e.target.value)} placeholder="usr_…" className={`${input} h-7 w-48 font-mono text-[12px]`} aria-label="Sponsor's id" />
          <button onClick={() => void act(() => accessApi.setSponsor(g.id, sponsorId.trim()))} disabled={busy || !sponsorId.trim().startsWith("usr_")} className={btn}>
            Save
          </button>
          <button onClick={() => setSponsoring(false)} className="text-subtle hover:text-fg">
            Cancel
          </button>
        </div>
      )}
      {rotating && !secret && (
        <div className="rise mt-3 ml-6 flex flex-wrap items-center gap-2 text-[12px] text-muted">
          A new secret, the same rules. The old one
          <select value={keepOld} onChange={(e) => setKeepOld(Number(e.target.value))} className={`${input} h-7 text-[12px]`} aria-label="The old secret after rotating">
            {KEEP_OLD.map((k) => (
              <option key={k.s} value={k.s}>
                {k.label}
              </option>
            ))}
          </select>
          <button onClick={rotate} disabled={busy} className={btn}>
            Rotate now
          </button>
          <button onClick={() => setRotating(false)} className="text-subtle hover:text-fg">
            Cancel
          </button>
        </div>
      )}
      {secret && (
        <div className="rise mt-3 ml-6 space-y-1.5">
          <div className="flex items-center gap-1 rounded-lg border border-line bg-bg px-3 py-2">
            <code className="min-w-0 flex-1 break-all font-mono text-[12px]">{secret}</code>
            <CopyButton id={`rotated-${g.id}`} text={secret} copied={copied} onCopy={copy} />
          </div>
          <p className="text-[12px] text-subtle">
            The new secret: copy it now. {kept ? `The old one keeps working for ${KEEP_OLD.find((k) => k.s === kept)?.label.replace("works ", "")}.` : "The old one stopped working."}
          </p>
        </div>
      )}
      {editing && (
        <EditGrant
          g={g}
          onDone={async () => {
            setEditing(false);
            await refresh();
          }}
        />
      )}
      {open && (
        <ul className="rise mt-3 ml-6 space-y-1.5">
          {g.rules.map((x, i) => (
            <li key={i} className="rounded-lg border border-line bg-bg px-3 py-2 text-[12px] text-muted">
              {describeRule(x, projectName)}
            </li>
          ))}
          <li>
            <TryIt grant={g.id} />
          </li>
          <li className="pt-1">
            <Link href={`/dashboard/access/audit?grant=${encodeURIComponent(g.id)}`} className="text-[12px] text-accent hover:underline">
              What it did →
            </Link>
          </li>
        </ul>
      )}
      <ErrorNote error={error} />
    </li>
  );
}

/** Change a token's or connection's rules and name in place (its secret stays). */
function EditGrant({ g, onDone }: { g: Grant; onDone: () => Promise<void> }) {
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [rules, setRules] = useState<Rule[]>(g.rules);
  const [name, setName] = useState(g.name);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // What the new rules would change is an admin's to see: it replays every token's requests.
  const [admin, setAdmin] = useState(false);
  useEffect(() => {
    accessApi
      .catalog()
      .then(setCatalog)
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
    void meOnce().then((m) => setAdmin(m.kind === "operator"));
  }, []);
  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      await accessApi.update(g.id, { name: name.trim(), rules });
      await onDone();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return (
    <div className="rise mt-3 ml-6 space-y-4 rounded-lg border border-line bg-bg p-4">
      {/* Enter in the name saves, as the button does; the rules builder's own fields don't. */}
      <label className="block max-w-sm space-y-1.5" onKeyDown={enterSubmits(!busy && !!name.trim() && rules.length > 0, () => void save())}>
        <span className="block text-[12px] text-subtle">Name</span>
        <input value={name} onChange={(e) => setName(e.target.value)} maxLength={64} className={`${input} w-full`} />
      </label>
      {catalog ? (
        <Suspense fallback={<Connecting shape="lines" />}>
          <Builder catalog={catalog} rules={rules} onChange={(r) => setRules(r)} />
        </Suspense>
      ) : (
        !error && <Connecting shape="lines" />
      )}
      {admin && <WhatWouldChange change={{ token: g.id, rules }} disabled={rules.length === 0 || JSON.stringify(rules) === JSON.stringify(g.rules)} />}
      <ErrorNote error={error} />
      <div className="flex gap-2">
        <button onClick={save} disabled={busy || !name.trim() || rules.length === 0} className={primary}>
          {busy ? <span className="shimmer">Saving…</span> : "Save"}
        </button>
        <button onClick={() => void onDone()} className={btn}>
          Cancel
        </button>
      </div>
      <p className="text-[12px] text-subtle">Changes take effect on the token&apos;s next request.</p>
    </div>
  );
}

/** "Could this token…?": the evaluator's decision for a method and path, without running it. */
function TryIt({ grant }: { grant: string }) {
  const [method, setMethod] = useState("DELETE");
  const [path, setPath] = useState("");
  const [answer, setAnswer] = useState<string | null>(null);
  const run = async () => {
    try {
      const r = await accessApi.check(method, path.trim(), { token: grant });
      setAnswer(r.why ?? `${r.decision}: ${r.action ?? ""} ${r.product ?? ""} ${r.resource ?? ""} (${r.route ?? ""})`);
    } catch (e) {
      setAnswer(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <form
      className="flex flex-wrap items-center gap-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (path.trim()) void run();
      }}
    >
      <select value={method} onChange={(e) => setMethod(e.target.value)} className={`${input} font-mono text-[11px]`} aria-label="Method">
        {["GET", "POST", "PUT", "PATCH", "DELETE"].map((m) => (
          <option key={m}>{m}</option>
        ))}
      </select>
      <input value={path} onChange={(e) => setPath(e.target.value)} placeholder="/v1/projects/prj_…" className={`${input} min-w-0 flex-1 font-mono text-[11px]`} aria-label="Path" />
      <button type="submit" className={btn}>
        Could it?
      </button>
      {answer && <span className="w-full font-mono text-[11px] text-muted">{answer}</span>}
    </form>
  );
}

/** The rules every token follows: how long it may live, and whether it must expire. */
/** Enter in a field that saves when it's left: leave it, so it saves. */
const commitOnEnter = (e: KeyboardEvent<HTMLInputElement>) => {
  if (e.key === "Enter") e.currentTarget.blur();
};

function PolicyPanel({ removesGuardrails }: { removesGuardrails: boolean }) {
  const [p, setP] = useState<Policy | null>(null);
  const [days, setDays] = useState("");
  const [idle, setIdle] = useState("");
  const [rate, setRate] = useState("");
  const [perPerson, setPerPerson] = useState("");
  const [wait, setWait] = useState("");
  useEffect(() => {
    accessApi
      .policy()
      .then((v) => {
        setP(v);
        setDays(v.max_days ? String(v.max_days) : "");
        setIdle(v.max_idle_days ? String(v.max_idle_days) : "");
        setRate(v.max_rate_per_minute ? String(v.max_rate_per_minute) : "");
        setPerPerson(v.max_tokens_per_person ? String(v.max_tokens_per_person) : "");
        setWait(v.approval_wait_minutes ? String(v.approval_wait_minutes) : "");
      })
      .catch(() => setP(null));
  }, []);
  const [saved, setSaved] = useState(0);
  useEffect(() => {
    if (!saved) return;
    const t = setTimeout(() => setSaved(0), 2000);
    return () => clearTimeout(t);
  }, [saved]);
  const [pending, setPending] = useState<PendingEdit | null>(null);
  if (!p) return null;
  // The fields typed into show the policy as it is again when an edit isn't saved.
  const reset = (v: Policy) => {
    setDays(v.max_days ? String(v.max_days) : "");
    setIdle(v.max_idle_days ? String(v.max_idle_days) : "");
    setRate(v.max_rate_per_minute ? String(v.max_rate_per_minute) : "");
    setPerPerson(v.max_tokens_per_person ? String(v.max_tokens_per_person) : "");
    setWait(v.approval_wait_minutes ? String(v.approval_wait_minutes) : "");
  };
  // Every edit goes through the review first (what it changes, and its what-if): saved only from
  // there. Answers whether it was saved, so a form closes only then.
  const save = (next: Policy) =>
    new Promise<boolean>((answer) => {
      if (JSON.stringify(next) === JSON.stringify(p)) return answer(false);
      pending?.done(false);
      setPending({
        before: p,
        after: next,
        done: (yes) => {
          setPending(null);
          if (!yes) reset(p);
          answer(yes);
        },
      });
    });
  const apply = async (next: Policy) => {
    const stored = await accessApi.setPolicy(next);
    setP(stored);
    reset(stored);
    setSaved(Date.now());
  };
  const days_ = (value: string, set: (v: string) => void, commit: (v: number | null) => void, label: string, placeholder = "∞") => (
    <input
      value={value}
      onChange={(e) => set(e.target.value.replace(/\D/g, ""))}
      onBlur={() => commit(value ? Number(value) : null)}
      onKeyDown={commitOnEnter}
      placeholder={placeholder}
      inputMode="numeric"
      aria-label={label}
      className={`${input} w-16 text-center font-mono text-[12px]`}
    />
  );
  const box = (checked: boolean, onChange: (v: boolean) => void, label: string) => (
    <label className="flex items-center gap-1.5">
      <input type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      {label}
    </label>
  );
  return (
    // Linear's settings: one setting a row, what it does on the left, its control on the right, and
    // a word when a change has saved (each one saves on its own).
    <Panel
      title="Token policy"
      aside={
        <span aria-live="polite" className={`text-[11.5px] transition-opacity duration-200 ${saved ? "text-ok opacity-100" : "opacity-0"}`}>
          Saved
        </span>
      }
    >
      <div className="divide-y divide-line text-[12.5px]">
        <PolicyRow title="Longest lifetime" note="No token lives longer, whatever its maker picks.">
          {days_(days, setDays, (v) => void save({ ...p, max_days: v }), "Longest lifetime in days")}
          <span className="text-muted">days</span>
          {box(Boolean(p.require_expiry), (v) => void save({ ...p, require_expiry: v }), "must expire")}
        </PolicyRow>
        <PolicyRow title="Unused tokens stop" note="A token nobody used for this long stops working.">
          {days_(idle, setIdle, (v) => void save({ ...p, max_idle_days: v }), "Days unused before a token stops")}
          <span className="text-muted">days unused</span>
        </PolicyRow>
        <PolicyRow title="Caps per person" note="For tokens made or changed from now on; the checkup names older ones past them.">
          {days_(perPerson, setPerPerson, (v) => void save({ ...p, max_tokens_per_person: v }), "Tokens and connections a person may hold", "100")}
          <span className="text-muted">tokens each, at most</span>
          {days_(rate, setRate, (v) => void save({ ...p, max_rate_per_minute: v }), "Requests a minute a token may make")}
          <span className="text-muted">requests a minute</span>
        </PolicyRow>
        <PolicyRow title="People's tokens need your approval" note="When they can do any of these.">
          {APPROVABLE.map((act) => {
            const on = (p.approve_people ?? []).includes(act);
            return (
              <span key={act}>
                {box(on, () => void save({ ...p, approve_people: on ? (p.approve_people ?? []).filter((x) => x !== act) : [...(p.approve_people ?? []), act] }), act)}
              </span>
            );
          })}
        </PolicyRow>
        <PolicyRow title="Time to decide" note="How long a request waits for a person.">
          {days_(wait, setWait, (v) => void save({ ...p, approval_wait_minutes: v }), "Minutes a request waits for a person", "10")}
          <span className="text-muted">minutes</span>
        </PolicyRow>
        <PolicyRow title="Agents through MCP" note="Whatever their token allows.">
          {box(Boolean(p.mcp_lockdown), (v) => void save({ ...p, mcp_lockdown: v }), "always in lockdown")}
          {box(Boolean(p.mcp_read_only), (v) => void save({ ...p, mcp_read_only: v }), "only read")}
          {box(Boolean(p.mcp_require_grant), (v) => void save({ ...p, mcp_require_grant: v }), "never with the admin token")}
        </PolicyRow>
        <PolicyRow title="Sending data out after reading" note="An agent's token read outside text and private data in the last hour, then calls something that sends data out.">
          <select value={p.flow_guard ?? "ask"} onChange={(e) => void save({ ...p, flow_guard: e.target.value as FlowGuard })} aria-label="Flow guard" className={input}>
            <option value="ask">ask a person</option>
            <option value="refuse">refuse</option>
            <option value="off">let it through</option>
          </select>
        </PolicyRow>
        <PolicyRow title="Acting after reading outside text" note="An agent's token read outside text (an issue, an upstream's answer) in the last hour, then calls something that does one of these: asked about (or refused) as sending data out is.">
          {FLOW_ACTABLE.map((act) => {
            const acts = p.flow_guard_acts ?? FLOW_GUARD_ACTS;
            const on = acts.includes(act);
            return <span key={act}>{box(on, () => void save({ ...p, flow_guard_acts: on ? acts.filter((x) => x !== act) : [...acts, act] }), act)}</span>;
          })}
        </PolicyRow>
        <PolicyRow title="Unusual behaviour" note="A token's first use in 30 days of a product, an action or an upstream tool, or a spike against its own month (after its first week). Always an alert.">
          <select value={p.unusual ?? "alert"} onChange={(e) => void save({ ...p, unusual: e.target.value as Unusual })} aria-label="Unusual behaviour" className={input}>
            <option value="alert">alert only</option>
            <option value="ask">alert and ask a person</option>
          </select>
        </PolicyRow>
        <div className="space-y-2 px-5 py-3">
          <ApprovalRules rules={p.approval_rules ?? []} save={(approval_rules) => save({ ...p, approval_rules })} />
          <AgentAsks rules={p.agents_ask ?? []} save={(agents_ask) => save({ ...p, agents_ask })} />
          <Guardrails list={p.never ?? []} save={(never) => save({ ...p, never })} removes={removesGuardrails} />
          <OAuthClients list={p.oauth_clients ?? []} save={(oauth_clients) => save({ ...p, oauth_clients })} />
        </div>
      </div>
      <PolicyReview pending={pending} save={apply} />
    </Panel>
  );
}

/** One policy setting: what it is and does on the left, its controls on the right. */
function PolicyRow({ title, note, children }: { title: string; note: string; children: ReactNode }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2 px-5 py-3">
      <div className="min-w-0">
        <p className="text-fg">{title}</p>
        <p className="text-[12px] text-subtle">{note}</p>
      </div>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-muted">{children}</div>
    </div>
  );
}

/**
 * What needs more than one approver (the policy's approval rules): Teleport's and Infisical's
 * two-person rule. Each rule covering a request is a gate; the token's own person never counts.
 */
/**
 * What an agent asks a person for first, whatever its token allows (the policy's agents_ask):
 * Stripe's confirmation before refunds. Only calls through roll's MCP server; CI calling the API
 * isn't an agent.
 */
function AgentAsks({ rules, save }: { rules: AskRule[]; save: (next: AskRule[]) => Promise<boolean> }) {
  const [adding, setAdding] = useState(false);
  const [product, setProduct] = useState("apps");
  const [action, setAction] = useState("deploy");
  const [env, setEnv] = useState("production");
  const add = async () => {
    const list = env.split(",").map((x) => x.trim()).filter(Boolean);
    const rule: AskRule = { product };
    if (action !== "any") rule.actions = [action as Action];
    if (list.length) rule.environments = list;
    if (await save([...rules, rule])) setAdding(false);
  };
  return (
    <div className="flex flex-wrap items-center gap-2 text-[12px] text-muted">
      <span>Agents always ask before:</span>
      {rules.length === 0 && !adding && <span className="text-subtle">nothing beyond their token&apos;s rules</span>}
      {rules.map((r, i) => (
        <span key={i} className="flex items-center gap-1 rounded-md border border-line px-2 py-0.5">
          {describeAskRule(r)}
          <button onClick={() => void save(rules.filter((_, j) => j !== i))} className="text-subtle hover:text-fg" aria-label={`Remove ${describeAskRule(r)}`}>
            ×
          </button>
        </span>
      ))}
      {adding ? (
        <span className="flex flex-wrap items-center gap-1.5" onKeyDown={enterSubmits(true, () => void add())}>
          <select value={product} onChange={(e) => setProduct(e.target.value)} className={input} aria-label="Product">
            {PRODUCTS.map((p) => (
              <option key={p} value={p}>
                {productName(p)}
              </option>
            ))}
          </select>
          <select value={action} onChange={(e) => setAction(e.target.value)} className={input} aria-label="Action">
            <option value="any">any action</option>
            {ACTIONS.map((a) => (
              <option key={a} value={a}>
                {a}
              </option>
            ))}
          </select>
          in
          <input value={env} onChange={(e) => setEnv(e.target.value)} placeholder="every environment" className={`${input} w-32`} aria-label="Environments" />
          <button onClick={() => void add()} className={primary}>
            Add
          </button>
          <button onClick={() => setAdding(false)} className="text-subtle hover:text-fg">
            Cancel
          </button>
        </span>
      ) : (
        <button onClick={() => setAdding(true)} className="min-h-6 text-accent hover:underline">
          Make agents ask before…
        </button>
      )}
    </div>
  );
}

/**
 * Guardrails (the policy's never): what nobody may do, whatever their token or role allows, as
 * AWS's control policies say it. Admins add them; only the operator's own token removes one, so
 * a signed-in admin isn't offered a Remove that would only be refused (`removes`).
 */
function Guardrails({ list, save, removes }: { list: Never[]; save: (next: Never[]) => Promise<boolean>; removes: boolean }) {
  const [adding, setAdding] = useState(false);
  const [product, setProduct] = useState("postgres");
  const [action, setAction] = useState<Action>("delete");
  const [env, setEnv] = useState("production");
  const [agents, setAgents] = useState(false);
  const draft = (): Never => {
    const envs = env.split(",").map((x) => x.trim()).filter(Boolean);
    const entry: Never = { product, actions: [action] };
    if (envs.length) entry.environments = envs;
    if (agents) entry.agents_only = true;
    return entry;
  };
  const add = async () => {
    if (await save([...list, draft()])) setAdding(false);
  };
  return (
    <div className="flex flex-wrap items-center gap-2 text-[12px] text-muted">
      <span>Nobody may, whatever their token or role:</span>
      {list.length === 0 && !adding && <span className="text-subtle">no guardrails</span>}
      {list.map((n, i) => (
        <span key={i} className="flex items-center gap-1 rounded-md border border-line px-2 py-0.5" title={n.reason}>
          {describeNever(n)}
          {removes && (
            <button onClick={() => void save(list.filter((_, j) => j !== i))} className="text-subtle hover:text-fg" aria-label={`Remove ${describeNever(n)}`}>
              ×
            </button>
          )}
        </span>
      ))}
      {adding ? (
        <span className="flex flex-wrap items-center gap-1.5" onKeyDown={enterSubmits(true, () => void add())}>
          <select value={action} onChange={(e) => setAction(e.target.value as Action)} className={input} aria-label="Action">
            {ACTIONS.map((a) => (
              <option key={a} value={a}>
                {a}
              </option>
            ))}
          </select>
          <select value={product} onChange={(e) => setProduct(e.target.value)} className={input} aria-label="Product">
            {PRODUCTS.map((p) => (
              <option key={p} value={p}>
                {productName(p)}
              </option>
            ))}
          </select>
          in
          <input value={env} onChange={(e) => setEnv(e.target.value)} placeholder="every environment" className={`${input} w-32`} aria-label="Environments" />
          <label className="flex items-center gap-1">
            <input type="checkbox" checked={agents} onChange={(e) => setAgents(e.target.checked)} />
            agents only
          </label>
          <button onClick={() => void add()} className={primary}>
            Add
          </button>
          <button onClick={() => setAdding(false)} className="text-subtle hover:text-fg">
            Cancel
          </button>
        </span>
      ) : (
        <button onClick={() => setAdding(true)} className="min-h-6 text-accent hover:underline">
          Add a guardrail…
        </button>
      )}
    </div>
  );
}

/**
 * The OAuth clients that may connect (the policy's oauth_clients): Atlassian's allowlist of AI
 * clients. Empty: any client a person consents to.
 */
function OAuthClients({ list, save }: { list: string[]; save: (next: string[]) => Promise<boolean> }) {
  const [entry, setEntry] = useState("");
  const add = async () => {
    const e = entry.trim();
    if (!e || list.includes(e)) return;
    if (await save([...list, e])) setEntry("");
  };
  return (
    <div className="flex flex-wrap items-center gap-2 text-[12px] text-muted">
      <span>OAuth clients that may connect:</span>
      {list.length === 0 && <span className="text-subtle">any a person allows</span>}
      {list.map((e) => (
        <span key={e} className="flex items-center gap-1 rounded-md border border-line px-2 py-0.5 font-mono">
          {e}
          <button onClick={() => void save(list.filter((x) => x !== e))} className="text-subtle hover:text-fg" aria-label={`Remove ${e}`}>
            ×
          </button>
        </span>
      ))}
      <input
        value={entry}
        onChange={(e) => setEntry(e.target.value)}
        onKeyDown={(e) => e.key === "Enter" && void add()}
        placeholder="one at a time: claude.ai, cursor:"
        className={`${input} w-80 max-w-full font-mono text-[12px]`}
        aria-label="An OAuth client that may connect"
      />
      {entry.trim() && (
        <button onClick={() => void add()} className={primary}>
          Add
        </button>
      )}
      {list.length > 0 && !list.includes("localhost") && (
        <span className="w-full text-subtle">Without localhost, apps on people&apos;s computers can&apos;t connect: roll login, Claude Code, Cursor.</span>
      )}
    </div>
  );
}

function ApprovalRules({ rules, save }: { rules: ApprovalRule[]; save: (next: ApprovalRule[]) => Promise<boolean> }) {
  const [adding, setAdding] = useState(false);
  const [product, setProduct] = useState("secrets");
  const [action, setAction] = useState("reveal");
  const [env, setEnv] = useState("production");
  const [count, setCount] = useState("2");
  const [approvers, setApprovers] = useState("");
  const add = async () => {
    const list = (s: string) => s.split(",").map((x) => x.trim()).filter(Boolean);
    const rule: ApprovalRule = { product, approvals: Number(count) || 1 };
    if (action !== "any") rule.actions = [action as Action];
    if (list(env).length) rule.environments = list(env);
    if (list(approvers).length) rule.approvers = list(approvers);
    if (await save([...rules, rule])) setAdding(false);
  };
  return (
    <div className="flex flex-wrap items-center gap-2 text-[12px] text-muted">
      <span>Approvals:</span>
      {rules.length === 0 && !adding && <span className="text-subtle">one person decides each request</span>}
      {rules.map((r, i) => (
        <span key={i} className="flex items-center gap-1 rounded-md border border-line px-2 py-0.5">
          {describeApprovalRule(r)}
          <button onClick={() => void save(rules.filter((_, j) => j !== i))} className="text-subtle hover:text-fg" aria-label={`Remove ${describeApprovalRule(r)}`}>
            ×
          </button>
        </span>
      ))}
      {adding ? (
        <span className="flex flex-wrap items-center gap-1.5" onKeyDown={enterSubmits(true, () => void add())}>
          <select value={product} onChange={(e) => setProduct(e.target.value)} className={input} aria-label="Product">
            {PRODUCTS.map((p) => (
              <option key={p} value={p}>
                {productName(p)}
              </option>
            ))}
          </select>
          <select value={action} onChange={(e) => setAction(e.target.value)} className={input} aria-label="Action">
            <option value="any">any action</option>
            {ACTIONS.map((a) => (
              <option key={a} value={a}>
                {a}
              </option>
            ))}
          </select>
          in
          <input value={env} onChange={(e) => setEnv(e.target.value)} placeholder="every environment" className={`${input} w-32`} aria-label="Environments" />
          needs
          <input value={count} onChange={(e) => setCount(e.target.value.replace(/\D/g, "").slice(0, 2))} inputMode="numeric" className={`${input} w-10 text-center font-mono`} aria-label="Approvals needed" />
          approvals from
          <input value={approvers} onChange={(e) => setApprovers(e.target.value)} placeholder="anyone who decides" className={`${input} w-44`} aria-label="Approvers (usr_… ids, comma separated)" />
          <button onClick={() => void add()} className={primary}>
            Add
          </button>
          <button onClick={() => setAdding(false)} className="text-subtle hover:text-fg">
            Cancel
          </button>
        </span>
      ) : (
        <button onClick={() => setAdding(true)} className="min-h-6 text-accent hover:underline">
          Require several approvers…
        </button>
      )}
    </div>
  );
}
