import { useReducedMotion } from "@roll/brand";
import { ChevronDown, ChevronRight, MessageCircleQuestion, MoreHorizontal, Plus, Square } from "lucide-react";
import { Suspense, useEffect, useLayoutEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { onDemand } from "@/components/on-demand";
import { createPortal } from "react-dom";
import { useInbox } from "@/lib/bots-inbox";
import { botAppHref, INBOX_HREF, openTeammate, sameView, useTeammatePanel, type PanelView } from "@/lib/bots-panel";
import { putTeamChat, putTeamSession, rosterLine, teamRows, useTeam, type TeamRow } from "@/lib/bots-team";
import { planOf, planProgress, subjectLine } from "@/lib/bot-state";
import { groupTeams, type Grouped } from "@/lib/bot-together";
import { useViewer } from "@/lib/viewer";
import { useOperatorToken } from "@/lib/code-token";
import { Link } from "@/components/link";
import { openNewBot } from "./new-bot-open";
import { colorVars, useBotColor } from "@/lib/bot-color";
import { Clock, Countdown } from "./clock";

/** A row's menu, with its code (Base UI's) loaded the first time one opens. */
const RowMenu = onDemand(() => import("./bot-row-menu").then((m) => m.RowMenu));

/** How many rows show before "Show all". */
const FIRST = 8;
// Only fetch the shapes and motion when the roster has a head to show.
const BotAvatar = onDemand(() => import("./bot-avatar").then((m) => m.BotAvatar));
const HEAD = 28;

function RosterHead({ row }: { row: TeamRow }) {
  const { owner, handle, avatar } = row.bot;
  return (
    <Suspense fallback={<span aria-hidden className="shrink-0" style={{ width: HEAD, height: HEAD }} />}>
      <BotAvatar owner={owner} handle={handle} avatar={avatar} size={HEAD} state={row.state} activity={row.activity} asleep={row.asleep} />
    </Suspense>
  );
}

/** The managers whose teams the viewer folded, kept in this browser. */
const FOLDED = "roll.bots.folded";
function readFolded(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(FOLDED) ?? "[]");
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}
function useFolded(): [ReadonlySet<string>, (id: string) => void] {
  const [folded, setFolded] = useState<string[]>([]);
  useEffect(() => setFolded(readFolded()), []);
  const toggle = (id: string) =>
    setFolded((f) => {
      const next = f.includes(id) ? f.filter((x) => x !== id) : [...f, id];
      try {
        localStorage.setItem(FOLDED, JSON.stringify(next));
      } catch {
        // Not kept; it still folds on this page.
      }
      return next;
    });
  return [new Set(folded), toggle];
}

/** Bots this tab has shown in the roster: one that wasn't, arriving later (just made), slides in. */
const shownBots = new Set<string>();
let rosterSeeded = false;

/**
 * The sidebar's Bots (docs/code/bots.md §10.2): the viewer's bots as a messenger's roster, on every
 * page. Each row is the bot's living head, its name, the time of its chat's last line, and one
 * quiet line under them: what it's doing right now while it works, asks or waits (with a clock or a
 * countdown); why it can't run; else the last line of the viewer's chat with it ("You: …"), or what
 * it does when they never wrote to it. Replies they haven't read show as an accent count, the name
 * a step brighter. Asking you first, then working, on hold, idle, off, the latest talked-to first
 * within each; a row that changes place slides there. Needs you sits at the top while anything
 * waits on the viewer. A row opens the bot's chat in the teammate panel beside the page; a
 * right-click or its "…" has the rest. Nothing where this roll has no bots or nobody's signed in.
 */
export function SidebarBots() {
  const viewer = useViewer();
  const operator = useOperatorToken();
  const team = useTeam();
  const inbox = useInbox(viewer.status === "signed_in");
  const panel = useTeammatePanel();
  const [all, setAll] = useState(false);
  const [folded, fold] = useFolded();
  // The count the Needs you row keeps while it folds away.
  const shownAsks = useRef(0);
  const now = Math.floor(Date.now() / 1000);
  // Grown in (its height, then there) the first time the team is read; on later pages it's simply there.
  const ready = team.status === "ready";
  if (viewer.status === "signed_in" && !viewer.user && operator) return <NotAPerson />;
  if (viewer.status !== "signed_in" || team.status === "absent") return null;
  const sorted = teamRows(team, inbox.items, now, undefined, inbox.status === "ready" ? viewer.handle : null);
  // A manager's team sits under it (bots.md §5.11), folded where the viewer folded it.
  const rows = groupTeams(sorted, (r) => r.bot, (id) => folded.has(id));
  const asks = inbox.items.length;
  if (asks) shownAsks.current = asks;
  const first = rows.slice(0, FIRST);
  const rest = rows.slice(FIRST);
  const current = panel.open ? panel.view : null;
  return (
    <section aria-label="Bots" className={`grid shrink-0 transition-[grid-template-rows,opacity] duration-200 ease-out motion-reduce:transition-none ${ready ? "grid-rows-[1fr] opacity-100" : "grid-rows-[0fr] opacity-0"}`}>
      {/* Its clip box takes in the sidebar's gutter, where a manager's fold sits. */}
      <div className="-ml-2.5 min-h-0 overflow-hidden pl-2.5">
        <div className="mt-4 flex items-center justify-between px-2 pb-1 text-[11px] font-medium text-subtle">
          <span className="flex items-center gap-1.5">
            Bots
            {asks > 0 && (
              <span className="font-mono text-[10.5px] text-accent tabular-nums" aria-label={`${asks} waiting for you`}>
                {asks}
              </span>
            )}
          </span>
          <button type="button" onClick={() => openNewBot()} aria-label="New bot" title="New bot" className="grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
            <Plus className="size-3.5" />
          </button>
        </div>
        {/* Folds away (200 ms) when the last request is answered, so the rows under it glide up rather than jump. */}
        <div className={`grid transition-[grid-template-rows,opacity] duration-200 ease-out motion-reduce:transition-none ${asks > 0 ? "grid-rows-[1fr] opacity-100" : "grid-rows-[0fr] opacity-0"}`} inert={asks === 0}>
          <div className="min-h-0 overflow-hidden">
            <PanelLink
              view={{ kind: "inbox" }}
              href={INBOX_HREF}
              current={sameView(current, { kind: "inbox" })}
              className="mb-px flex h-8 items-center gap-2.5 rounded-lg px-2 text-[12.5px]"
            >
              <span className="grid size-[28px] shrink-0 place-items-center">
                <MessageCircleQuestion className="size-4 text-accent" />
              </span>
              <span className="min-w-0 flex-1 truncate font-medium">Needs you</span>
              <span className="font-mono text-[10.5px] text-accent tabular-nums">{asks || shownAsks.current}</span>
            </PanelLink>
          </div>
        </div>
        {ready && !rows.length ? (
          <button type="button" onClick={() => openNewBot()} className="block w-full rounded-lg border border-dashed border-line-2 px-2 py-2 text-left text-[12px] text-muted transition-colors hover:border-line-3 hover:text-fg">
            Make your first bot
          </button>
        ) : (
          <Rows rows={first} current={current} folded={folded} onFold={fold} />
        )}
        {rest.length > 0 && (
          <>
            <div className={`grid transition-[grid-template-rows] duration-200 ease-out motion-reduce:transition-none ${all ? "grid-rows-[1fr]" : "grid-rows-[0fr]"}`} inert={!all}>
              <div className="-ml-2.5 min-h-0 overflow-hidden pl-2.5">
                <Rows rows={rest} current={current} folded={folded} onFold={fold} />
              </div>
            </div>
            <button
              type="button"
              onClick={() => setAll((a) => !a)}
              aria-expanded={all}
              className="flex h-7 w-full items-center gap-1.5 rounded-md px-2 text-[11px] text-subtle transition-colors hover:text-fg"
            >
              <ChevronDown className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${all ? "rotate-180" : ""}`} />
              {all ? "Show fewer" : `Show all ${sorted.length}`}
            </button>
          </>
        )}
      </div>
    </section>
  );
}

/**
 * The operator's token where the roster would be: bots are a person's, and the token isn't one.
 * One quiet line to becoming the person who holds the owner (docs/accounts.md, "Claiming an owner").
 */
function NotAPerson() {
  return (
    <p className="mt-4 px-2 text-[11.5px] leading-snug text-subtle">
      Bots are a person&apos;s.{" "}
      <Link href="/dashboard/people?yourself=1" className="text-accent hover:underline">
        Sign in as yourself
      </Link>
      , you stay admin.
    </p>
  );
}

/**
 * The rows, in order. A row that moves (it started asking, it went idle) slides from where it was
 * to where it is (220 ms, ease-out; still with reduced motion), never jumps.
 */
function Rows({ rows, current, folded, onFold }: { rows: Grouped<TeamRow>[]; current: PanelView | null; folded: ReadonlySet<string>; onFold: (id: string) => void }) {
  const list = useRef<HTMLUListElement>(null);
  const tops = useRef(new Map<string, number>());
  const reduced = useReducedMotion();
  const order = rows.map((r) => r.item.bot.id).join();
  // The first roster this tab draws is simply there; a bot that joins it later slides in.
  const fresh = rosterSeeded ? rows.filter((r) => !shownBots.has(r.item.bot.id)).map((r) => r.item.bot.id) : [];
  useEffect(() => {
    for (const r of rows) shownBots.add(r.item.bot.id);
    rosterSeeded = true;
  });
  useLayoutEffect(() => {
    const el = list.current;
    if (!el) return;
    const items = [...el.querySelectorAll<HTMLElement>(":scope > li[data-id]")];
    const next = new Map(items.map((li) => [li.dataset.id!, li.offsetTop]));
    if (!reduced)
      for (const li of items) {
        const was = tops.current.get(li.dataset.id!);
        const dy = was === undefined ? 0 : was - li.offsetTop;
        if (!dy) continue;
        li.style.transition = "none";
        li.style.transform = `translateY(${dy}px)`;
        void li.offsetHeight;
        li.style.transition = "transform 220ms cubic-bezier(0.23,1,0.32,1)";
        li.style.transform = "";
      }
    tops.current = next;
  }, [order, reduced]);
  return (
    <ul ref={list} className="relative flex flex-col gap-px">
      {rows.map(({ item: r, depth, team }) => (
        <li key={r.bot.id} data-id={r.bot.id} data-depth={depth || undefined} className={`group/row relative ${fresh.includes(r.bot.id) ? "bot-row-in" : ""}`} style={depth ? { paddingLeft: depth * 14 } : undefined}>
          {/* A report hangs off its manager on a hairline. */}
          {depth > 0 && <span aria-hidden className="absolute top-0 bottom-0 w-px bg-line" style={{ left: depth * 14 - 3 }} />}
          <BotRowView row={r} depth={depth} team={team} folded={folded.has(r.bot.id)} onFold={team ? () => onFold(r.bot.id) : undefined} current={current?.kind === "bot" && current.owner.toLowerCase() === r.bot.owner.toLowerCase() && current.handle.toLowerCase() === r.bot.handle.toLowerCase()} />
        </li>
      ))}
    </ul>
  );
}

/**
 * A link that opens the panel: a click opens it beside the page (the address stays the page's),
 * and the address is the panel's expanded form, for a new tab, a copy or a middle click.
 */
function PanelLink({ view, href, current, className, children, label, onClick, tint, style, ...rest }: { view: PanelView; href: string; current: boolean; className: string; children: ReactNode; label?: string; tint?: string; ref?: React.Ref<HTMLAnchorElement> } & Omit<React.AnchorHTMLAttributes<HTMLAnchorElement>, "href" | "className">) {
  const open = (e: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(e);
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    openTeammate(view);
  };
  return (
    <a
      {...rest}
      href={href}
      onClick={open}
      aria-label={label}
      aria-current={current ? "true" : undefined}
      style={tint ? { ...style, ["--tint" as string]: tint } : style}
      className={`${className} outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 ${
        // A bot's row takes a faint tint of its colour where it's hovered and where it's open.
        tint
          ? current
            ? "bg-[color-mix(in_oklab,var(--tint)_11%,transparent)] text-fg inset-shadow-highlight"
            : "text-fg/90 hover:bg-[color-mix(in_oklab,var(--tint)_7%,transparent)]"
          : current
            ? "bg-fg/[0.06] text-fg inset-shadow-highlight"
            : "text-fg/90 hover:bg-fg/[0.035]"
      }`}
    >
      {children}
    </a>
  );
}

function BotRowView({ row: r, current, depth = 0, team = 0, folded = false, onFold }: { row: TeamRow; current: boolean; depth?: number; team?: number; folded?: boolean; onFold?: () => void }) {
  const b = r.bot;
  const ref = useRef<HTMLAnchorElement>(null);
  const card = useHoverCard(ref);
  const view: PanelView = { kind: "bot", owner: b.owner, handle: b.handle };
  const line = rosterLine(r);
  const unread = r.chat?.unread ?? 0;
  const label = `${b.display_name}${unread ? `, ${unread} unread` : ""}${line ? `: ${line.text}` : ""}`;
  const color = useBotColor(b.owner, b.handle, b.avatar);
  const [menu, setMenu] = useState<{ x: number; y: number } | "button" | null>(null);
  const more = useRef<HTMLButtonElement>(null);
  const now = Math.floor(Date.now() / 1000);
  const at = r.chat?.last?.at ?? null;
  return (
    <>
      <PanelLink
        ref={ref}
        view={view}
        href={botAppHref(b.owner, b.handle)}
        current={current}
        label={label}
        tint={colorVars(color).fill}
        className="flex h-[44px] items-center gap-2.5 rounded-lg px-2"
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu({ x: e.clientX, y: e.clientY });
        }}
        {...card.trigger}
      >
        <RosterHead row={r} />
        <span className="min-w-0 flex-1 leading-tight">
          <span className="flex items-baseline gap-1.5">
            <span className={`truncate text-[12.5px] ${unread ? "font-semibold text-fg" : r.kind === "off" ? "font-medium text-muted" : "font-medium"}`}>{b.display_name}</span>
            {team > 0 && (
              <span className="shrink-0 font-mono text-[10.5px] text-subtle tabular-nums" aria-label={`a team of ${team}`}>
                {team}
              </span>
            )}
            {/* The time, or its clock while it works; the "…" takes its place under the pointer. */}
            <span className="ml-auto shrink-0 transition-opacity duration-150 group-hover/row:opacity-0 group-focus-within/row:opacity-0">
              {r.since !== null && r.kind === "working" ? <Clock from={r.since} running now={now} className="!text-[10.5px] text-subtle" /> : at ? <span className="font-mono text-[10.5px] text-subtle tabular-nums">{shortTime(at, now)}</span> : null}
            </span>
          </span>
          <span className="mt-0.5 flex min-w-0 items-center gap-1.5">
            <RowLine row={r} line={line} unread={unread > 0} />
            {unread > 0 && (
              <span aria-hidden className="grid h-4 min-w-4 shrink-0 place-items-center rounded-full bg-accent px-1 font-mono text-[10px] leading-none font-medium text-bg tabular-nums">
                {unread > 99 ? "99+" : unread}
              </span>
            )}
          </span>
        </span>
      </PanelLink>
      {onFold && (
        <button
          type="button"
          onClick={onFold}
          aria-expanded={!folded}
          aria-label={`${folded ? "Show" : "Hide"} ${b.display_name}'s team`}
          title={folded ? "Show its team" : "Hide its team"}
          style={{ left: depth * 14 - 11 }}
          className="absolute inset-y-0 grid w-[11px] place-items-center rounded text-subtle opacity-70 transition-[opacity,color] duration-150 outline-none hover:text-fg hover:opacity-100 focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-accent/60 group-hover/row:opacity-100"
        >
          <ChevronRight className={`size-[11px] transition-transform duration-200 motion-reduce:transition-none ${folded ? "" : "rotate-90"}`} />
        </button>
      )}
      <button
        ref={more}
        type="button"
        aria-label={`${b.display_name}: more`}
        aria-haspopup="menu"
        onClick={() => setMenu("button")}
        className={`absolute top-1.5 right-1.5 grid size-6 place-items-center rounded-md text-muted transition-opacity duration-150 outline-none hover:bg-fg/[0.08] hover:text-fg focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-accent/60 ${menu ? "opacity-100" : "opacity-0 group-hover/row:opacity-100"}`}
      >
        <MoreHorizontal className="size-3.5" />
      </button>
      {menu && (
        <Suspense fallback={null}>
          <RowMenu row={r} at={menu === "button" ? more.current : menu} onClose={() => setMenu(null)} />
        </Suspense>
      )}
      {card.open && r.session && ref.current && createPortal(<HoverCard row={r} anchor={ref.current} {...card.surface} />, document.body)}
    </>
  );
}

/** "14:05" today, "Tue" this week, "7 Dec" before: when the chat's last line was said. */
export function shortTime(at: number, now: number): string {
  const d = new Date(at * 1000);
  const n = new Date(now * 1000);
  if (d.toDateString() === n.toDateString()) return d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  if (now - at < 6 * 86_400) return d.toLocaleDateString(undefined, { weekday: "short" });
  return d.toLocaleDateString(undefined, { day: "numeric", month: "short" });
}

/** The row's second line: what it's doing, quietly, or the chat's last line; a new step fades in where the last one was. */
function RowLine({ row: r, line, unread }: { row: TeamRow; line: ReturnType<typeof rosterLine>; unread: boolean }) {
  if (!line) return <span className="min-w-0 flex-1" />;
  if (line.kind === "doing") {
    const tone = r.kind === "asks" ? "text-accent" : r.tone === "danger" ? "text-danger/90" : r.kind === "working" ? "text-muted" : "text-subtle";
    return (
      <span key={`${r.kind}:${r.line}:${r.arg}`} className={`fade-in flex min-w-0 flex-1 items-baseline gap-1 text-[11px] ${tone}`}>
        <span className={`shrink-0 truncate ${r.kind === "working" ? "shimmer" : ""} ${r.arg ? "" : "min-w-0 flex-1"}`}>{r.line}</span>
        {r.arg && <span className={`min-w-0 truncate ${r.code ? "font-mono text-[10.5px]" : ""} text-subtle`}>{r.arg}</span>}
        {r.until !== null && (
          <span className="shrink-0 text-subtle">
            · <Countdown at={r.until} />
          </span>
        )}
      </span>
    );
  }
  return (
    <span key={`${line.kind}:${line.text}`} className={`fade-in min-w-0 flex-1 truncate text-[11px] ${line.kind === "why" ? "text-muted" : unread ? "text-fg/80" : "text-subtle"}`}>
      {line.text}
    </span>
  );
}

/**
 * A hover card's state: open 300 ms after the pointer comes to the row (or at once when a keyboard
 * focuses it), shut 150 ms after it leaves both the row and the card. Not on touch.
 */
function useHoverCard(anchor: React.RefObject<HTMLElement | null>) {
  const [open, setOpen] = useState(false);
  const timer = useRef<number | undefined>(undefined);
  const later = (v: boolean, ms: number) => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setOpen(v), ms);
  };
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const coarse = () => typeof matchMedia !== "undefined" && matchMedia("(pointer: coarse)").matches;
  return {
    open,
    trigger: {
      onPointerEnter: (e: React.PointerEvent) => e.pointerType === "mouse" && !coarse() && later(true, 300),
      onPointerLeave: () => later(false, 150),
      onFocus: () => anchor.current?.matches(":focus-visible") && later(true, 0),
      onBlur: () => later(false, 150),
      onClick: () => later(false, 0),
      onKeyDown: (e: React.KeyboardEvent) => e.key === "Escape" && setOpen(false),
    },
    surface: { onPointerEnter: () => window.clearTimeout(timer.current), onPointerLeave: () => later(false, 150) },
  };
}

/** What a bot's on, floating beside its row (`pop`): what it's doing and where, the plan around the item it's on, and Stop while it works. */
function HoverCard({ row: r, anchor, onPointerEnter, onPointerLeave }: { row: TeamRow; anchor: HTMLElement; onPointerEnter: () => void; onPointerLeave: () => void }) {
  const b = r.bot;
  const s = r.session;
  const at = anchor.getBoundingClientRect();
  const top = Math.max(8, Math.min(at.top - 6, window.innerHeight - 240));
  const plan = s ? planOf(s) : [];
  const p = planProgress(plan);
  const from = Math.max(0, (p.current ?? p.done) - 1);
  const shownPlan = plan.slice(from, from + 3);
  const [stopping, setStopping] = useState(false);
  const stop = async () => {
    if (!s) return;
    setStopping(true);
    try {
      const { viewerBots } = await import("@/lib/bots-api");
      if (s.subject.kind === "chat") putTeamChat(b.id, await viewerBots.stopChat(b.owner, b.handle));
      else putTeamSession(await viewerBots.stop(b.owner, b.handle, s.id));
    } catch {
      setStopping(false);
    }
  };
  return (
    <div
      data-agents
      role="dialog"
      aria-label={b.display_name}
      onPointerEnter={onPointerEnter}
      onPointerLeave={onPointerLeave}
      className="pop pop-in fixed z-[70] w-[280px] rounded-xl p-3 text-[12.5px] text-fg"
      style={{ left: at.right + 10, top, transformOrigin: "left top", ["--pop-from" as string]: "0px" }}
    >
      <div className="flex items-center gap-2.5">
        <RosterHead row={r} />
        <div className="min-w-0 flex-1">
          <p className="truncate font-medium">{b.display_name}</p>
          <p className={`truncate text-[12px] ${r.kind === "asks" ? "text-accent" : "text-muted"}`}>
            {r.line ?? (b.role || "Free")}
            {r.arg && <span className={r.code ? "font-mono text-[11px] text-subtle" : "text-subtle"}> {r.arg}</span>}
          </p>
        </div>
      </div>
      {s && (
        <div className="mt-2.5 space-y-2 border-t border-line pt-2.5">
          <p className="truncate text-[12px] text-subtle">{s.subject.kind === "chat" ? "In your chat" : subjectLine(s.subject)}</p>
          {shownPlan.length > 0 && (
            <ol className="space-y-0.5">
              {shownPlan.map((it, i) => (
                <li key={from + i} className={`flex items-baseline gap-2 text-[11.5px] ${it.status === "in_progress" ? "text-fg" : it.status === "completed" ? "text-subtle line-through decoration-line-3" : "text-muted"}`}>
                  <span aria-hidden className={`mt-[5px] block size-1.5 shrink-0 rounded-full ${it.status === "in_progress" ? "bg-accent" : it.status === "completed" ? "bg-line-3" : "border border-line-3"}`} />
                  <span className="min-w-0 truncate">{it.text}</span>
                </li>
              ))}
            </ol>
          )}
          {r.kind === "working" && s.open && (
            <button
              type="button"
              disabled={stopping}
              onClick={() => void stop()}
              className="inline-flex h-7 items-center gap-1.5 rounded-lg border border-line-2 px-2.5 text-[12px] text-fg/90 transition-colors duration-150 hover:border-danger/50 hover:text-danger disabled:opacity-60"
            >
              <Square className="size-3.5" />
              {stopping ? "Stopping…" : "Stop"}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
