import { useNavigate } from "@tanstack/react-router";
import { ArrowLeft, ArrowUpRight, History, Maximize2, MoreHorizontal, Pause, Play, Plus, Settings2, Trash2, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Link } from "@/components/link";
import { newKey, subjectHref, subjectTitle, viewerBots, type BotRow, type SessionSummary, type SessionView } from "@/lib/bots-api";
import { blockerOf, type Blocker } from "@/lib/bot-blocker";
import { colorVars, useBotColor } from "@/lib/bot-color";
import { activeTurn, planOf, sessionLine, subjectLine } from "@/lib/bot-state";
import { newer, usePollWhenDown, useBotStream } from "@/lib/bots-live";
import { useInbox } from "@/lib/bots-inbox";
import { sessionHref, type PanelPane } from "@/lib/bots-panel";
import { putTeamBot, putTeamSession, teamRow, useTeam, type TeamRow } from "@/lib/bots-team";
import { ago } from "@/lib/time";
import { errorText, Failed, ghost, Rows, sheet, useLoad, useWho } from "./app-ui";
import { BotAvatar } from "./bot-avatar";
import { BotSettings, gone, removeBot, type SettingsGroup } from "./bot-settings";
import { ChatTranscript, Composer } from "./chat";
import { Clock, Countdown, useNow } from "./clock";
import { useOwnerContext, predict, type OwnerContext } from "./owner-context";
import { PlanList } from "./session-parts";
import { StateGlyph } from "./state-glyph";

const GOING: ReadonlySet<string> = new Set(["queued", "dispatching", "running", "waiting", "stopping"]);
const icon = "grid size-8 place-items-center rounded-lg text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60 data-popup-open:bg-fg/[0.06] data-popup-open:text-fg";

export interface TeammateProps {
  owner: string;
  handle: string;
  /** One of its sessions as the chat; "" a new chat; none: what it's doing now, else its latest open chat. */
  session?: string;
  pane: PanelPane;
  form: "dock" | "page";
  onSession: (id: string | undefined) => void;
  onPane: (pane: PanelPane) => void;
  /** The panel's ×. */
  onClose?: () => void;
  /** Open full view (the panel expanded to the window). */
  onExpand?: (session?: string) => void;
  /** The settings group to open first (a link to its budget opens Advanced). */
  settings?: SettingsGroup;
}

/**
 * A bot as a teammate (docs/code/bots.md §10.2): a chat, and nothing else at first sight. One line
 * of chrome (its head, its name, what it's doing or why it can't, and history, "…" and close); the
 * conversation, which starts from "Ask Lead anything" and a few suggestions; the composer. Its
 * earlier chats (history) and its settings slide over the chat inside it. Two forms: `dock`, the
 * panel beside any page, and `page`, the panel expanded to the window, with its settings beside the
 * chat where there's room.
 */
export function TeammateBot(p: TeammateProps) {
  const { owner, handle, form } = p;
  const who = useWho();
  const team = useTeam();
  const bot = useLoad(who.status === "in" ? () => viewerBots.appBot(owner, handle) : null, [owner, handle, who.status]);
  // The team's copy moves on every page; the bot's own read fills in until it's there.
  const mine = team.bots.find((x) => x.owner.toLowerCase() === owner.toLowerCase() && x.handle.toLowerCase() === handle.toLowerCase());
  const b = bot.data && mine ? (newer(bot.data, mine) ? mine : bot.data) : (bot.data ?? mine ?? null);
  const live = useBotStream(b ? [b.owner] : [], (ev) => {
    if (ev.type === "bot" && b && ev.bot.id === b.id && newer(b, ev.bot)) bot.set(ev.bot);
  });
  usePollWhenDown(live || !b, () => void bot.reload());
  const ctx = useOwnerContext(b ? b.owner : null, !!b && b.owner !== who.handle);
  const [group, setGroup] = useState<SettingsGroup | null>(p.settings ?? null);
  const changed = (n: Partial<BotRow>) => {
    if (!b) return;
    const next = { ...b, ...n };
    bot.set(next);
    putTeamBot(next);
  };
  if (who.status === "out") return <Note>Sign in to talk to this bot.</Note>;
  if (!b && bot.status === "loading") return <Rows n={4} className="p-4" />;
  if (!b && bot.status === "absent") return <Note>No bot @{handle} in {owner}. It may have been renamed or deleted.</Note>;
  if (!b && bot.status === "error") return <Failed what={`@${handle}`} error={bot.error} onRetry={() => void bot.reload()} />;
  if (!b) return null;
  const settings = (g: SettingsGroup | null = null) => (setGroup(g), p.onPane("settings"));
  const header = <Header bot={b} ctx={ctx} viewer={who.handle} props={p} onSettings={settings} onChanged={changed} />;
  const chat = <Chat bot={b} chosen={p.session} props={p} />;
  const history = (
    <Over open={p.pane === "history"} title="Chats" onBack={() => p.onPane("chat")}>
      <HistoryList bot={b} current={p.session} onPick={p.onSession} />
    </Over>
  );
  const sheetOver = (
    <Over open={p.pane === "settings"} title="Settings" onBack={() => p.onPane("chat")} className={form === "page" ? "lg:hidden" : ""}>
      <BotSettings bot={b} ctx={ctx} viewer={who.handle} onChanged={changed} open={group} />
    </Over>
  );
  if (form === "page")
    return (
      <div className="grid gap-5 lg:grid-cols-[minmax(0,1fr)_400px]">
        <section className={`${sheet} relative flex h-[calc(100svh-7.5rem)] min-h-[480px] flex-col overflow-hidden`}>
          {header}
          {chat}
          {history}
          {sheetOver}
        </section>
        <aside className={`${sheet} hidden self-start px-4 py-2 lg:block`}>
          <h2 className="px-0.5 pt-2 pb-1 text-[13px] font-semibold tracking-[-0.015em]">Settings</h2>
          <BotSettings bot={b} ctx={ctx} viewer={who.handle} onChanged={changed} open={group} />
        </aside>
      </div>
    );
  return (
    <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
      {header}
      {chat}
      {history}
      {sheetOver}
    </div>
  );
}

function Note({ children }: { children: ReactNode }) {
  return <div className="px-6 py-10 text-center text-[13px] text-muted">{children}</div>;
}

/**
 * What slides over the chat (history, settings): the whole panel, a back arrow and its title, in
 * from the right (240 ms, the drawer curve) and back out; still, inert and hidden while shut. It
 * mounts on first opening and stays, so going back and forth keeps where it was.
 */
function Over({ open, title, onBack, className = "", children }: { open: boolean; title: string; onBack: () => void; className?: string; children: ReactNode }) {
  const [ever, setEver] = useState(open);
  useEffect(() => {
    if (open) setEver(true);
  }, [open]);
  const back = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (open) back.current?.focus({ preventScroll: true });
  }, [open]);
  if (!ever) return null;
  return (
    <div
      inert={!open}
      aria-hidden={!open}
      onKeyDown={(e) => {
        if (e.key === "Escape" && open && !(e.target instanceof HTMLTextAreaElement || e.target instanceof HTMLInputElement)) {
          e.preventDefault();
          onBack();
        }
      }}
      className={`absolute inset-0 z-20 flex flex-col bg-sheet transition-[translate,opacity] duration-[240ms] ease-drawer motion-reduce:transition-none ${open ? "translate-x-0 opacity-100" : "pointer-events-none translate-x-6 opacity-0"} ${className}`}
    >
      <header className="flex h-14 shrink-0 items-center gap-2 border-b border-line px-2.5">
        <button ref={back} type="button" onClick={onBack} aria-label="Back to the chat" className={icon}>
          <ArrowLeft className="size-4" />
        </button>
        <h2 className="text-[14px] font-semibold tracking-[-0.02em]">{title}</h2>
      </header>
      <div className="@container min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 pb-6">{children}</div>
    </div>
  );
}

/** The one line of chrome: the head, the name, a state line only when there's something to say, and three buttons. */
function Header({ bot: b, ctx, viewer, props: p, onSettings, onChanged }: { bot: BotRow; ctx: OwnerContext | null; viewer: string | null; props: TeammateProps; onSettings: (g?: SettingsGroup | null) => void; onChanged: (b: Partial<BotRow>) => void }) {
  const team = useTeam();
  const inbox = useInbox(true);
  const navigate = useNavigate();
  const color = useBotColor(b.owner, b.handle, b.avatar);
  const now = Math.floor(Date.now() / 1000);
  const r = teamRow(b, team.sessions[b.id] ?? [], inbox.items, now, !!ctx?.settings.estop, inbox.status === "ready" ? viewer : null);
  const admin = !!ctx?.options?.manage;
  const pauses = admin || (b.personal && !!viewer && b.owner_user === viewer);
  const blocker = blockerOf(b, { ownerStopped: !!ctx?.settings.estop, homes: ctx?.options?.homes ?? null, decision: predict(b, ctx, viewer), pauses, admin });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (f: () => Promise<Partial<BotRow> | void>) => {
    setBusy(true);
    setError(null);
    try {
      const n = await f();
      if (n) onChanged(n);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const fix = (k: NonNullable<Blocker["fix"]>["kind"]) => {
    if (k === "resume") return void run(() => viewerBots.resume(b.owner, b.handle));
    if (k === "unstop") return void run(() => viewerBots.estop(b.owner, b.handle, false));
    if (k === "model") return onSettings("model");
    void navigate({ href: "/app/agents" });
  };
  const stopped = b.estop || !!ctx?.settings.estop || b.state === "stopped";
  return (
    <header className="relative shrink-0 border-b border-line" style={{ ["--tint" as string]: colorVars(color).fill }}>
      {/* A hint of its colour behind its head, fading out across the header. */}
      <span aria-hidden className="pointer-events-none absolute inset-0 bg-[color-mix(in_oklab,var(--tint)_6%,transparent)]" />
      <div className="relative flex min-h-14 items-center gap-3 py-2.5 pr-2 pl-4">
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={32} state={r.state} activity={r.activity} asleep={r.asleep} look />
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-[14.5px] leading-tight font-semibold tracking-[-0.025em]">{b.display_name}</h2>
          <StateLine row={r} blocker={error ? { text: error, fix: null, until: null } : blocker} busy={busy} onFix={fix} now={now} />
        </div>
        <button type="button" onClick={() => p.onPane(p.pane === "history" ? "chat" : "history")} aria-label="Earlier chats" title="Earlier chats" className={icon}>
          <History className="size-4" />
        </button>
        <Menu>
          <MenuTrigger aria-label="More" title="More" className={icon}>
            <MoreHorizontal className="size-4" />
          </MenuTrigger>
          <MenuPopup align="end" className="min-w-44">
            {pauses && !stopped && (
              <MenuItem disabled={busy} onClick={() => void run(() => (b.state === "active" ? viewerBots.pause(b.owner, b.handle) : viewerBots.resume(b.owner, b.handle)))}>
                {b.state === "active" ? <Pause className="size-3.5" /> : <Play className="size-3.5" />}
                {b.state === "active" ? "Pause" : "Resume"}
              </MenuItem>
            )}
            <MenuItem onClick={() => onSettings(null)}>
              <Settings2 className="size-3.5" />
              Settings
            </MenuItem>
            {p.form === "dock" && p.onExpand && (
              <MenuItem onClick={() => p.onExpand?.(p.session)}>
                <Maximize2 className="size-3.5" />
                Open full view
              </MenuItem>
            )}
            {(admin || (b.personal && b.owner_user === viewer)) && (
              <>
                <MenuSeparator />
                <MenuItem
                  variant="destructive"
                  onClick={async () => {
                    if (!(await removeBot(b))) return;
                    void run(async () => {
                      await viewerBots.remove(b.owner, b.handle);
                      gone(b);
                      if (p.form === "page") void navigate({ href: "/app" });
                    });
                  }}
                >
                  <Trash2 className="size-3.5" />
                  Delete
                </MenuItem>
              </>
            )}
          </MenuPopup>
        </Menu>
        {p.onClose && (
          <button type="button" onClick={p.onClose} aria-label="Close" title="Close (Esc)" className={icon}>
            <X className="size-4" />
          </button>
        )}
      </div>
    </header>
  );
}

/**
 * What it's doing ("Reading src/lib.rs · 0:23"), what it asks, or why it can't run with the one
 * thing that fixes it; nothing when it's idle and able.
 */
function StateLine({ row: r, blocker, busy, onFix, now }: { row: TeamRow; blocker: Blocker | null; busy: boolean; onFix: (k: NonNullable<Blocker["fix"]>["kind"]) => void; now: number }) {
  const doing = r.kind === "working" || r.kind === "asks";
  if (!doing && blocker)
    return (
      <p key={blocker.text} className="fade-in mt-0.5 flex min-w-0 items-baseline gap-1.5 text-[12px] text-muted">
        <span className="min-w-0 truncate">{blocker.text}</span>
        {blocker.until !== null && blocker.until > now && (
          <span className="shrink-0 text-subtle">
            · <Countdown at={blocker.until} />
          </span>
        )}
        {blocker.fix && (
          <button type="button" disabled={busy} onClick={() => onFix(blocker.fix!.kind)} className="shrink-0 font-medium text-accent hover:underline disabled:opacity-50">
            {blocker.fix.label}
          </button>
        )}
      </p>
    );
  if (!r.line) return null;
  return (
    <p key={`${r.kind}:${r.line}:${r.arg}`} className={`fade-in mt-0.5 flex min-w-0 items-baseline gap-1.5 text-[12px] ${r.kind === "asks" ? "text-accent" : r.tone === "danger" ? "text-danger" : r.kind === "working" ? "text-fg/80" : "text-muted"}`}>
      <span className={`min-w-0 truncate ${r.kind === "working" ? "shimmer" : ""}`}>
        {r.line}
        {r.arg && <span className={`text-muted ${r.code ? "font-mono text-[11.5px]" : ""}`}> {r.arg}</span>}
      </span>
      {r.since !== null && r.kind === "working" && <Clock from={r.since} running now={now} className="shrink-0 !text-[11.5px] text-subtle" />}
      {r.until !== null && (
        <span className="shrink-0 text-subtle">
          · <Countdown at={r.until} />
        </span>
      )}
    </p>
  );
}

/** Suggestions for an empty chat: believable asks for an engineer bot (a lead plans first). */
export function suggestions(b: Pick<BotRow, "can_lead" | "role">): string[] {
  if (b.can_lead) return ["Plan a feature", "What's left on the current goal?", "Break an issue into parts"];
  if (/review/i.test(b.role)) return ["Review the open pull requests", "What changed this week?", "Look for risky code"];
  if (/doc|writ|changelog/i.test(b.role)) return ["Update the README", "Write release notes for this week", "What changed this week?"];
  return ["Review the open pull requests", "Fix the failing checks", "What changed this week?"];
}

/**
 * The conversation: the session it's on, live (the one asking the viewer first, then the one it's
 * working on), else its latest open chat, or the one picked from history. Empty, its head looks at
 * you over one short line and a few suggestions that fill the composer. While it works, its plan
 * sits above. The composer steers it while it works and, idle, carries the chat on or starts one.
 */
function Chat({ bot: b, chosen, props: p }: { bot: BotRow; chosen?: string; props: TeammateProps }) {
  const team = useTeam();
  const inbox = useInbox(true);
  const live = team.sessions[b.id] ?? [];
  const asking = inbox.items.find((i) => i.bot.id === b.id)?.request.session;
  const [fresh, setFresh] = useState(false);
  const [fill, setFill] = useState<{ text: string; at: number } | null>(null);
  // The latest open chat, read once, for when it isn't on anything.
  const [chat, setChat] = useState<string | null | undefined>(undefined);
  const busyId = asking ?? live[0]?.id;
  useEffect(() => setFresh(chosen === ""), [chosen]);
  useEffect(() => {
    if (chosen || busyId || chat !== undefined) return;
    let on = true;
    void viewerBots.botSessions(b.owner, b.handle).then(
      (l) => on && setChat(l?.find((s) => s.subject.kind === "chat" && s.open)?.id ?? null),
      () => on && setChat(null),
    );
    return () => {
      on = false;
    };
  }, [chosen, busyId, chat, b.owner, b.handle]);
  const id = fresh ? null : (chosen ?? busyId ?? chat ?? null);
  const [session, setSession] = useState<SessionView | null>(null);
  const shown = session && session.id === id ? session : null;
  useEffect(() => {
    if (!id) return setSession(null);
    const known = live.find((s) => s.id === id);
    if (known) setSession(known);
    let on = true;
    void viewerBots.session(b.owner, b.handle, id).then((s) => on && setSession((x) => (x && x.id === s.id && newer(s, x) ? x : s)), () => null);
    return () => {
      on = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, b.owner, b.handle]);
  // Whole sessions on the owner's stream: the shown one is kept as it is now.
  const streamed = useBotStream([b.owner], (ev) => {
    if (ev.type === "bot_session" && ev.session.id === id) setSession((s) => (!s || s.id !== id || newer(s, ev.session) ? ev.session : s));
  });
  const turn = shown ? activeTurn(shown.turns) : null;
  const going = !!turn && GOING.has(turn.state);
  const held = turn?.state === "held";
  useEffect(() => {
    if (streamed || (!going && !held) || !id) return;
    const t = window.setInterval(() => void viewerBots.session(b.owner, b.handle, id).then(setSession, () => null), going ? 3000 : 15_000);
    return () => window.clearInterval(t);
  }, [streamed, going, held, id, b.owner, b.handle]);
  const [stopping, setStopping] = useState(false);
  useEffect(() => {
    if (!going) setStopping(false);
  }, [going]);
  const reread = () => id && void viewerBots.session(b.owner, b.handle, id).then((s) => (setSession(s), putTeamSession(s)), () => null);
  const send = async (message: string) => {
    if (!shown || !shown.open) {
      const s = await viewerBots.startSession(b.owner, b.handle, { subject: { kind: "chat" }, message, key: newKey() });
      setFresh(false);
      setChat(s.id);
      setSession(s);
      putTeamSession(s);
      if (chosen !== undefined) p.onSession(s.id);
      return;
    }
    await viewerBots.message(b.owner, b.handle, shown.id, { message, key: newKey() });
    reread();
  };
  const off = b.estop || b.state !== "active";
  const plan = shown ? planOf(shown) : [];
  const newChat = () => {
    setFresh(true);
    if (chosen) p.onSession("");
  };
  // Just made (and nothing asked yet): it says hello.
  const greets = !shown && Date.now() / 1000 - b.created_at < 15 * 60;
  const empty = (
    <div className="flex min-h-full flex-col items-center justify-center gap-4 py-10 text-center">
      <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={80} asleep={off} look />
      <div className="space-y-1">
        {greets && <p className="bot-arrive text-[15px] font-semibold tracking-[-0.025em]">Hi, I&apos;m {b.display_name}.</p>}
        <p className={greets ? "text-[13px] text-muted" : "text-[15px] font-semibold tracking-[-0.025em]"}>{greets ? "Ask me anything." : `Ask ${b.display_name} anything`}</p>
      </div>
      {!off && (
        <div className="flex max-w-[360px] flex-wrap justify-center gap-1.5">
          {suggestions(b).map((q) => (
            <button
              key={q}
              type="button"
              onClick={() => setFill({ text: q, at: Date.now() })}
              className="rounded-full border border-line-2 px-3 py-1.5 text-[12.5px] text-muted transition-colors duration-150 hover:border-line-3 hover:bg-fg/[0.04] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
            >
              {q}
            </button>
          ))}
        </div>
      )}
    </div>
  );
  const where = shown ? subjectHref(shown.subject) : null;
  const ended = shown && !going && (shown.subject.kind === "chat" || !shown.open);
  return (
    <>
      {shown && (shown.subject.kind !== "chat" || ended) && (
        <div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-1.5 text-[12px] text-subtle">
          <span className="min-w-0 flex-1 truncate">
            {shown.subject.kind !== "chat" &&
              (where ? (
                <Link href={where} className="text-muted hover:text-fg">
                  {subjectLine(shown.subject)}
                </Link>
              ) : (
                <span className="text-muted">{subjectTitle(shown.subject)}</span>
              ))}
            {shown.subject.kind === "chat" && <span>{ago(shown.updated_at, Math.floor(Date.now() / 1000))}</span>}
          </span>
          {ended && (
            <button type="button" onClick={newChat} className="inline-flex shrink-0 items-center gap-1 text-muted hover:text-fg">
              <Plus className="size-3.5" />
              New chat
            </button>
          )}
          {shown.subject.kind !== "chat" &&
            (p.form === "dock" ? (
              <button type="button" onClick={() => p.onExpand?.(shown.id)} title="Its whole work log, terminal and checks" className="inline-flex shrink-0 items-center gap-1 text-muted hover:text-fg">
                Details
                <Maximize2 className="size-3.5" />
              </button>
            ) : (
              <Link href={sessionHref(b.owner, b.handle, shown.id)} className="inline-flex shrink-0 items-center gap-1 text-muted hover:text-fg">
                Details
                <ArrowUpRight className="size-3.5" />
              </Link>
            ))}
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 py-4">
        {plan.length > 0 && going && (
          <div className="mb-5 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-3">
            <PlanList plan={plan} moving={turn?.state === "running"} />
          </div>
        )}
        <ChatTranscript session={shown} owner={b.owner} handle={b.handle} avatar={b.avatar} onChanged={reread} empty={id && !shown ? <Rows n={2} /> : empty} />
      </div>
      <div className="shrink-0 px-3 pt-1 pb-1">
        <Composer
          running={going}
          fill={fill}
          label={`Message ${b.display_name}`}
          placeholder={off ? (b.estop ? "Stopped" : "Paused") : going ? "Tell it something while it works" : `Message ${b.display_name}`}
          disabled={off}
          onSend={send}
          stopping={stopping}
          onStop={() => {
            if (!shown) return;
            setStopping(true);
            void viewerBots.stop(b.owner, b.handle, shown.id).then((s) => (setSession(s), putTeamSession(s)), () => setStopping(false));
          }}
        />
      </div>
    </>
  );
}

/** Earlier chats and work, newest first; picking one shows it, New chat starts over. */
function HistoryList({ bot: b, current, onPick }: { bot: BotRow; current?: string; onPick: (id: string | undefined) => void }) {
  const list = useLoad(() => viewerBots.botSessions(b.owner, b.handle), [b.owner, b.handle]);
  const { reload, set } = list;
  const rows0 = list.status === "ready" ? list.data : null;
  const live = useBotStream([b.owner], (ev) => {
    if (ev.type !== "bot_session" || ev.session.bot !== b.id || !rows0) return;
    const shown = rows0.find((s) => s.id === ev.session.id);
    const next = summaryOf(ev.session);
    if (shown && !newer(shown, next)) return;
    set(shown ? rows0.map((s) => (s.id === next.id ? next : s)) : [next, ...rows0]);
  });
  usePollWhenDown(live, () => void reload());
  const now = useNow(true, Math.floor(Date.now() / 1000));
  const rows = (list.status === "ready" ? (list.data ?? []) : []).filter((s) => s.subject.kind !== "test");
  return (
    <div className="pt-3">
      <button type="button" onClick={() => onPick("")} className={`${ghost} mb-3 w-full justify-center`}>
        <Plus className="size-3.5" />
        New chat
      </button>
      {list.status === "loading" ? (
        <Rows n={4} />
      ) : list.status === "error" ? (
        <Failed what="its chats" error={list.error} onRetry={() => void list.reload()} />
      ) : !rows.length ? (
        <p className="py-8 text-center text-[13px] text-muted">No chats yet.</p>
      ) : (
        <ul className="space-y-px">
          {rows.map((s) => {
            const line = sessionLine(s, now);
            return (
              <li key={s.id}>
                <button
                  type="button"
                  onClick={() => onPick(s.id)}
                  aria-current={s.id === current ? "true" : undefined}
                  className={`flex w-full items-center gap-3 rounded-lg px-2.5 py-2 text-left transition-colors duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 ${s.id === current ? "bg-fg/[0.06]" : "hover:bg-fg/[0.04]"}`}
                >
                  <StateGlyph state={s.display} word={false} />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[13px]">{s.subject.kind === "chat" ? subjectTitle(s.subject) : subjectLine(s.subject)}</span>
                    {line && <span className="block truncate text-[11.5px] text-subtle">{line}</span>}
                  </span>
                  <span className="shrink-0 text-[11.5px] text-subtle tabular-nums">{ago(s.updated_at, now)}</span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}

/** A session's row from the whole record the stream carries. */
function summaryOf(s: SessionView): SessionSummary {
  const { id, bot, handle, owner, subject, open, ended, display, waiting_for, held, halted, branch, change_id, turn_count, started_by, created_at, updated_at } = s;
  return { id, bot, handle, owner, subject, open, ended, display, waiting_for, held, halted, branch, change_id, turn_count, started_by, created_at, updated_at };
}
