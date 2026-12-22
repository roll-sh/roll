import { ChevronDown, MoreHorizontal, Plus, Square } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { Suspense, useEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { onDemand } from "@/components/on-demand";
import { useInbox } from "@/lib/bots-inbox";
import { botAppHref, openTeammate, panelViewOf, useTeammatePanel, type PanelView } from "@/lib/bots-panel";
import { putTeamChat, putTeamSession, rosterLine, teamRows, useTeam, type TeamRow } from "@/lib/bots-team";
import { planOf, planProgress, subjectLine } from "@/lib/bot-state";
import { rosterOrder } from "@/lib/bot-together";
import { useViewer } from "@/lib/viewer";
import { useOperatorToken } from "@/lib/code-token";
import { Link } from "@/components/link";
import { arrange, inOrder, placedAfter, useArranged } from "@/lib/arrange";
import { useReorder } from "../workspace/reorder";
import { SideCard, useSideCard } from "../workspace/side-card";
import { openNewBot } from "./new-bot-open";
import { colorVars, useBotColor } from "@/lib/bot-color";

/** A row's menu, with its code (Base UI's) loaded the first time one opens. */
const RowMenu = onDemand(() => import("./bot-row-menu").then((m) => m.RowMenu));

/** The list's name in what the viewer arranged (lib/arrange.ts). */
const BOTS = "bots";
/** How many bots show before "N more"; one over, and they all do. */
const FIRST = 6;
// Only fetch the shapes and motion when the roster has a head to show.
const BotAvatar = onDemand(() => import("./bot-avatar").then((m) => m.BotAvatar));
const HEAD = 26;

function RosterHead({ row, size = HEAD }: { row: TeamRow; size?: number }) {
  const { owner, handle, avatar } = row.bot;
  return (
    <Suspense fallback={<span aria-hidden className="shrink-0" style={{ width: size, height: size }} />}>
      <BotAvatar owner={owner} handle={handle} avatar={avatar} size={size} state={row.state} activity={row.activity} asleep={row.asleep} />
    </Suspense>
  );
}

/**
 * When each bot was last talked with, as of when this set of bots first showed here: the order is
 * settled then, so a message or a bot starting work never moves a row out from under the pointer.
 */
let settled = { key: "", talked: new Map<string, number>() };
function settledTalk(rows: readonly TeamRow[]): ReadonlyMap<string, number> {
  const key = rows.map((r) => `${r.bot.id}:${r.bot.reports_to ?? ""}`).sort().join();
  if (key !== settled.key) settled = { key, talked: new Map(rows.map((r) => [r.bot.id, r.chat?.last?.at ?? 0])) };
  return settled.talked;
}

/** What a bot has for the viewer: its question, and its replies they haven't read. The one number a row shows. */
const wants = (r: TeamRow) => (r.chat?.unread ?? 0) + (r.kind === "asks" ? 1 : 0);

/** Bots this tab has shown in the roster: one that wasn't, arriving later (just made), slides in. */
const shownBots = new Set<string>();
let rosterSeeded = false;

/**
 * The sidebar's Bots (docs/code/bots.md §10.2), on every page: a face and a name each, and nothing
 * else unless it's for the viewer. A number is what the bot has for them (its question, its unread
 * replies); "working" is a bot at work. They arrange themselves (`rosterOrder`) until the viewer
 * drags one, and only the viewer ever moves a row.
 * Six show, with any other that has something for the viewer or whose chat is open; the rest wait
 * behind "N more". What a bot is doing or last said is in its hover card and its chat, which opens
 * in the teammate panel beside the page; a right-click or its "…" has the rest. Nothing where this
 * roll has no bots or nobody's signed in.
 */
export function SidebarBots() {
  const viewer = useViewer();
  const operator = useOperatorToken();
  const team = useTeam();
  const inbox = useInbox(viewer.status === "signed_in");
  const panel = useTeammatePanel();
  const pathname = useLocation({ select: (l) => l.pathname });
  const [all, setAll] = useState(false);
  const placed = useArranged(BOTS);
  // What was on screen when something was moved stays on screen: a row put last doesn't slip behind "N more".
  const [held, setHeld] = useState<readonly string[]>([]);
  const everyone = useRef<string[]>([]);
  const place = (ids: string[]) => {
    setHeld(ids);
    arrange(BOTS, placedAfter(ids, everyone.current, () => true));
  };
  const reorder = useReorder(place);
  const now = Math.floor(Date.now() / 1000);
  // Grown in (its height, then there) the first time the team is read; on later pages it's simply there.
  const ready = team.status === "ready";
  useEffect(() => {
    if (!ready) return;
    for (const b of team.bots) shownBots.add(b.id);
    rosterSeeded = true;
  });
  if (viewer.status === "signed_in" && !viewer.user && operator) return <NotAPerson />;
  if (viewer.status !== "signed_in" || team.status === "absent") return null;
  const rows = teamRows(team, inbox.items, now, undefined, inbox.status === "ready" ? viewer.handle : null);
  const talked = settledTalk(rows);
  const bots = inOrder(rosterOrder(rows, (r) => ({ ...r.bot, talked: talked.get(r.bot.id) ?? 0 })), placed, (r) => r.bot.id);
  everyone.current = bots.map((r) => r.bot.id);
  // The bot whose chat is open: beside the page, or as the page itself.
  const current = panelViewOf(pathname) ?? (panel.open ? panel.view : null);
  const folds = bots.length > FIRST + 1;
  const shown = all || !folds ? bots : bots.filter((r, i) => i < FIRST || wants(r) > 0 || isOpen(current, r) || held.includes(r.bot.id));
  const hidden = bots.length - shown.length;
  // The first roster this tab draws is simply there; a bot made later slides in.
  const fresh = rosterSeeded ? bots.filter((r) => !shownBots.has(r.bot.id)).map((r) => r.bot.id) : [];
  return (
    <section aria-label="Bots" className={`grid shrink-0 transition-[grid-template-rows,opacity] duration-200 ease-out motion-reduce:transition-none ${ready ? "grid-rows-[1fr] opacity-100" : "grid-rows-[0fr] opacity-0"}`}>
      <div className="min-h-0 overflow-hidden">
        <div className="flex items-center justify-between px-2 pb-1.5 text-[11px] font-medium text-subtle">
          Bots
          <button type="button" onClick={() => openNewBot()} aria-label="New bot" title="New bot" className="grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent/60">
            <Plus className="size-3.5" />
          </button>
        </div>
        {ready && !bots.length && (
          <button type="button" onClick={() => openNewBot()} className="block w-full rounded-lg border border-dashed border-line-2 px-2.5 py-2.5 text-left text-[12.5px] font-medium text-fg/90 transition-colors hover:border-line-3 hover:text-fg">
            Make your first bot
            <span className="mt-0.5 block text-[11px] font-normal text-subtle">Tell it what you need. It does the work.</span>
          </button>
        )}
        <ul {...reorder.list} className="flex flex-col gap-0.5">
          {shown.map((r) => (
            <li key={r.bot.id} data-row={r.bot.id} className={`group/row relative ${fresh.includes(r.bot.id) ? "bot-row-in" : ""}`}>
              <BotItem
                row={r}
                current={isOpen(current, r)}
                onTop={bots[0] === r ? undefined : () => place([r.bot.id, ...shown.filter((x) => x !== r).map((x) => x.bot.id)])}
                onReset={placed.length ? () => arrange(BOTS, null) : undefined}
              />
            </li>
          ))}
        </ul>
        {reorder.status}
        {folds && (hidden > 0 || all) && (
          <button
            type="button"
            onClick={() => setAll((a) => !a)}
            aria-expanded={all}
            className="mt-0.5 flex h-8 w-full items-center gap-2.5 rounded-lg px-2 text-[12.5px] text-subtle outline-none transition-colors hover:text-fg focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent/60"
          >
            <span className="grid w-[26px] place-items-center">
              <ChevronDown className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${all ? "rotate-180" : ""}`} />
            </span>
            {all ? "Show fewer" : `${hidden} more`}
          </button>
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
    <p className="px-2 text-[11.5px] leading-snug text-subtle">
      Bots are a person&apos;s.{" "}
      <Link href="/dashboard/people?yourself=1" className="text-accent hover:underline">
        Sign in as yourself
      </Link>
      , you stay admin.
    </p>
  );
}

const isOpen = (current: PanelView | null, r: TeamRow) => current?.kind === "bot" && current.owner.toLowerCase() === r.bot.owner.toLowerCase() && current.handle.toLowerCase() === r.bot.handle.toLowerCase();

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
      className={`${className} outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent/60 ${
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

/** A bot's row: its living face and its name, and at the end a number for the viewer or "working". */
function BotItem({ row: r, current, onTop, onReset }: { row: TeamRow; current: boolean; onTop?: () => void; onReset?: () => void }) {
  const b = r.bot;
  const ref = useRef<HTMLAnchorElement>(null);
  const card = useSideCard(ref);
  const view: PanelView = { kind: "bot", owner: b.owner, handle: b.handle };
  const line = rosterLine(r);
  const unread = r.chat?.unread ?? 0;
  const label = `${b.display_name}${unread ? `, ${unread} unread` : ""}${line ? `: ${line.text}` : ""}`;
  const color = useBotColor(b.owner, b.handle, b.avatar);
  const [menu, setMenu] = useState<{ x: number; y: number } | "button" | null>(null);
  const more = useRef<HTMLButtonElement>(null);
  const n = wants(r);
  return (
    <>
      <PanelLink
        ref={ref}
        view={view}
        href={botAppHref(b.owner, b.handle)}
        current={current}
        label={label}
        aria-keyshortcuts="Alt+ArrowUp Alt+ArrowDown"
        tint={colorVars(color).fill}
        className="flex h-9 items-center gap-2.5 rounded-lg px-2"
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu({ x: e.clientX, y: e.clientY });
        }}
        {...card.trigger}
      >
        <RosterHead row={r} />
        <span className={`min-w-0 flex-1 truncate text-[13px] ${n ? "font-semibold text-fg" : r.kind === "off" ? "text-subtle" : "font-medium"}`}>{b.display_name}</span>
        {/* The "…" takes its place under the pointer. */}
        <span aria-hidden className={`shrink-0 transition-opacity duration-150 group-focus-within/row:opacity-0 group-hover/row:opacity-0 ${menu ? "opacity-0" : ""}`}>
          {n > 0 ? (
            <span className="grid h-4 min-w-4 place-items-center rounded-full bg-accent px-1 font-mono text-[10px] leading-none font-medium text-bg tabular-nums">{n > 99 ? "99+" : n}</span>
          ) : r.kind === "working" ? (
            <span className="shimmer block text-[11px] leading-4">working</span>
          ) : null}
        </span>
      </PanelLink>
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
          <RowMenu row={r} at={menu === "button" ? more.current : menu} onTop={onTop} onReset={onReset} onClose={() => setMenu(null)} />
        </Suspense>
      )}
      {card.open && ref.current && (
        <SideCard label={b.display_name} anchor={ref.current} {...card.surface}>
          <BotHover row={r} />
        </SideCard>
      )}
    </>
  );
}

/** What a bot's on, floating beside its row (`pop`): what it's doing and where, the plan around the item it's on, and Stop while it works. */
function BotHover({ row: r }: { row: TeamRow }) {
  const b = r.bot;
  const s = r.session;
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
    <>
      <div className="flex items-center gap-2.5">
        <RosterHead row={r} size={32} />
        <div className="min-w-0 flex-1">
          <p className="truncate font-medium">{b.display_name}</p>
          <p className={`truncate text-[12px] ${r.kind === "asks" ? "text-accent" : "text-muted"}`}>
            {r.line ?? (rosterLine(r)?.text || "Free")}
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
    </>
  );
}
