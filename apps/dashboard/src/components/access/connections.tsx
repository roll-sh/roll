import { ChevronRight, Globe, KeyRound, ListChecks, Plug, ScrollText, Server, ShieldCheck, Trash2, type LucideIcon } from "lucide-react";
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { accessApi, ACTIVE_TOKENS, tokenSearch, type Approval, type AuditEvent, type Grant, type Preset } from "@/lib/access-api";
import { didOf, sumOf, SPANS, touchedBy, type Span, type Touched } from "@/lib/access-lanes";
import type { Names } from "@/lib/access-words";
import { useSession } from "@/lib/accounts-api";
import { useWorkspace } from "@/lib/workspace-store";
import { Collapse } from "../agents/animated-height";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "../agents/provider-marks";
import { Segmented } from "../agents/ui/toggle-group";
import { Tips } from "../hover";
import { Link } from "../link";
import { Connecting, input } from "../ui";
import { ConnectionAsks, ConnectionBody, ConnectionTile, didSaid, heldBecause, isBusy, levelName, usePresets } from "./connection";
import { Axis, Lane, ThingFace } from "./lanes";
import { MachineClients } from "./machine-clients";
import { McpServers } from "./mcp-servers";
import { Saying, useNames, usePeople } from "./names";
import { ConnectPanel, OldGrants, Pager, useSettled, Workloads } from "./overview";
import { AccessShell, relative, Unread, usePoll } from "./shell";
import { ifMine } from "./use-access";
import { useIsAdmin } from "./use-admin";
import { useWaiting } from "./use-waiting";
import { useWork } from "./use-work";
import { WaitingRows } from "./waiting-list";

/** More than this many and a search is worth its line. */
const MANY = 8;
const PAGE = 50;
/** Who, their lane, how much they may do, and what opens the row: the same on the hours over the lanes and on every row. */
const COLUMNS = "lg:grid lg:grid-cols-[17rem_minmax(0,1fr)_6rem_1rem] lg:gap-x-6 xl:grid-cols-[21rem_minmax(0,1fr)_6rem_1rem]";

type Work = NonNullable<ReturnType<typeof useWork>["data"]>;

/**
 * `/dashboard/access`: every agent, app and key that's connected (the header's button connects
 * one), each with a lane of what it did up to now. A row opens to change or remove it. What's
 * rarely needed is under the lanes.
 */
export function Connections() {
  const [typed, setTyped] = useState("");
  const search = useSettled(typed.trim());
  const [cursors, setCursors] = useState<string[]>([]);
  const after = cursors.at(-1);
  const list = usePoll(() => accessApi.tokens({ ...tokenSearch(search), status: ACTIVE_TOKENS, after, limit: PAGE }), 10_000, `${search}\n${after ?? ""}`);
  const [picked, setPicked] = useState<Span | null>(null);
  const work = useWork(picked ?? "day");
  const machines = usePoll(() => ifMine(accessApi.machineClients), 30_000);
  const waits = useWaiting();
  const presets = usePresets();
  const people = usePeople();
  const names = useNames(people);
  const admin = useIsAdmin();
  const ws = useWorkspace();
  const [lit, setLit] = useState<string | null>(null);

  // Everything happened within the hour (the first agent was just connected): a day would show it as one mark.
  const all = work.data;
  const short = !picked && !!all?.rows.length && all.to - all.rows[all.rows.length - 1].at < SPANS.hour.ms * 0.9;
  const span: Span = picked ?? (short ? "hour" : "day");
  const by = useMemo(() => {
    const m = new Map<string, AuditEvent[]>();
    for (const e of all?.rows ?? []) m.set(e.grant_id!, [...(m.get(e.grant_id!) ?? []), e]);
    return m;
  }, [all]);
  const touched = useCallback((e: AuditEvent) => touchedBy(e, ws, names), [ws, names]);
  const things = useMemo(() => thingsOf(all?.rows ?? [], touched), [all, touched]);
  const sum = useMemo(() => sumOf(all?.rows ?? [], span), [all, span]);

  // Machine clients' own connections are listed with them, in the fold.
  const apart = new Set((machines.data ?? []).map((c) => c.grant.id));
  const rows = (list.data?.tokens ?? []).filter((g) => !apart.has(g.id));
  const shown = new Set(rows.map((g) => g.id));
  const mine = (g: Grant) => waits.requests.filter((a) => a.grant_id === g.id);
  // What waits from somebody who has no row here: a person's ask for a role, a project's secrets and previews.
  const others = waits.requests.filter((a) => !shown.has(a.grant_id));
  // Whoever waits for a yes is first, then whoever worked last.
  const sorted = [...rows].sort((a, b) => Number(mine(b).length > 0) - Number(mine(a).length > 0) || (b.last_used_at ?? b.created_at) - (a.last_used_at ?? a.created_at));
  const refresh = async () => void (await Promise.all([list.refresh(), work.refresh(), waits.again()]));
  const paged = cursors.length > 0 || !!list.data?.next;
  // Once there are many it stays, while a search is read and when it's cleared.
  const [find, setFind] = useState(false);
  if (!find && (rows.length > MANY || paged)) setFind(true);

  return (
    <AccessShell tab="overview">
      <div className="pb-16">
        <div className="space-y-6">
          {sorted.length > 0 && (
            <header className="pt-2">
              <div className="flex flex-wrap items-start justify-between gap-x-8 gap-y-4">
                <div className="min-w-0">
                  <h1 className="text-[26px] leading-tight font-semibold tracking-[-0.04em] sm:text-[32px]">{all ? sum.title : "\u00a0"}</h1>
                  <p className="mt-1.5 text-[14px] text-muted">{all ? (sum.parts.length ? sum.parts.join(", ").replace(/^./, (c) => c.toUpperCase()) : "Nobody was here.") : "\u00a0"}</p>
                </div>
                <Segmented label="How far back" value={span} onChange={setPicked} options={(Object.keys(SPANS) as Span[]).map((s) => ({ value: s, label: SPANS[s].label }))} />
              </div>
              <Things things={things} lit={lit} light={setLit} />
            </header>
          )}
          <Unread
            reads={[
              { what: "your connections", error: list.error, refresh: list.refresh, shown: list.data !== null },
              { what: "what they did", error: work.error, refresh: work.refresh, shown: all !== null },
              { what: "what waits for you", error: waits.error?.message ?? null, refresh: async () => void waits.again(), shown: waits.known },
            ]}
          />
          {(others.length > 0 || waits.secrets.length > 0 || waits.previews.length > 0) && (
            <section aria-label="Waiting for you" className="rise rounded-[11px] border border-accent/40 bg-accent/[0.07]">
              <WaitingRows requests={others} secrets={waits.secrets} previews={waits.previews} most={5} />
            </section>
          )}
          {find && (
            <input
              value={typed}
              onChange={(e) => {
                setTyped(e.target.value);
                setCursors([]);
              }}
              placeholder="Find one by name, or paste a key"
              aria-label="Find a connection"
              spellCheck={false}
              autoComplete="off"
              className={`${input} w-full`}
            />
          )}
          {list.data === null ? (
            !list.error && <Connecting shape="lines" />
          ) : (
            <section aria-label="Connected">
              {sorted.length > 0 ? (
                <>
                  <div className={`${COLUMNS} border-b border-line-2`}>
                    <p className="self-end pb-1.5 text-[11.5px] text-subtle max-lg:hidden">{paged || typed ? "" : `${rows.length} connected`}</p>
                    <Axis span={span} to={all?.to ?? Date.now()} />
                  </div>
                  <Tips>
                    <ul>
                      {sorted.map((g) => (
                        <Row key={g.id} g={g} asks={mine(g)} did={by.get(g.id) ?? NOTHING} work={all} span={span} touched={touched} lit={lit} presets={presets} names={names} refresh={refresh} />
                      ))}
                    </ul>
                  </Tips>
                </>
              ) : typed ? (
                <p className="py-20 text-center text-[13.5px] text-muted">Nothing is called that.</p>
              ) : (
                <Nobody />
              )}
              {paged && <Pager newer={cursors.length ? () => setCursors((c) => c.slice(0, -1)) : undefined} older={list.data.next ? () => setCursors((c) => [...c, list.data!.next!]) : undefined} />}
            </section>
          )}
        </div>

        <More admin={admin === true}>
          {{
            hand: <ConnectPanel />,
            servers: (
              <div className="grid items-start gap-6 xl:grid-cols-2 [&>*]:min-w-0">
                <McpServers admin={admin === true} />
                {machines.data && <MachineClients clients={machines.data} refresh={async () => void (await Promise.all([list.refresh(), machines.refresh()]))} />}
                <Workloads />
              </div>
            ),
            removed: <OldGrants search="" />,
          }}
        </More>
      </div>
    </AccessShell>
  );
}
const NOTHING: AuditEvent[] = [];

/** Before the first one: what this page will be, with its lanes still empty. */
function Nobody() {
  const to = Date.now();
  return (
    <>
      <h1 className="pt-2 text-[26px] leading-tight font-semibold tracking-[-0.04em] sm:text-[32px]">Nothing is connected yet</h1>
      <p className="mt-1.5 mb-8 text-[14px] text-muted">Connect an agent, and what it does in roll shows up here as it happens.</p>
      <div aria-hidden>
        <div className={`${COLUMNS} border-b border-line-2`}>
          <span className="max-lg:hidden" />
          <Axis span="day" to={to} />
        </div>
        {[ClaudeLogo, OpenAILogo, CursorLogo].map((Mark, i) => (
          <div key={i} className={`border-b border-line-2 max-lg:pt-3.5 lg:h-19 ${COLUMNS}`}>
            <span className="flex items-center gap-3.5 opacity-50">
              <span className="grid size-10 shrink-0 place-items-center rounded-[11px] border border-dashed border-line-3 text-muted">
                <Mark className="size-5" />
              </span>
              <span className="h-2 rounded-full bg-fg/[0.08]" style={{ width: [112, 72, 88][i] }} />
            </span>
            <div className="max-lg:mt-2 max-lg:h-13">
              <Lane name="" rows={NOTHING} span="day" to={to} readFrom={0} busy={false} touched={() => ({ key: "", product: null })} names={{ thing: () => undefined, project: () => undefined, person: () => undefined, approval: () => undefined }} lit={null} />
            </div>
          </div>
        ))}
      </div>
    </>
  );
}

/** A thing they worked on, and how often: its changes count before looks. */
type Counted = Touched & { name: string; changes: number; looks: number };

/** What they worked on, the most changed first. What has no name any more is only on the lanes. */
function thingsOf(rows: AuditEvent[], touched: (e: AuditEvent) => Touched): Counted[] {
  const m = new Map<string, Counted>();
  for (const e of rows) {
    const t = touched(e);
    if (!t.name) continue;
    const c = m.get(t.key) ?? { ...t, name: t.name, changes: 0, looks: 0 };
    const did = didOf(e);
    if (did === "looked") c.looks++;
    else if (did !== "refused" && did !== "asked") c.changes++;
    m.set(t.key, c);
  }
  return [...m.values()].sort((a, b) => b.changes - a.changes || b.looks - a.looks);
}

/** The things themselves, with their logos. Pointing at one shows on the lanes who was at it, a press keeps it so. */
function Things({ things, lit, light }: { things: Counted[]; lit: string | null; light: (key: string | null) => void }) {
  const [kept, keep] = useState<string | null>(null);
  const [whole, setWhole] = useState(false);
  if (!things.length) return null;
  const shown = whole ? things : things.slice(0, 9);
  return (
    <div role="group" aria-label="What they worked on" className="mt-5 flex flex-wrap gap-1.5" onPointerLeave={() => light(kept)}>
      {shown.map((t) => (
        <button
          key={t.key}
          type="button"
          title={t.changes ? `${t.changes} ${t.changes === 1 ? "change" : "changes"}` : "Only looked at"}
          aria-pressed={kept === t.key}
          onPointerEnter={(e) => e.pointerType !== "touch" && light(t.key)}
          onFocus={(e) => e.target.matches(":focus-visible") && light(t.key)}
          onBlur={() => light(kept)}
          onClick={() => {
            const to = kept === t.key ? null : t.key;
            keep(to);
            light(to);
          }}
          className={`flex h-8 max-w-64 items-center gap-2 rounded-full pr-3 pl-2.5 text-[13px] transition-[background-color,opacity] duration-150 ${lit === t.key ? "bg-fg/[0.13]" : "bg-fg/[0.06] hover:bg-fg/[0.13]"} ${lit !== null && lit !== t.key ? "opacity-50" : ""}`}
        >
          <ThingFace of={t} size={14} />
          <span className="truncate">{t.name}</span>
          <span className="text-[12px] text-subtle tabular-nums">{t.changes || ""}</span>
        </button>
      ))}
      {things.length > shown.length && (
        <button type="button" onClick={() => setWhole(true)} className="h-8 rounded-full px-3 text-[13px] text-muted hover:text-fg">
          {things.length - shown.length} more
        </button>
      )}
    </div>
  );
}

function Row({ g, asks, did, work, span, touched, lit, presets, names, refresh }: { g: Grant; asks: Approval[]; did: AuditEvent[]; work: Work | null; span: Span; touched: (e: AuditEvent) => Touched; lit: string | null; presets: Preset[]; names: Names; refresh: () => Promise<void> }) {
  const [open, setOpen] = useState(false);
  const held = heldBecause(g);
  // Whose it is, when it isn't yours.
  const session = useSession();
  const owner = g.user && !(session.status === "signed_in" && session.user.id === g.user) ? names.person(g.user) : undefined;
  const busy = isBusy(g) && !held;
  return (
    <li className="border-b border-line-2">
      {/* The button reaches over the whole row; the marks on the lane lie above it. */}
      <div className={`group relative transition-colors duration-150 hover:bg-fg/[0.02] max-lg:pt-3.5 lg:h-19 ${COLUMNS}`}>
        <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="flex w-full min-w-0 items-center gap-3.5 text-left after:absolute after:inset-0 max-lg:pr-6">
          <ConnectionTile g={g} />
          <span className="min-w-0 flex-1">
            <span className="flex min-w-0 items-baseline gap-2">
              <span title={g.name} className="truncate text-[15px] font-medium tracking-[-0.01em]">
                {g.name}
              </span>
              {owner && <span className="shrink-0 text-[13px] text-subtle">{owner}</span>}
              <span className="ml-auto shrink-0 text-[13px] text-muted lg:hidden">{levelName(g)}</span>
            </span>
            <span className={`mt-0.5 flex min-w-0 gap-2 text-[13px] ${held && g.decoy && g.last_used_at ? "text-danger" : "text-muted"}`}>
              <span className="truncate [&_*]:font-normal">{asks.length ? <span className="text-accent">Waiting for you</span> : (held ?? (did[0] ? <Saying {...didSaid(did[0], names)} /> : g.last_used_at ? `Last here ${relative(g.last_used_at)}` : "Not used yet"))}</span>
              {did[0] && !held && !asks.length && !busy && <span className="shrink-0 text-subtle">{relative(did[0].at)}</span>}
            </span>
          </span>
        </button>
        <div className="pointer-events-none relative z-10 max-lg:mt-2 max-lg:h-13">{work && <Lane key={span} name={g.name} rows={did} span={span} to={work.to} readFrom={work.from} busy={busy} touched={touched} names={names} lit={lit} />}</div>
        <span className="self-center text-[13.5px] max-lg:hidden">{levelName(g)}</span>
        <ChevronRight aria-hidden className={`size-4 self-center text-subtle transition-transform duration-150 group-hover:text-fg max-lg:absolute max-lg:top-6 max-lg:right-0 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
      </div>
      {asks.length > 0 && (
        <div className="my-4 lg:ml-[3.375rem]">
          <ConnectionAsks asks={asks} />
        </div>
      )}
      <Collapse open={open}>
        <div className="pt-6 pb-8 lg:pl-[3.375rem]">
          <ConnectionBody g={g} presets={presets} names={names} refresh={refresh} />
        </div>
      </Collapse>
    </li>
  );
}

type Opens = "hand" | "servers" | "removed";
type Entry = { title: string; hint: string; icon: LucideIcon } & ({ href: string } | { opens: Opens });

/** What's rarely needed: other pages, and what opens right here. A link to `#mcp-servers`, or a sign-in's way back, opens it. */
function More({ admin, children }: { admin: boolean; children: Record<Opens, ReactNode> }) {
  const [open, setOpen] = useState<Opens | null>(null);
  useEffect(() => {
    const q = new URLSearchParams(window.location.search);
    if (window.location.hash === "#mcp-servers" || q.has("mcp") || q.has("mcp_connect")) setOpen("servers");
  }, []);
  const entries: Entry[] = [
    { title: "Everything they did", hint: "The whole log, to search and download", icon: ScrollText, href: "/dashboard/access/audit" },
    { title: "What you allowed", hint: "Every time one asked you first", icon: ListChecks, href: "/dashboard/access/approvals" },
    { title: "Make a key", hint: "For scripts and CI: they can't sign in", icon: KeyRound, href: "/dashboard/access/new" },
    { title: "Connect a website", hint: "One that signs in to roll for you", icon: Globe, href: "/dashboard/access/site" },
    ...(admin ? [{ title: "Rules for your team", hint: "What nobody's agent may do", icon: ShieldCheck, href: "/dashboard/access/policy" }] : []),
    { title: "Set it up by hand", hint: "The MCP address, for each agent", icon: Plug, opens: "hand" },
    { title: "MCP servers and machines", hint: "What agents reach through roll, and CI", icon: Server, opens: "servers" },
    { title: "Removed", hint: "Connections that ended", icon: Trash2, opens: "removed" },
  ];
  const look = "flex w-full items-start gap-3 rounded-xl px-3 py-2.5 text-left transition-colors duration-150 hover:bg-fg/[0.05]";
  const inside = ({ title, hint, icon: Icon }: Entry) => (
    <>
      <Icon aria-hidden className="mt-0.5 size-4 shrink-0 text-muted" strokeWidth={1.5} />
      <span className="min-w-0">
        <span className="block text-[13.5px] font-medium">{title}</span>
        <span className="block text-[13px] text-subtle">{hint}</span>
      </span>
    </>
  );
  return (
    <section aria-label="More about connections" className="mt-12">
      <div className="-mx-3 grid gap-1 sm:grid-cols-2 xl:grid-cols-4">
        {entries.map((e) =>
          "href" in e ? (
            <Link key={e.title} href={e.href} className={look}>
              {inside(e)}
            </Link>
          ) : (
            <button key={e.title} type="button" aria-expanded={open === e.opens} onClick={() => setOpen(open === e.opens ? null : e.opens)} className={`${look} ${open === e.opens ? "bg-fg/[0.07]" : ""}`}>
              {inside(e)}
            </button>
          ),
        )}
      </div>
      {open && (
        <div key={open} className="rise pt-6">
          {children[open]}
        </div>
      )}
    </section>
  );
}
