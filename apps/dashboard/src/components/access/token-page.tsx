import { ChevronRight } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { accessApi, productName, proposedRule, statusOf, type AgentSees, type Approval, type AuditEvent, type Grant, type Tightened } from "@/lib/access-api";
import { askSaid, EVERYTHING, wholeRule, type Names } from "@/lib/access-words";
import { toDo } from "@/lib/reauth";
import { useTitle } from "@/lib/use-title";
import { Collapse } from "../agents/animated-height";
import { Link } from "../link";
import { btn, Connecting, EmptyPanel, ErrorNote, Panel, primary } from "../ui";
import { ClientDiff } from "./client-change";
import { Saying, Sentence, useNames, usePeople } from "./names";
import { ConnectionAsks, ConnectionBody, ConnectionTile, heldBecause, isBusy, usePresets } from "./connection";
import { GrantRow } from "./overview";
import { TokenLimits } from "./token-limits";
import { AccessShell, relative, Unread } from "./shell";
import { ifMine, usePoll } from "./use-access";

/**
 * `/dashboard/access/tokens/$id`: one token in one place, as GitHub's and Cloudflare's token pages:
 * what it may do in words (resources by name), what it's allowed for a while, the approvals it
 * asked for, and its recent requests; edit, rotate and revoke at the top.
 */
export function TokenPage({ id }: { id: string }) {
  // Another token's page starts from nothing, not from the last one's answers.
  return <Token key={id} id={id} />;
}

/**
 * A held OAuth connection (docs/permissions.md, "When a client changes"): what its client says now
 * against what you consented to, and the approval that decides it. Nothing works until then.
 */
function ClientChanged({ g, change, approvals }: { g: Grant; change: NonNullable<Grant["client_changed"]>; approvals: Approval[] }) {
  const waiting = approvals.find((a) => a.method === "CLIENT" && a.state === "pending");
  return (
    <Panel title="Changed since you consented">
      <div className="p-5 text-[13px]">
        <p className="text-muted">
          {g.client?.name ?? "Its client"} says something other than what it said when you consented, so this connection is held: its tokens don&apos;t work until you approve the change or deny it (which revokes it).
        </p>
        <ClientDiff change={change} />
        <Link href={`/dashboard/access/approvals${waiting ? `?id=${waiting.id}` : ""}`} className={`${primary} mt-4 inline-flex`}>
          Review the change
        </Link>
      </div>
    </Panel>
  );
}

const NONE: Approval[] = [];

function Token({ id }: { id: string }) {
  const { data: g, error, missing, refresh } = usePoll(() => accessApi.token(id), 10_000);
  const approvals = usePoll(() => accessApi.approvals(undefined, id), 15_000);
  const networks = usePoll(() => ifMine(() => accessApi.networks(id)), 30_000);
  const sees = usePoll(() => ifMine(() => accessApi.agentSees(id)), 60_000);
  const names = useNames(usePeople(), approvals.data ?? NONE);

  const presets = usePresets();
  const live = !!g && statusOf(g) === "active";
  useTitle(g && `${g.name} · Connections`);

  return (
    <AccessShell tab="overview" at={g?.name ?? "Connection"}>
      <div className="space-y-8 pt-2 pb-16">
        {g && (
          <Unread
            reads={[
              { what: "this token", error, refresh, shown: true },
              { what: "its approvals", ...approvals, shown: approvals.data !== null },
              { what: "where it's used from", ...networks, shown: networks.data !== null },
              { what: "what an agent sees with it", ...sees, shown: sees.data !== null },
            ]}
          />
        )}
        {!g ? (
          missing ? (
            <EmptyPanel>
              <h2 className="text-[15px] font-medium">
                No token <span className="font-mono">{id}</span>
              </h2>
              <p className="max-w-md text-[13px] text-muted">It may have been revoked and removed, or the link is wrong.</p>
            </EmptyPanel>
          ) : error ? (
            <Unread reads={[{ what: "this token", error, refresh }]} />
          ) : (
            <Connecting />
          )
        ) : (
          <>
            <header className="flex items-center gap-4">
              <ConnectionTile g={g} className="size-12" />
              <div className="min-w-0">
                <h1 className="truncate text-[1.75rem] leading-[1.15] font-semibold tracking-[-0.045em]">{g.name}</h1>
                <p className="mt-0.5 text-[14px] text-muted">
                  {live ? (heldBecause(g) ?? (isBusy(g) ? "Working now" : g.last_used_at ? `Last used ${relative(g.last_used_at)}` : "Not used yet")) : statusOf(g) === "revoked" ? `Removed ${relative(g.revoked_at)}. It doesn't work any more.` : `Ended ${relative(g.expires_at)}. It doesn't work any more.`}
                </p>
              </div>
            </header>
            {live && <ConnectionAsks asks={(approvals.data ?? []).filter((a) => a.state === "pending" && a.method !== "CLIENT")} />}
            {g.client_changed && live && <ClientChanged g={g} change={g.client_changed} approvals={approvals.data ?? []} />}
            {live && <Proposed g={g} refresh={refresh} names={names} />}
            {live && (
              <div className="grid items-start gap-8 lg:grid-cols-[minmax(0,1fr)_24rem] xl:gap-12">
                <div className="min-w-0 space-y-8">
                  <ConnectionBody g={g} presets={presets} names={names} refresh={refresh} whole />
                  <Temporary g={g} refresh={refresh} names={names} />
                </div>
                <div id="limits" className="min-w-0">
                  <TokenLimits g={g} refresh={refresh} />
                </div>
              </div>
            )}
            <div className="border-y border-line">
              <Fold title="Details" hint="Its exact rules, name, secret and where it's used from">
                <div className="space-y-6">
                  <Panel title="What it may do">
                    <div className="space-y-1 p-5 text-[13px]">
                      {g.rules.map((r, i) => (
                        <p key={i} className="text-muted">
                          {wholeRule(r, names)}
                        </p>
                      ))}
                      {!g.rules.some((r) => wholeRule(r, names) === EVERYTHING) && <p className="text-[12px] text-subtle">{g.ask_otherwise ? "Anything else waits for your approval." : "Anything else is refused."}</p>}
                    </div>
                  </Panel>
                  <Panel title="Change it exactly">
                    <ul>
                      <GrantRow g={g} refresh={refresh} linked={false} />
                    </ul>
                  </Panel>
                  {live && <Tighten g={g} refresh={refresh} names={names} />}
                  {sees.data && <AgentSeesPanel sees={sees.data} />}
                  <Approvals list={approvals.data ?? []} names={names} />
                  <Networks list={networks.data ?? []} />
                </div>
              </Fold>
            </div>
          </>
        )}
      </div>
    </AccessShell>
  );
}

/**
 * "Tighten to what it used": its rules narrowed to the actions and resources its allowed requests
 * used lately (the server never proposes anything wider), applied in one click.
 */
function Tighten({
  g,
  refresh,
  names,
}: {
  g: Grant;
  refresh: () => Promise<void>;
  names: Names;
}) {
  const [t, setT] = useState<Tightened | null>(null);
  const [busy, setBusy] = useState(false);
  // A proposal is about the rules it was made from: once they change, it's gone.
  const rulesKey = JSON.stringify(g.rules);
  useEffect(() => setT(null), [rulesKey]);
  const [error, setError] = useState<string | null>(null);
  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const look = () => run(async () => setT(await accessApi.tighten(g.id)));
  const apply = () =>
    run(async () => {
      if (!t) return;
      await accessApi.applyTighten(g.id, t.from, t.days);
      setT(null);
      await refresh();
    });
  return (
    <Panel title="Tighten to what it used">
      <div className="space-y-3 p-5 text-[13px]">
        {!t ? (
          <div className="flex flex-wrap items-center gap-3">
            <p className="min-w-0 flex-1 text-muted">Narrow its rules to the actions and resources its requests used in the last 30 days.</p>
            <button onClick={look} disabled={busy} className={btn}>
              {busy ? <span className="shimmer">Reading its requests…</span> : "See what it used"}
            </button>
          </div>
        ) : !t.narrower ? (
          <p className="text-muted">
            {t.used.length === 0 ? "It made no allowed requests in the last 30 days: revoke it if nothing needs it." : "It used everything its rules allow: there's nothing to narrow."}
          </p>
        ) : (
          <>
            <p className="text-[12px] text-subtle">
              From {t.used.reduce((n, u) => n + u.count, 0)} requests over {t.days} days, it would only be able to:
            </p>
            <div className="space-y-1">
              {t.rules.map((r, i) => (
                <p key={i} className="text-muted">
                  {wholeRule(r, names)}
                </p>
              ))}
            </div>
            <div className="flex items-center gap-2">
              <button onClick={apply} disabled={busy} className={primary}>
                {busy ? <span className="shimmer">Applying…</span> : "Apply these rules"}
              </button>
              <button onClick={() => setT(null)} disabled={busy} className={btn}>
                Keep its rules
              </button>
            </div>
          </>
        )}
        <ErrorNote error={error} />
      </div>
    </Panel>
  );
}

/** What remembered approvals allow it for now, until when. */
function Temporary({
  g,
  refresh,
  names,
}: {
  g: Grant;
  refresh: () => Promise<void>;
  names: Names;
}) {
  const [error, setError] = useState<string | null>(null);
  const live = (g.temporary ?? []).filter((t) => t.until > Date.now());
  if (live.length === 0) return null;
  const takeBack = async (approval: string) => {
    setError(null);
    try {
      await accessApi.forget(g.id, approval);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <Panel title="Allowed for a while">
      <ul className="divide-y divide-line">
        {live.map((t, i) => (
          <li key={t.approval ?? i} className="flex flex-wrap items-center gap-3 px-5 py-2.5 text-[12px]">
            <span className="min-w-0 flex-1 text-muted">{wholeRule(t.rule, names)}</span>
            <span className="shrink-0 text-subtle">
              until {relative(t.until)}
              {t.approval && (
                <>
                  {" · "}
                  <Link href={`/dashboard/access/approvals?id=${encodeURIComponent(t.approval)}`} className="hover:text-fg hover:underline">
                    approved here
                  </Link>
                </>
              )}
            </span>
            {t.approval && (
              <button onClick={() => takeBack(t.approval!)} className={btn}>
                Take back
              </button>
            )}
          </li>
        ))}
      </ul>
      {error && (
        <div className="px-5 pb-3">
          <ErrorNote error={error} />
        </div>
      )}
    </Panel>
  );
}

/** Where it's been used from: a network it hasn't been used from before is told where approvals go. */
/** What an agent with this token is offered over MCP, by product: so a token can be checked as
 * narrow before an agent gets it. */
function AgentSeesPanel({ sees }: { sees: AgentSees }) {
  const [open, setOpen] = useState(false);
  if (!sees.live) return null;
  const byProduct = new Map<string, AgentSees["tools"]>();
  for (const t of sees.tools) byProduct.set(t.product, [...(byProduct.get(t.product) ?? []), t]);
  const changes = sees.tools.filter((t) => !t.read_only).length;
  return (
    <Panel
      title="What an agent sees"
      aside={
        <span className="font-mono text-[12px] text-subtle">
          {sees.tools.length} tools{sees.context_tokens ? ` · ~${sees.context_tokens.toLocaleString("en")} tokens of context` : ""}
        </span>
      }
    >
      <div className="space-y-2 p-5 text-[13px]">
        <p className="text-muted">
          Connected over MCP with this token, an agent is offered {sees.tools.length} tools ({changes} that change things)
          {sees.prompts.length > 0 ? ` and ${sees.prompts.length} prompts` : ""}. Each call is still decided by its rules.
        </p>
        <button onClick={() => setOpen((o) => !o)} className="min-h-6 text-[12px] text-accent hover:underline" aria-expanded={open}>
          {open ? "Hide the list" : "Show the list"}
        </button>
        {open && (
          <ul className="rise space-y-2">
            {[...byProduct.entries()].map(([product, tools]) => (
              <li key={product}>
                <p className="text-[12px] font-medium">{productName(product)}</p>
                <p className="mt-0.5 font-mono text-[12px] leading-relaxed text-subtle">
                  {tools.map((t) => (
                    <span key={t.name} className={t.destructive ? "text-accent" : t.read_only ? "" : "text-fg"}>
                      {t.name}{" "}
                    </span>
                  ))}
                </p>
              </li>
            ))}
            {sees.prompts.length > 0 && (
              <li>
                <p className="text-[12px] font-medium">Prompts</p>
                <p className="mt-0.5 font-mono text-[12px] text-subtle">{sees.prompts.map((p) => p.name).join(" ")}</p>
              </li>
            )}
          </ul>
        )}
      </div>
    </Panel>
  );
}

function Networks({ list }: { list: { network: string; first_at: number; last_at: number }[] }) {
  if (list.length === 0) return null;
  return (
    <Panel title="Where it's used from">
      <ul className="divide-y divide-line">
        {list.map((n) => (
          <li key={n.network} className="flex items-center gap-3 px-5 py-2 text-[12px]">
            <span className="min-w-0 flex-1 truncate font-mono text-[12px] text-muted">{n.network}</span>
            <span className="shrink-0 text-subtle">
              first {relative(n.first_at)} · last {relative(n.last_at)}
            </span>
          </li>
        ))}
      </ul>
    </Panel>
  );
}

function Approvals({ list, names }: { list: Approval[]; names: Names }) {
  if (list.length === 0) return null;
  return (
    <Panel title="Approvals it asked for">
      <ul className="divide-y divide-line">
        {list.slice(0, 20).map((a) => (
          <li key={a.id} className="flex items-baseline gap-3 px-5 py-2 text-[12px]">
            <span className="min-w-0 flex-1 text-[13px] leading-5 text-muted [overflow-wrap:anywhere]">
              <Saying {...askSaid(a, names)} />
            </span>
            <Link href={`/dashboard/access/approvals?id=${encodeURIComponent(a.id)}`} className={`shrink-0 hover:underline ${a.state === "pending" ? "text-accent" : "text-subtle"}`}>
              {a.state === "pending" ? "Decide" : relative(a.decided_at ?? a.created_at)}
            </Link>
          </li>
        ))}
      </ul>
    </Panel>
  );
}

/**
 * What a refused request proposed (roll's `widen` link: `?add=product:action&id=…`): the person
 * allows it, has it ask each time, or lets it be. Nothing changes until they choose.
 */
function Proposed({
  g,
  refresh,
  names,
}: {
  g: Grant;
  refresh: () => Promise<void>;
  names: Names;
}) {
  const [search, setSearch] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => setSearch(window.location.search), []);
  const allow = proposedRule(search, "allow");
  if (!allow) return null;
  const dismiss = () => {
    window.history.replaceState(null, "", window.location.pathname);
    setSearch("");
  };
  const add = async (effect: "allow" | "ask") => {
    setBusy(true);
    setError(null);
    try {
      await toDo(`Change what ${g.name} may do`, () => accessApi.update(g.id, { rules: [...g.rules, proposedRule(search, effect)!] }));
      dismiss();
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Panel title="Asked for">
      <div className="space-y-3 p-5 text-[13px]">
        <p className="text-muted">A request with this token was refused. Let it do this too?</p>
        <p>{wholeRule(allow, names)}</p>
        <div className="flex flex-wrap items-center gap-2">
          <button onClick={() => void add("allow")} disabled={busy} className={primary}>
            Allow
          </button>
          <button onClick={() => void add("ask")} disabled={busy} className={btn}>
            Ask me each time
          </button>
          <button onClick={dismiss} disabled={busy} className="min-h-6 text-[12px] text-muted hover:text-fg">
            Not now
          </button>
        </div>
        <ErrorNote error={error} />
      </div>
    </Panel>
  );
}

/** A line that opens what's rarely needed. */
function Fold({ title, hint, children }: { title: string; hint: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <section>
      <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="group flex w-full items-center gap-3 py-3.5 text-left text-[13.5px]">
        <span className="font-medium">{title}</span>
        <span className="min-w-0 truncate text-subtle max-sm:hidden">{hint}</span>
        <ChevronRight className={`ml-auto size-4 shrink-0 text-subtle transition-transform duration-150 group-hover:text-fg motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
      </button>
      <Collapse open={open}>
        <div className="pb-6">{children}</div>
      </Collapse>
    </section>
  );
}
