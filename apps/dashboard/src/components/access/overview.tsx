import { ChevronRight, MoreHorizontal, Plug, ShieldCheck } from "lucide-react";
import { createContext, Fragment, Suspense, useContext, useEffect, useId, useMemo, useState, type ReactNode } from "react";
import {
  accessApi,
  catalogFor,
  CLIENT_NAMES,
  CLIENT_TOOL_LIMIT,
  clientWhere,
  CLIENTS,
  installLink,
  expiringSoon,
  tokenSearch,
  ACTIVE_TOKENS,
  type TokenPage,
  type TokenState,
  mcpConfig,
  namedId,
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
  KEEP_OLD,
  startsLater,
  toolsetCost,
  areasOf,
  pickArea,
  productPicked,
  type ToolsetCosts,
  mcpUrl,
  reach,
  RISKY,
  statusOf,
  type Catalog,
  type Grant,
  type McpClient,
  type Rule,
} from "@/lib/access-api";
import { findingSaid, mayDo, wholeRule } from "@/lib/access-words";
import { toDo } from "@/lib/reauth";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../agents/ui/menu";
import { Link } from "../link";
import { btn, Connecting, CopyButton, EmptyPanel, enterSubmits, ErrorNote, input, LoadError, Panel, primary, useCopy } from "../ui";
import { WhatWouldChange } from "./what-would-change";
import { MachineClients } from "./machine-clients";
import { McpServers } from "./mcp-servers";
import { useNames, usePeople, type Person } from "./names";
import { askRevoke } from "./asks";
import { AccessShell, clock, relative, Unread, usePoll } from "./shell";
import { ifMine } from "./use-access";
import { WaitingPanel } from "./waiting-panel";
import { onDemand, useWarm } from "../on-demand";

// A grant's rules editor opens on Edit: its code loads once the page is idle or when first shown.
const Builder = onDemand(() => import("./builder").then((m) => m.Builder));
const LATER = [Builder];

const NOBODY: Person[] = [];

type Finding = Checkup["findings"][number]["kind"];
/** What "Needs attention" says about each token on the page: its row doesn't say it again. */
const SaidAbove = createContext<ReadonlyMap<string, ReadonlySet<Finding>>>(new Map());

/**
 * `/dashboard/access`: what waits for you, then every token and connection with what it may do, then
 * how to connect a client. What holds for everyone is on its own tab (`policy-page.tsx`).
 */
export function AccessOverview() {
  useWarm(LATER, true);
  // The list pages and searches on the server; only the page shown is polled.
  const [typed, setTyped] = useState("");
  const search = useSettled(typed.trim());
  const [cursors, setCursors] = useState<string[]>([]);
  const after = cursors.at(-1);
  const { data: page, error, refresh } = usePoll(() => accessApi.tokens({ ...tokenSearch(search), status: ACTIVE, after }), 10_000, `${search}\n${after ?? ""}`);
  const { data: me } = usePoll(() => accessApi.me(), 60_000);
  const checkup = usePoll(() => ifMine(accessApi.checkup), 60_000);
  const activity = usePoll(() => ifMine(accessApi.activity), 60_000);
  const alerts = usePoll(() => ifMine(accessApi.latestAlerts), 60_000);
  // Machine clients: every one for the operator, a person's own for them (a token is refused: the
  // panel stays hidden). Their grants are listed with them, not among the tokens.
  const machines = usePoll(() => ifMine(accessApi.machineClients), 30_000);
  const [allConcerns, setAllConcerns] = useState(false);
  const concerns = useMemo(() => byConcern(checkup.data?.tokens ?? []).slice(0, allConcerns ? undefined : 3), [checkup.data, allConcerns]);
  const saidAbove = useMemo(() => new Map(concerns.map((c) => [c.grant.id, new Set(c.findings.map((f) => f.kind))])), [concerns]);
  const machineGrants = new Set((machines.data ?? []).map((c) => c.grant.id));
  return (
    <SaidAbove.Provider value={saidAbove}>
    <AccessShell tab="overview">
      <div className="space-y-6">
        {me?.locked === false && (
          <p className="rounded-lg border border-line bg-panel px-4 py-3 text-[13px] text-muted">
            This daemon is open (no <code className="font-mono">ROLL_ADMIN_TOKEN</code>): tokens keep well-behaved clients to their
            rules, but anything on this machine can call the API as the operator. Set <code className="font-mono">ROLL_ADMIN_TOKEN</code>{" "}
            for tokens to protect anything.
          </p>
        )}
        <WaitingPanel />
        <Unread
          reads={[
            { what: "your tokens and connections", error, refresh, shown: page !== null },
            { what: "what needs attention", ...checkup, shown: checkup.data !== null },
            { what: "machine clients", ...machines, shown: machines.data !== null },
            { what: "agent activity", ...activity, shown: activity.data !== null },
            { what: "alerts", ...alerts, shown: alerts.data !== null },
          ]}
        />
        {checkup.data && (checkup.data.tokens.length > 0 || !!checkup.data.policy?.length) && (
          <Attention
            shown={concerns}
            tokens={page?.tokens ?? []}
            more={checkup.data.tokens.length - concerns.length}
            showAll={() => setAllConcerns(true)}
            computedAt={checkup.data.computed_at}
            dead={checkup.data.policy?.length ?? 0}
            refresh={async () => {
              await Promise.all([refresh(), checkup.refresh()]);
            }}
          />
        )}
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
        {me?.kind === "user" && (
          <p className="text-[12px] text-muted">
            Your tokens and connections act as you: they reach what your account does (roll code, agents, your projects and your search clusters), never
            more, and their approvals come to you.
          </p>
        )}
        <ConnectPanel />
        <McpServers admin={me?.kind === "operator"} />
        {machines.data && (
          <MachineClients
            clients={machines.data}
            refresh={async () => {
              await Promise.all([refresh(), machines.refresh()]);
            }}
          />
        )}
        <Workloads />
        {activity.data && activity.data.calls > 0 && <AgentActivity activity={activity.data} />}
        {alerts.data && alerts.data.length > 0 && <Alerts list={alerts.data} />}
      </div>
    </AccessShell>
    </SaidAbove.Provider>  );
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
  // Beside the title, and in a row of its own on a phone, where it would be cut to its first letters.
  const address = (where: string) => (
    <span className={`flex min-w-0 items-center justify-between gap-1 rounded-lg border border-line-2 bg-raised px-2 py-1 ${where}`}>
      <code title={url} className="truncate font-mono text-[12px] text-muted">{url}</code>
      <CopyButton id="url" text={url} copied={copied} onCopy={copy} />
    </span>
  );
  return (
    <Panel
      title={
        <span className="flex items-center gap-2 whitespace-nowrap">
          <Plug className="size-4 shrink-0 text-muted" /> Connect an MCP client
        </span>
      }
      aside={address("max-sm:hidden")}
    >
      {address("mx-5 mt-3 sm:hidden")}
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
                ? picked.length
                  ? "The agent can use only these products."
                  : "The agent can use every product. Pick some and it can use only those."
                : `The agent gets every tool of ${picked.length ? "these products" : "every product"} at once. They take part of its context, so pick the products it needs.`}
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
            {over && limit ? `. ${limit.note}: pick the products it needs${costs.search && !search ? ", or let it look tools up when needed" : ""}.` : ""}
          </p>
        )}
        <label className="flex items-center gap-2 text-[12px] text-muted">
          <input type="checkbox" checked={search} onChange={(e) => setSearch(e.target.checked)} className="accent-accent" />
          Look tools up when needed: the agent starts with a few tools that find and run the others, so its context stays free
        </label>
        <label className="flex items-center gap-2 text-[12px] text-muted">
          <input type="checkbox" checked={readonly} onChange={(e) => setReadonly(e.target.checked)} className="accent-accent" />
          Only read: the agent sees and runs only tools that change nothing, whatever its token allows
        </label>
        <label className="flex items-center gap-2 text-[12px] text-muted">
          <input type="checkbox" checked={lockdown} onChange={(e) => setLockdown(e.target.checked)} className="accent-accent" />
          Leave out what strangers wrote: issues anyone opened and pull requests from forks, which could carry instructions for the agent
        </label>
        <p className="text-[13px] text-muted">{clientWhere(client, token)}</p>
        <div className="relative rounded-lg border border-line-2 bg-raised">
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
function Attention({ shown, tokens, more, showAll, computedAt, dead, refresh }: { /** Lines of the policy that match nothing. */ dead: number; shown: Checkup[]; tokens: Grant[]; more: number; showAll: () => void; computedAt: number | null; refresh: () => Promise<void> }) {
  const [error, setError] = useState<string | null>(null);
  const names = useNames(NOBODY);
  // Full rights aren't always all of them: with its rules on the page, what they are.
  const everywhere = (id: string) => {
    const rules = tokens.find((g) => g.id === id)?.rules.filter((r) => fullRights([r]));
    return rules?.length ? mayDo(rules, names) : undefined;
  };
  const revoke = async (g: Checkup["grant"]) => {
    setError(null);
    if (!(await askRevoke(g))) return;
    try {
      await accessApi.revoke(g.id);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <Panel title={`Needs attention (${shown.length + more + (dead ? 1 : 0)})`}>
      <ul className="divide-y divide-line">
        {dead > 0 && (
          <li className="flex flex-wrap items-center gap-2 px-5 py-3 text-[12px]">
            <span className="min-w-0 flex-1 text-muted">
              <span className="text-[13px] font-medium text-fg">Policy</span>
              <br />
              {dead === 1 ? "One of its lines matches nothing, so it protects nothing." : `${dead} of its lines match nothing, so they protect nothing.`}
            </span>
            <Link href="/dashboard/access/policy" className={btn}>
              Look
            </Link>
          </li>
        )}
        {shown.map((c) => (
          <li key={c.grant.id} className="space-y-1 px-5 py-3 text-[12px]">
            <Link href={`/dashboard/access/tokens/${encodeURIComponent(c.grant.id)}`} className="reach text-[13px] font-medium wrap-anywhere hover:underline">
              {c.grant.name}
            </Link>
            {c.findings.map((f) => (
              <div key={f.kind} className="flex flex-wrap items-center gap-2">
                <span className="min-w-0 flex-1 text-muted">
                  {(f.kind === "everything" && everywhere(c.grant.id)) || findingSaid(f)}.
                  {/* The hourly scan's finding: say when it looked. */}
                  {f.kind === "narrower" && computedAt !== null && (
                    <span title={new Date(computedAt).toLocaleString("en-US", { dateStyle: "medium", timeStyle: "short", hourCycle: "h23" })}>
                      {" "}
                      As of <span className="font-mono">{clock(computedAt)}</span>.
                    </span>
                  )}
                </span>
                {f.fix === "revoke" ? (
                  <button onClick={() => void revoke(c.grant)} className={btn}>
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
      {more > 0 && (
        <button onClick={showAll} className="block w-full border-t border-line px-5 py-2 text-left text-[12px] text-accent hover:underline">
          {more} more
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
                <Link href={`/dashboard/access/tokens/${encodeURIComponent(grant)}`} className="reach text-accent hover:underline">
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
  const { data, error, refresh } = usePoll(() => accessApi.tokens({ ...tokenSearch(search), status: OLD, after, limit: 100 }), 30_000, after ?? "");
  if (data === null) return error ? <LoadError what="the revoked and expired ones" error={error} onRetry={() => void refresh()} /> : null;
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
  const { data, error, refresh } = usePoll(() => ifMine(() => accessApi.workloads({ status: ACTIVE })), 30_000);
  const live = data?.tokens ?? [];
  if (live.length === 0) return <Unread reads={[{ what: "workload tokens", error, refresh, shown: data !== null }]} />;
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

/** Who's looking, asked once for every row (a pending token's Approve and Deny, a sponsor's Confirm). */
let me: Promise<{ kind: string; user?: { id: string } }> | null = null;
const meOnce = () => (me ??= Promise.resolve().then(() => accessApi.me()).catch(() => ({ kind: "unknown" })));

const DAY = 86_400_000;
/** How long without a request makes a token unused, in days, as the checkup counts it (`UNUSED_DAYS`). */
const LONG_IDLE = 30;
const idleDays = (g: Grant) => Math.floor((Date.now() - (g.last_used_at ?? g.created_at)) / DAY);
/** Whether a rule lets it destroy, ship, open or manage anything anywhere without asking. */
const fullRights = (rules: Rule[]) => rules.some((r) => r.product === "*" && r.resources === "*" && RISKY.some((a) => r.actions[a] === "allow"));

/**
 * A token in a list (its name links to its page) or at the top of its own page: its name, whose it
 * is, when it was last used and what it may do in words; ids, addresses and counts are in the
 * opened part, which its own page has open. In a list only Edit and what the token needs now are
 * buttons, the rest is behind "…"; its own page has them all out.
 */
export function GrantRow({ g, refresh, linked = true, kindLabel }: { g: Grant; refresh: () => Promise<void>; linked?: boolean; kindLabel?: string }) {
  const people = usePeople(!!(g.sponsor || g.user));
  const names = useNames(people);
  const [open, setOpen] = useState(!linked);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  const [secret, setSecret] = useState<string | null>(null);
  const { copied, copy } = useCopy();
  const status = statusOf(g);
  // A pending token: an admin decides it here (a person sees that it waits). Its sponsor confirms
  // it (an access review) and an admin names a sponsor (docs/permissions.md, "Sponsors").
  const [admin, setAdmin] = useState(false);
  const [sponsoring, setSponsoring] = useState(false);
  const [isSponsor, setIsSponsor] = useState(false);
  useEffect(() => {
    void meOnce().then((m) => {
      setAdmin(m.kind === "operator");
      setIsSponsor(!!g.sponsor && "user" in m && m.user?.id === g.sponsor);
    });
  }, [g.sponsor]);
  const sponsor = sponsorOf(g, isSponsor ? "you" : g.sponsor ? names.person(g.sponsor) : undefined);
  const unanswered = sponsor !== null && !g.sponsor;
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
      setSecret((await toDo(`Make a new secret for ${g.name}`, () => accessApi.rotate(g.id, keepOld))).token);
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
    if (!(await askRevoke(g))) return;
    setBusy(true);
    try {
      await accessApi.revoke(g.id);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  // What can be done besides editing; `now`: what it needs, so it's never tucked away.
  const missed = g.suspended?.why === "review_missed";
  const acts: { label: string; title: string; run: () => void; open?: boolean; now?: boolean; ends?: boolean }[] = [
    ...(g.kind === "token" ? [{ label: "Rotate", title: "A new secret with the same rules", run: () => setRotating((r) => !r), open: rotating }] : []),
    ...((admin || isSponsor) && g.sponsor && !g.pending && (!g.suspended || missed)
      ? [{ label: "Confirm", title: "It still needs what it has: that answers its access review", run: () => void act(() => accessApi.confirmReview(g.id)), now: missed }]
      : []),
    ...(admin && sponsor !== null
      ? [{ label: g.sponsor ? "Change who answers" : "Name someone", title: "Who says whether it's still needed, and is asked when it's reviewed", run: () => setSponsoring((v) => !v), open: sponsoring }]
      : []),
    g.suspended
      ? { label: "Resume", title: "It works again from its next request", run: () => void act(() => accessApi.resume(g.id)), now: !missed }
      : { label: "Suspend", title: "Stop it now, keeping everything; resume it later", run: () => void act(() => accessApi.suspend(g.id)) },
    { label: "Revoke", title: "End it for good", run: () => void revoke(), ends: true },
  ];
  // Whose it is; a token no person owns is its sponsor's to answer for.
  const owner = [g.user, g.sponsor].map((id) => id && names.person(id)).find(Boolean);
  const live = status === "active";
  const above = useContext(SaidAbove).get(g.id);
  // What needs a person now, unless "Needs attention" says it on this page: red is only this. A date that's near is said too, everything else is in the opened part.
  const notes: { text: string; tone: string; why?: string }[] = [
    ...(!live ? [{ text: status === "revoked" ? `Revoked ${relative(g.revoked_at)}` : `Expired ${relative(g.expires_at)}`, tone: "text-subtle" }] : []),
    ...(live && g.pending ? [{ text: "Waits for an admin", tone: "text-accent" }] : []),
    ...(live && g.client_changed ? [{ text: "Changed since you consented", tone: "text-accent", why: `Held until you decide: ${g.client_changed.fields.join(", ")} changed` }] : []),
    ...(live && g.suspended ? [{ text: "Suspended", tone: "text-subtle", why: SUSPENDED_WHY[g.suspended.why] }] : []),
    ...(live && g.decoy && g.last_used_at ? [{ text: "A decoy, and somebody used it", tone: "text-danger" }] : []),
    ...(live && !g.expires_at && fullRights(g.rules) && !(above?.has("everything") && above.has("never_expires")) ? [{ text: above?.has("everything") ? "Never expires" : "Never expires, with full rights", tone: "text-danger" }] : []),
    ...(live && !g.suspended && !g.decoy && idleDays(g) >= LONG_IDLE && !above?.has("unused") ? [{ text: g.last_used_at ? `Not used for ${idleDays(g)} days` : `Never used in the ${idleDays(g)} days it's been here`, tone: "text-danger" }] : []),
    ...(live && startsLater(g) ? [{ text: `Starts ${relative(startsLater(g))}`, tone: "text-subtle" }] : []),
    ...(live && g.expires_at && g.expires_at - Date.now() < 14 * DAY ? [{ text: `Expires ${relative(g.expires_at)}`, tone: "text-muted" }] : []),
  ];
  const day = g.activity;
  const facts: [string, ReactNode][] = [
    ["Kind", kindLabel ?? (g.kind === "oauth" ? `Signed in with ${g.client?.name ?? "an app"}` : g.kind)],
    ["In short", reach(g)],
    ["Id", <span key="id" className="font-mono">{g.id}</span>],
    ...(g.hint ? [["Secret", <span key="hint" className="font-mono">{g.hint}</span>] as [string, ReactNode]] : []),
    ["Last used", g.last_used_at === null ? "never" : <>{relative(g.last_used_at)}{g.last_used_ip && <> from <span className="font-mono">{g.last_used_ip}</span></>}</>],
    ...(day && day.allowed + day.denied + day.asked > 0 ? [["Last day", [`${day.allowed} allowed`, day.asked > 0 && `${day.asked} asked`, day.denied > 0 && `${day.denied} refused`].filter(Boolean).join(", ")] as [string, ReactNode]] : []),
    // While it works its own page has these to change, under this.
    ...(linked || !live ? [["Expires", g.expires_at === null ? "never" : relative(g.expires_at)] as [string, ReactNode]] : []),
    ...((linked || !live) && g.ip_allow.length ? [["Works from", <span key="ips" className="font-mono">{g.ip_allow.join(", ")}</span>] as [string, ReactNode]] : []),
    ...((linked || !live) && g.rate_per_minute ? [["At most", `${g.rate_per_minute.toLocaleString("en-US")} requests a minute`] as [string, ReactNode]] : []),
    // Its own page says it with the rules.
    ...(linked ? [["Anything else", g.ask_otherwise ? "asks somebody first" : "is refused"] as [string, ReactNode]] : []),
    ...(g.decoy ? [["Decoy", g.last_used_at ? "yes, and it was used" : "yes, never used"] as [string, ReactNode]] : []),
    ...(g.approved_at ? [["Approved", `${relative(g.approved_at)}${g.decided_by ? ` by ${g.decided_by === "operator" ? "the operator" : (names.person(g.decided_by) ?? g.decided_by)}` : ""}`] as [string, ReactNode]] : []),
    ...(sponsor && g.sponsor ? [["Answers for it", isSponsor ? "you" : (names.person(g.sponsor) ?? g.sponsor)] as [string, ReactNode]] : []),
    ...(g.suspended ? [["Suspended", `${relative(g.suspended.at)}: ${SUSPENDED_WHY[g.suspended.why] ?? g.suspended.why}${g.suspended.note ? ` (${g.suspended.note})` : ""}`] as [string, ReactNode]] : []),
  ];
  // On a phone a long name has the whole width, and its buttons a line of their own under the row.
  const long = linked && g.name.length > 20;
  return (
    <li className={`px-5 py-3 ${live ? "" : "opacity-60"}`}>
      <div className={linked ? "grid grid-cols-[auto_minmax(0,1fr)_auto] items-start gap-x-3" : "flex flex-wrap items-start gap-x-3 gap-y-2"}>
        {linked && (
          <button onClick={() => setOpen((o) => !o)} className="inline-flex size-6 shrink-0 items-center justify-center text-subtle hover:text-fg" aria-expanded={open} aria-label={open ? "Hide details" : "Show details"}>
            <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
          </button>
        )}
        {/* In the list, what it may do has the whole width of a phone, under the name and its buttons. */}
        <div className={linked ? "contents" : "min-w-0 flex-1"}>
          <p className={`col-start-2 flex flex-wrap items-baseline gap-x-2 text-[12px] text-subtle ${long ? "max-sm:col-end-4" : ""}`}>
            {linked ? (
              <Link title={g.name} href={`/dashboard/access/tokens/${encodeURIComponent(g.id)}`} className="reach max-w-full text-[14px] leading-6 font-medium text-fg hover:underline max-sm:wrap-anywhere sm:truncate">
                {g.name}
              </Link>
            ) : (
              <span title={g.name} className="max-w-full text-[14px] leading-6 font-medium text-fg max-sm:wrap-anywhere sm:truncate">{g.name}</span>
            )}
            {owner && <span className="min-w-0 wrap-anywhere">for {owner}</span>}
            <span>{g.last_used_at === null ? "Never used" : `Last used ${relative(g.last_used_at)}`}</span>
          </p>
          <div className="col-start-2 row-start-2 min-w-0 max-sm:col-end-4">
            {/* Its own page has the rules whole, under this. */}
            {linked && <p className="text-[13px] leading-5 text-muted [overflow-wrap:anywhere]">{mayDo(g.rules, names)}</p>}
            {notes.length > 0 && (
              <p className="mt-0.5 flex flex-wrap gap-x-3 text-[12px] leading-5">
                {notes.map((n) => (
                  <span key={n.text} title={n.why} className={n.tone}>
                    {n.text}
                  </span>
                ))}
              </p>
            )}
            {g.revoked_why && <p className="mt-0.5 text-[12px] text-danger">Revoked by roll: its secret was {g.revoked_why}.</p>}
          </div>
        </div>
        {status === "active" && (
          <span className={`flex shrink-0 flex-wrap justify-end gap-1.5 ${long ? "col-start-3 row-start-1 max-sm:col-span-2 max-sm:col-start-2 max-sm:row-start-3 max-sm:mt-2 max-sm:justify-start sm:row-span-2" : linked ? "col-start-3 row-start-1 sm:row-span-2" : "max-sm:basis-full max-sm:justify-start"}`}>
            {g.pending && admin && (
              <>
                <button onClick={() => void decide(true)} disabled={busy} className={primary}>
                  Approve
                </button>
                <button onClick={() => void decide(false)} disabled={busy} className={btn}>
                  Deny
                </button>
              </>
            )}
            {/* A waiting token's rules are fixed until an admin decides (the API answers 409). */}
            {g.kind !== "workload" && !g.pending && (
              <button onClick={() => setEditing((e) => !e)} className={btn} aria-expanded={editing}>
                Edit
              </button>
            )}
            {acts.filter((a) => !linked || a.now).map((a) => (
              <button key={a.label} onClick={a.run} disabled={busy} className={btn} aria-expanded={a.open} title={a.title}>
                {a.label}
              </button>
            ))}
            {linked && (
              <Menu>
                <MenuTrigger disabled={busy} className={`${btn} px-1.5`} aria-label={`More for ${g.name}`}>
                  <MoreHorizontal className="size-3.5" strokeWidth={1.5} />
                </MenuTrigger>
                <MenuPopup align="end" className="w-64">
                  {acts.filter((a) => !a.now).map((a) => (
                    <MenuItem key={a.label} onClick={a.run} variant={a.ends ? "destructive" : "default"}>
                      <span className="leading-tight">
                        {a.label}
                        <span className="block text-[12px] text-subtle">{a.title}</span>
                      </span>
                    </MenuItem>
                  ))}
                </MenuPopup>
              </Menu>
            )}
          </span>
        )}
      </div>
      {sponsoring && <NameSomeone busy={busy} onCancel={() => setSponsoring(false)} onSave={(id) => act(() => accessApi.setSponsor(g.id, id))} />}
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
          <div className="flex items-center gap-1 rounded-lg border border-line-2 bg-raised px-3 py-2">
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
      {(open || !linked) && unanswered && status === "active" && (
        <p className="mt-3 ml-6 text-[12px] text-muted">
          Nobody answers for it: no person owns it, and nobody is named to say whether it&apos;s still needed.
          {admin && linked && !sponsoring && (
            <button onClick={() => setSponsoring(true)} className="ml-1.5 text-accent hover:underline">
              Name someone
            </button>
          )}
        </p>
      )}
      {open && (
        <ul className={`rise mt-3 space-y-3 ${linked ? "ml-9" : ""}`}>
          <li>
            <dl className="grid grid-cols-[6.5rem_minmax(0,1fr)] gap-x-3 gap-y-1.5 text-[12px] text-muted [&_dd]:[overflow-wrap:anywhere] [&_dt]:text-subtle">
              {facts.map(([name, value]) => (
                <Fragment key={name}>
                  <dt>{name}</dt>
                  <dd>{value}</dd>
                </Fragment>
              ))}
            </dl>
          </li>
          {linked && (
            <li>
              <ul className="space-y-1.5" aria-label="Its rules">
                {g.rules.map((x, i) => (
                  <li key={i} className="rounded-lg border border-line-2 bg-raised px-3 py-2 text-[12px] text-muted">
                    {wholeRule(x, names)}
                  </li>
                ))}
              </ul>
            </li>
          )}
          <li>
            <TryIt grant={g.id} />
          </li>
          <li className="pt-1">
            <Link href={`/dashboard/access/audit?grant=${encodeURIComponent(g.id)}`} className="reach text-[12px] text-accent hover:underline">
              What it did →
            </Link>
          </li>
        </ul>
      )}
      <ErrorNote error={error} />
    </li>
  );
}

/** Who answers for a token no person owns: picked by name, or by a pasted id. */
function NameSomeone({ busy, onSave, onCancel }: { busy: boolean; onSave: (id: string) => Promise<void>; onCancel: () => void }) {
  const people = usePeople();
  const [typed, setTyped] = useState("");
  const list = useId();
  const { id, problem } = namedId(typed, people, "person");
  return (
    <form
      className="rise mt-3 ml-6 flex flex-wrap items-center gap-2 text-[12px] text-muted"
      onSubmit={(e) => {
        e.preventDefault();
        if (id) void onSave(id);
      }}
    >
      Who says whether it&apos;s still needed?
      <input autoFocus value={typed} onChange={(e) => setTyped(e.target.value)} list={list} placeholder="Name, email or id" className={`${input} h-7 w-48 text-[12px]`} aria-label="Who answers for it" />
      <datalist id={list}>
        {people.map((p) => (
          <option key={p.id} value={p.names[0] ?? p.id} />
        ))}
      </datalist>
      <button type="submit" disabled={busy || !id} className={btn}>
        Save
      </button>
      <button type="button" onClick={onCancel} className="text-subtle hover:text-fg">
        Cancel
      </button>
      {problem && <span className="w-full text-subtle">{problem}.</span>}
    </form>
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
      .then((c) => setCatalog(catalogFor(c, null)))
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
    void meOnce().then((m) => setAdmin(m.kind === "operator"));
  }, []);
  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      await toDo(`Change what ${g.name} may do`, () => accessApi.update(g.id, { name: name.trim(), rules }));
      await onDone();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return (
    <div className="rise mt-3 ml-6 space-y-4 rounded-lg border border-line-2 bg-raised p-4">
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
      <select value={method} onChange={(e) => setMethod(e.target.value)} className={`${input} font-mono text-[12px]`} aria-label="Method">
        {["GET", "POST", "PUT", "PATCH", "DELETE"].map((m) => (
          <option key={m}>{m}</option>
        ))}
      </select>
      <input value={path} onChange={(e) => setPath(e.target.value)} placeholder="/v1/projects/prj_…" className={`${input} min-w-0 flex-1 font-mono text-[12px] max-sm:order-first max-sm:basis-full`} aria-label="Path" />
      <button type="submit" className={btn}>
        Could it?
      </button>
      {answer && <span className="w-full font-mono text-[12px] text-muted">{answer}</span>}
    </form>
  );
}
