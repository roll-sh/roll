import { useReducedMotion } from "@roll/brand";
import { ChevronDown, MessageCircleQuestion, Plus, Square } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { useInbox } from "@/lib/bots-inbox";
import { botAppHref, INBOX_HREF, openTeammate, sameView, useTeammatePanel, type PanelView } from "@/lib/bots-panel";
import { putTeamSession, teamRows, useTeam, type TeamRow } from "@/lib/bots-team";
import { activeTurn, planOf, planProgress, subjectLine } from "@/lib/bot-state";
import { useViewer } from "@/lib/viewer";
import { Link } from "@/components/link";
import { BotAvatar } from "./bot-avatar";
import { BotChip } from "./bot-chip";
import { Clock, Countdown } from "./clock";

/** How many rows show before "Show all". */
const FIRST = 6;
const HEAD = 28;

/**
 * The sidebar's Bots (docs/code/bots.md §10.2): the viewer's bots as teammates at the next desk,
 * on every page. Each row is the bot's living head, its name and one quiet line of what it's doing
 * right now (what it reads or runs, what it asks, a hold counting down; nothing when it's idle),
 * with a clock while it works. Asking you first, then working, on hold, idle, off; a row that
 * changes place slides there. Needs you sits at the top while anything waits on the viewer. A row
 * opens the bot in the teammate panel beside the page; hovering it shows what it's on. Nothing
 * where this roll has no bots or nobody's signed in.
 */
export function SidebarBots() {
  const viewer = useViewer();
  const team = useTeam();
  const inbox = useInbox(viewer.status === "signed_in");
  const panel = useTeammatePanel();
  const [all, setAll] = useState(false);
  // The count the Needs you row keeps while it folds away.
  const shownAsks = useRef(0);
  const now = Math.floor(Date.now() / 1000);
  // Grown in (its height, then there) the first time the team is read; on later pages it's simply there.
  const ready = team.status === "ready";
  if (viewer.status !== "signed_in" || team.status === "absent") return null;
  const rows = teamRows(team, inbox.items, now, undefined, inbox.status === "ready" ? viewer.handle : null);
  const asks = inbox.items.length;
  if (asks) shownAsks.current = asks;
  const first = rows.slice(0, FIRST);
  const rest = rows.slice(FIRST);
  const current = panel.open ? panel.view : null;
  return (
    <section aria-label="Bots" className={`grid shrink-0 transition-[grid-template-rows,opacity] duration-200 ease-out motion-reduce:transition-none ${ready ? "grid-rows-[1fr] opacity-100" : "grid-rows-[0fr] opacity-0"}`}>
      <div className="min-h-0 overflow-hidden">
        <div className="mt-4 flex items-center justify-between px-2 pb-1 text-[11px] font-medium text-subtle">
          <span className="flex items-center gap-1.5">
            Bots
            {asks > 0 && (
              <span className="font-mono text-[10.5px] text-accent tabular-nums" aria-label={`${asks} waiting for you`}>
                {asks}
              </span>
            )}
          </span>
          <Link href="/app/bots/new" aria-label="New bot" title="New bot" className="grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
            <Plus className="size-3.5" />
          </Link>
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
          <Link href="/app/bots/new" className="block rounded-lg border border-dashed border-line-2 px-2 py-2 text-left text-[12px] text-muted transition-colors hover:border-line-3 hover:text-fg">
            Make your first bot
          </Link>
        ) : (
          <Rows rows={first} current={current} />
        )}
        {rest.length > 0 && (
          <>
            <div className={`grid transition-[grid-template-rows] duration-200 ease-out motion-reduce:transition-none ${all ? "grid-rows-[1fr]" : "grid-rows-[0fr]"}`} inert={!all}>
              <div className="min-h-0 overflow-hidden">
                <Rows rows={rest} current={current} />
              </div>
            </div>
            <button
              type="button"
              onClick={() => setAll((a) => !a)}
              aria-expanded={all}
              className="flex h-7 w-full items-center gap-1.5 rounded-md px-2 text-[11px] text-subtle transition-colors hover:text-fg"
            >
              <ChevronDown className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${all ? "rotate-180" : ""}`} />
              {all ? "Show fewer" : `Show all ${rows.length}`}
            </button>
          </>
        )}
      </div>
    </section>
  );
}

/**
 * The rows, in order. A row that moves (it started asking, it went idle) slides from where it was
 * to where it is (220 ms, ease-out; still with reduced motion), never jumps.
 */
function Rows({ rows, current }: { rows: TeamRow[]; current: PanelView | null }) {
  const list = useRef<HTMLUListElement>(null);
  const tops = useRef(new Map<string, number>());
  const reduced = useReducedMotion();
  const order = rows.map((r) => r.bot.id).join();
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
      {rows.map((r) => (
        <li key={r.bot.id} data-id={r.bot.id}>
          <BotRowView row={r} current={current?.kind === "bot" && current.owner.toLowerCase() === r.bot.owner.toLowerCase() && current.handle.toLowerCase() === r.bot.handle.toLowerCase()} />
        </li>
      ))}
    </ul>
  );
}

/**
 * A link that opens the panel: a click opens it beside the page (the address stays the page's),
 * and the address is the panel's expanded form, for a new tab, a copy or a middle click.
 */
function PanelLink({ view, href, current, className, children, label, onClick, ...rest }: { view: PanelView; href: string; current: boolean; className: string; children: ReactNode; label?: string; ref?: React.Ref<HTMLAnchorElement> } & Omit<React.AnchorHTMLAttributes<HTMLAnchorElement>, "href" | "className">) {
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
      className={`${className} outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 ${current ? "bg-fg/[0.06] text-fg inset-shadow-highlight" : "text-fg/90 hover:bg-fg/[0.035]"}`}
    >
      {children}
    </a>
  );
}

function BotRowView({ row: r, current }: { row: TeamRow; current: boolean }) {
  const b = r.bot;
  const ref = useRef<HTMLAnchorElement>(null);
  const card = useHoverCard(ref);
  const view: PanelView = { kind: "bot", owner: b.owner, handle: b.handle, tab: "now", ...(r.ask ? { session: r.ask.request.session } : {}) };
  const label = `${b.display_name}${r.line ? `: ${r.line}${r.arg ? ` ${r.arg}` : ""}` : ""}`;
  return (
    <>
      <PanelLink
        ref={ref}
        view={view}
        href={botAppHref(b.owner, b.handle)}
        current={current}
        label={label}
        className="flex h-[42px] items-center gap-2.5 rounded-lg px-2"
        {...card.trigger}
      >
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={HEAD} state={r.state} activity={r.activity} asleep={r.asleep} />
        <span className="min-w-0 flex-1 leading-tight">
          <span className="flex items-center gap-1.5">
            <span className={`truncate text-[12.5px] font-medium ${r.kind === "off" ? "text-muted" : ""}`}>{b.display_name}</span>
            {r.since !== null && r.kind === "working" && <Clock from={r.since} running now={Math.floor(Date.now() / 1000)} className="ml-auto shrink-0 !text-[10.5px] text-subtle" />}
          </span>
          <RowLine row={r} />
        </span>
      </PanelLink>
      {card.open && ref.current && createPortal(<HoverCard row={r} anchor={ref.current} {...card.surface} />, document.body)}
    </>
  );
}

/** The row's second line: what it's doing, quietly; a new step fades in where the last one was. */
function RowLine({ row: r }: { row: TeamRow }) {
  if (!r.line) return null;
  const tone = r.tone === "accent" && r.kind === "asks" ? "text-accent" : r.tone === "danger" ? "text-danger/90" : r.kind === "working" ? "text-muted" : "text-subtle";
  return (
    <span key={`${r.kind}:${r.line}:${r.arg}`} className={`fade-in mt-0.5 flex min-w-0 items-baseline gap-1 text-[11px] ${tone}`}>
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

/**
 * What a bot's on, floating beside its row (`pop`): who it is and whose, what it's working on and
 * who asked, the plan with the item it's on, and Stop while it works.
 */
function HoverCard({ row: r, anchor, onPointerEnter, onPointerLeave }: { row: TeamRow; anchor: HTMLElement; onPointerEnter: () => void; onPointerLeave: () => void }) {
  const b = r.bot;
  const s = r.session;
  const at = anchor.getBoundingClientRect();
  const top = Math.max(8, Math.min(at.top - 6, window.innerHeight - 280));
  const plan = s ? planOf(s) : [];
  const p = planProgress(plan);
  const from = Math.max(0, (p.current ?? p.done) - 2);
  const shownPlan = plan.slice(from, from + 5);
  const turn = s ? activeTurn(s.turns) : null;
  const [stopping, setStopping] = useState(false);
  const stop = async () => {
    if (!s) return;
    setStopping(true);
    try {
      const { viewerBots } = await import("@/lib/bots-api");
      putTeamSession(await viewerBots.stop(b.owner, b.handle, s.id));
    } catch {
      setStopping(false);
    }
  };
  const whose = b.personal ? (b.owner_user ? `@${b.owner_user}'s` : "Personal") : b.owner;
  return (
    <div
      data-agents
      role="dialog"
      aria-label={`@${b.handle}`}
      onPointerEnter={onPointerEnter}
      onPointerLeave={onPointerLeave}
      className="pop pop-in fixed z-[70] w-[300px] rounded-xl p-3 text-[12.5px] text-fg"
      style={{ left: at.right + 10, top, transformOrigin: "left top", ["--pop-from" as string]: "0px" }}
    >
      <div className="flex items-start gap-2.5">
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={32} state={r.state} activity={r.activity} asleep={r.asleep} />
        <div className="min-w-0 flex-1">
          <p className="flex items-center gap-1.5">
            <span className="truncate font-medium">{b.display_name}</span>
            <BotChip />
          </p>
          <p className="truncate font-mono text-[11px] text-subtle">
            @{b.handle} · {whose}
          </p>
        </div>
      </div>
      {s ? (
        <div className="mt-2.5 space-y-2 border-t border-line pt-2.5">
          <p className="text-[12px] text-muted">
            <span className="text-fg/90">{subjectLine(s.subject)}</span>
            {turn?.asked_by && <span className="text-subtle"> · asked by @{turn.asked_by}</span>}
          </p>
          {r.line && (
            <p className={`truncate text-[12px] ${r.kind === "asks" ? "text-accent" : "text-muted"}`}>
              {r.line} {r.arg && <span className={r.code ? "font-mono text-[11px] text-subtle" : "text-subtle"}>{r.arg}</span>}
            </p>
          )}
          {shownPlan.length > 0 && (
            <ol className="space-y-0.5">
              {shownPlan.map((it, i) => (
                <li key={from + i} className={`flex items-baseline gap-2 text-[11.5px] ${it.status === "in_progress" ? "text-fg" : it.status === "completed" ? "text-subtle line-through decoration-line-3" : "text-muted"}`}>
                  <span aria-hidden className={`mt-[5px] block size-1.5 shrink-0 rounded-full ${it.status === "in_progress" ? "bg-accent" : it.status === "completed" ? "bg-line-3" : "border border-line-3"}`} />
                  <span className="min-w-0 truncate">{it.text}</span>
                </li>
              ))}
              {p.total > 0 && <li className="pl-3.5 font-mono text-[10.5px] text-subtle tabular-nums">{p.done} of {p.total} done</li>}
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
      ) : (
        <p className="mt-2.5 border-t border-line pt-2.5 text-[12px] text-muted">{r.line ?? b.role}</p>
      )}
    </div>
  );
}
