import { ArrowUpRight, Maximize2, OctagonX, Plus } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { Switch } from "@/components/ui";
import { botHref, newKey, subjectHref, subjectTitle, viewerBots, type BotRow, type SessionSummary, type SessionView } from "@/lib/bots-api";
import { activeTurn, againLine, budgetOf, heldWhy, modelName, planOf, sessionLine, subjectLine } from "@/lib/bot-state";
import { newer, usePollWhenDown, useBotStream } from "@/lib/bots-live";
import { useInbox } from "@/lib/bots-inbox";
import { botAppHref, PANEL_TABS, sessionHref, setPanelSession, setPanelTab, type PanelTab } from "@/lib/bots-panel";
import { putTeamBot, putTeamSession, teamRow, useTeam } from "@/lib/bots-team";
import { ago } from "@/lib/time";
import { BudgetAlert, DotLine, errorText, Failed, FirstRun, ghost, NoBotsHere, Rows, sheet, solid, Tabs, Tag, usd, useLoad, useWho } from "./app-ui";
import { BotAvatar } from "./bot-avatar";
import { BotChip } from "./bot-chip";
import { ChatTranscript, Composer } from "./chat";
import { Clock, Countdown, useNow } from "./clock";
import { AuditLog, BotSettings } from "./bot-settings";
import { InstructionsEditor } from "./instructions-editor";
import { MemoryList } from "./memory-list";
import { predict, useOwnerContext } from "./owner-context";
import { RunsOn } from "./runs-on";
import { PlanList } from "./session-parts";
import { StateGlyph } from "./state-glyph";

const LABEL: Record<PanelTab, string> = { now: "Now", sessions: "Sessions", instructions: "Instructions", memory: "Memory", settings: "Settings", audit: "Audit log" };
const GOING: ReadonlySet<string> = new Set(["queued", "dispatching", "running", "waiting", "stopping"]);

/**
 * A bot as a teammate (docs/code/bots.md §10.2): who it is and what it's doing, then its panes:
 * Now (what it's working on, live, and a composer to talk to it there: a message while it works
 * steers it; idle, it starts a chat), its sessions, instructions, memory, settings and audit log.
 * One view in two forms: `dock`, the teammate panel beside any page (a column about 460 px wide,
 * its panes switched in place), and `page`, the panel expanded to the window at
 * `/app/bots/{owner}/{handle}` (the panes in the address). A bot's profile (`/{owner}/@{handle}`)
 * is what anyone sees; this is what its members work with.
 */
export function TeammateBot({ owner, handle, tab, session, form, onExpand }: { owner: string; handle: string; tab: PanelTab; session?: string; form: "dock" | "page"; onExpand?: (session?: string) => void }) {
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
  const changed = (n: Partial<BotRow>) => {
    if (!b) return;
    const next = { ...b, ...n };
    bot.set(next);
    putTeamBot(next);
  };
  if (who.status === "out") return <div className={`${sheet} px-6 py-8 text-[13px] text-muted`}>Sign in to see this bot.</div>;
  if (!b && bot.status === "loading") return <Rows n={4} className={form === "dock" ? "p-4" : ""} />;
  if (!b && bot.status === "absent") return <NoSuchBot owner={owner} handle={handle} />;
  if (!b && bot.status === "error") return <Failed what={`@${handle}`} error={bot.error} onRetry={() => void bot.reload()} />;
  if (!b) return null;
  const pane =
    tab === "now" ? (
      <NowPane bot={b} chosen={session} form={form} onExpand={onExpand} />
    ) : tab === "sessions" ? (
      <Sessions bot={b} form={form} />
    ) : tab === "instructions" ? (
      <InstructionsEditor owner={b.owner} handle={b.handle} onSaved={(rev) => changed({ instructions_rev: rev })} />
    ) : tab === "memory" ? (
      <MemoryList owner={b.owner} handle={b.handle} />
    ) : tab === "settings" ? (
      <BotSettings bot={b} ctx={ctx} viewer={who.handle} onChanged={(n) => changed(n)} />
    ) : (
      <AuditLog owner={b.owner} handle={b.handle} />
    );
  if (form === "page")
    return (
      <>
        <Header bot={b} viewer={who.handle} ctx={ctx} onChanged={changed} />
        <div className="mt-6 mb-6 border-b border-line">
          <Tabs label={`@${b.handle}`} current={tab} href={(t) => botAppHref(b.owner, b.handle, t)} tabs={PANEL_TABS.map((id) => ({ id, label: LABEL[id], count: id === "sessions" ? b.busy || null : null }))} />
        </div>
        <div key={tab} className="bot-arrive @container">
          {pane}
        </div>
      </>
    );
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <DockHeader bot={b} viewer={who.handle} ctx={ctx} onChanged={changed} />
      <DockTabs current={tab} busy={b.busy} />
      <div key={tab} className={`bot-arrive @container flex min-h-0 flex-1 flex-col ${tab === "now" ? "" : "overflow-y-auto overscroll-contain px-4 pt-4 pb-6"}`}>
        {pane}
      </div>
    </div>
  );
}

function NoSuchBot({ owner, handle }: { owner: string; handle: string }) {
  return (
    <div className={`${sheet} px-6 py-10 text-center`}>
      <p className="text-[14px] font-medium">
        No bot @{handle} in {owner}
      </p>
      <p className="mx-auto mt-1.5 max-w-sm text-[12.5px] text-muted">It may have been renamed or removed, or this roll doesn&apos;t serve bots yet.</p>
    </div>
  );
}

/** The panes, switched in place: the current one's line slides under it (CSS, 200 ms). */
function DockTabs({ current, busy }: { current: PanelTab; busy: number }) {
  return (
    <div role="tablist" aria-label="Panes" className="scroll-fade-x flex shrink-0 gap-0.5 overflow-x-auto border-b border-line px-2.5 [scrollbar-width:none] max-sm:gap-0 max-sm:px-1.5">
      {PANEL_TABS.map((t) => {
        const on = t === current;
        return (
          <button
            key={t}
            type="button"
            role="tab"
            aria-selected={on}
            onClick={() => setPanelTab(t)}
            className={`relative inline-flex h-9 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12.5px] max-sm:px-1.5 outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 ${on ? "text-fg" : "text-muted hover:text-fg"}`}
          >
            {t === "audit" ? "Audit" : LABEL[t]}
            {t === "sessions" && busy > 0 && <span className="font-mono text-[10.5px] text-subtle tabular-nums">{busy}</span>}
            <span aria-hidden className={`absolute inset-x-2 -bottom-px h-px bg-fg transition-opacity duration-200 ${on ? "opacity-100" : "opacity-0"}`} />
          </button>
        );
      })}
    </div>
  );
}

/**
 * The panel's head: the bot larger (its eyes follow the pointer), its name with "bot", what it's
 * doing in one line with its clock (the sidebar row's line), what its turns run on, and on and
 * off. Stop is the composer's, once.
 */
function DockHeader({ bot: b, viewer, ctx, onChanged }: { bot: BotRow; viewer: string | null; ctx: ReturnType<typeof useOwnerContext>; onChanged: (b: Partial<BotRow>) => void }) {
  const team = useTeam();
  const inbox = useInbox(true);
  const now = Math.floor(Date.now() / 1000);
  const stopped = b.estop || !!ctx?.settings.estop;
  const r = teamRow(b, team.sessions[b.id] ?? [], inbox.items, now, !!ctx?.settings.estop, inbox.status === "ready" ? viewer : null);
  const decision = predict(b, ctx, viewer);
  const pauses = !!ctx?.options?.manage || (b.personal && !!viewer && b.owner_user === viewer);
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
  return (
    <header className="shrink-0 px-4 pt-4 pb-3">
      <div className="flex items-start gap-3.5">
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={52} state={r.state} activity={r.activity} asleep={r.asleep} look />
        <div className="min-w-0 flex-1 pt-0.5">
          <h2 className="flex min-w-0 items-center gap-1.5 pr-14 text-[16px] leading-tight font-semibold tracking-[-0.03em]">
            <span className="truncate">{b.display_name}</span>
            <BotChip />
            {b.personal && <Tag>{b.owner_user === viewer ? "Yours" : `@${b.owner_user}'s`}</Tag>}
            {b.can_lead && <Tag>Lead</Tag>}
          </h2>
          <p className="mt-0.5 truncate font-mono text-[11.5px] text-subtle">
            @{b.owner}/{b.handle}
          </p>
          <p className={`mt-1.5 flex min-w-0 items-baseline gap-1.5 text-[12.5px] ${r.kind === "asks" ? "text-accent" : r.tone === "danger" ? "text-danger" : r.kind === "working" ? "text-fg/85" : "text-muted"}`}>
            <span className={`min-w-0 truncate ${r.kind === "working" ? "shimmer" : ""}`}>
              {r.line ?? (b.busy ? "Working" : "Idle")}
              {r.arg && <span className={`text-muted ${r.code ? "font-mono text-[11.5px]" : ""}`}> {r.arg}</span>}
            </span>
            {r.since !== null && r.kind === "working" && <Clock from={r.since} running now={now} className="shrink-0 !text-[11.5px] text-subtle" />}
            {r.until !== null && (
              <span className="shrink-0 text-subtle">
                · <Countdown at={r.until} />
              </span>
            )}
          </p>
        </div>
      </div>
      <div className="mt-3 flex flex-wrap items-center gap-2">
        {decision?.kind === "run" ? <RunsOn credential={decision.credential} home={b.home} handle={b.handle} org={!!ctx?.org} /> : <span className="text-[12px] text-subtle">{b.home.label}</span>}
        <span className="ml-auto flex items-center gap-2">
          <label
            title={pauses ? undefined : b.personal ? `Only @${b.owner_user} or an admin pauses or resumes it.` : "Only an admin pauses or resumes it."}
            className="flex h-7 items-center gap-2 rounded-lg border border-line px-2 text-[12px] text-muted"
          >
            {stopped ? "Stopped" : b.state === "active" ? "On" : "Paused"}
            <Switch checked={b.state === "active" && !stopped} disabled={busy || stopped || !pauses} onChange={(v) => void run(() => (v ? viewerBots.resume(b.owner, b.handle) : viewerBots.pause(b.owner, b.handle)))} aria-label={`@${b.handle} takes work`} />
          </label>
        </span>
      </div>
      {error && <p className="mt-2 text-[12px] text-danger">{error}</p>}
    </header>
  );
}

/** The expanded page's head: the bot at 56 px, everything the dock's says, the month's spend and the emergency stop. */
function Header({ bot: b, viewer, ctx, onChanged }: { bot: BotRow; viewer: string | null; ctx: ReturnType<typeof useOwnerContext>; onChanged: (b: Partial<BotRow>) => void }) {
  const team = useTeam();
  const inbox = useInbox(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const stopped = b.estop || !!ctx?.settings.estop;
  const display = stopped ? "blocked" : b.display;
  const decision = predict(b, ctx, viewer);
  const r = teamRow(b, team.sessions[b.id] ?? [], inbox.items, Math.floor(Date.now() / 1000), !!ctx?.settings.estop, inbox.status === "ready" ? viewer : null);
  // Turning a stopped bot back on is an admin's; pausing and resuming too, and a personal bot's
  // person's; anyone here can stop it.
  const admin = !!ctx?.options?.manage;
  const pauses = admin || (b.personal && !!viewer && b.owner_user === viewer);
  const waiting = !stopped && b.state === "active" && b.waiting ? heldWhy(b.waiting, b.handle) : null;
  const limit = budgetOf(b, decision?.kind === "run" && decision.credential.mode === "endpoint");
  const budget = limit?.usd ?? null;
  const spent = b.usd_month ?? 0;
  const run = async (f: () => Promise<Partial<BotRow>>) => {
    setBusy(true);
    setError(null);
    try {
      onChanged(await f());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <header className="space-y-4">
      {stopped && (
        <div role="status" className="bot-arrive flex flex-wrap items-center gap-3 rounded-xl border border-danger/40 bg-danger/[0.06] px-4 py-2.5 text-[13px]">
          <OctagonX aria-hidden className="size-4 shrink-0 text-danger" />
          <span className="min-w-0 flex-1">
            <span className="font-medium">{ctx?.settings.estop ? `Every ${b.owner} bot is stopped.` : `@${b.handle} is stopped.`}</span>{" "}
            <span className="text-muted">Its sessions ended; what it pushed stays. It takes no work until {ctx && !ctx.org ? "you turn" : "an admin turns"} it back on.</span>
          </span>
          {b.estop && admin && (
            <button type="button" disabled={busy} onClick={() => void run(() => viewerBots.estop(b.owner, b.handle, false))} className={ghost}>
              Turn back on
            </button>
          )}
        </div>
      )}
      <div className="flex flex-wrap items-start gap-4">
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={56} state={stopped ? "blocked" : r.state} activity={r.activity} asleep={r.asleep} look />
        {/* At least 15rem for the words: narrower, the switch and the stop wrap under them. */}
        <div className="min-w-0 flex-1 basis-60">
          <h1 className="flex flex-wrap items-center gap-2 text-[22px] leading-tight font-semibold tracking-[-0.04em]">
            {b.display_name}
            <BotChip />
            {b.personal && <Tag>{b.owner_user === viewer ? "Yours" : `@${b.owner_user}'s`}</Tag>}
            {b.can_lead && <Tag>Lead</Tag>}
          </h1>
          <p className="mt-0.5 font-mono text-[12.5px] text-subtle">
            @{b.owner}/{b.handle}
          </p>
          <p className="mt-2 max-w-[68ch] text-[13px] leading-relaxed text-muted">{b.role}</p>
          <DotLine className="mt-2.5 text-[12.5px]">
            {b.busy > 0 && !stopped && b.state === "active" ? <StateGlyph state={display} label={display === "blocked" ? `${b.busy} on hold` : `${b.busy} live`} /> : <span className="text-muted">{stopped ? "Stopped" : b.state === "paused" ? "Paused" : "Idle"}</span>}
            <span className="text-muted">
              {modelName(b.model, b.provider)}
              {b.effort ? `, ${b.effort} effort` : ""}
            </span>
            {decision?.kind === "run" ? <RunsOn credential={decision.credential} home={b.home} handle={b.handle} org={!!ctx?.org} /> : <span className="text-subtle">{b.home.label}</span>}
            {budget ? (
              <span className={spent >= budget ? "text-danger" : spent >= budget * 0.8 ? "text-fg" : "text-muted"}>
                <span className="font-mono tabular-nums">{usd(spent)}</span> of {usd(budget)} this month{limit?.fallback ? " (the default on a key)" : ""}
              </span>
            ) : null}
          </DotLine>
          {waiting && (
            <p className="mt-2 max-w-[68ch] text-[12.5px] leading-relaxed text-muted">
              <span className="text-fg/85">On hold:</span> {waiting.text.charAt(0).toLowerCase() + waiting.text.slice(1)}
              {againLine(waiting, Math.floor(Date.now() / 1000))}
            </p>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <label title={pauses ? undefined : b.personal ? `Only @${b.owner_user} or an admin pauses or resumes it.` : "Only an admin pauses or resumes it."} className="flex h-7 max-sm:h-9 items-center gap-2 rounded-lg border border-line px-2.5 text-[12.5px] text-muted">
            {b.state === "active" ? "On" : "Paused"}
            <Switch checked={b.state === "active"} disabled={busy || stopped || !pauses} onChange={(v) => void run(() => (v ? viewerBots.resume(b.owner, b.handle) : viewerBots.pause(b.owner, b.handle)))} aria-label={`@${b.handle} takes work`} />
          </label>
          {!b.estop && (
            <button
              type="button"
              disabled={busy}
              onClick={async () => {
                if (await confirmAction(`Stop @${b.handle} now?`, { action: "Stop now", danger: true, keep: "Keep it running" }).then((ok) => ok)) void run(() => viewerBots.estop(b.owner, b.handle, true));
              }}
              title={ctx && !ctx.org ? "Ends its sessions at once and takes no more work until you turn it back on." : "Ends its sessions at once and takes no more work. Any member can stop it; only an admin turns it back on."}
              className="inline-flex h-7 max-sm:h-9 items-center gap-1.5 rounded-lg border border-danger/40 px-2.5 text-[12.5px] text-danger transition-colors duration-150 hover:bg-danger/[0.08] disabled:opacity-40 outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
            >
              <OctagonX className="size-3.5" />
              Emergency stop
            </button>
          )}
        </div>
      </div>
      {error && <p className="text-[12px] text-danger">{error}</p>}
    </header>
  );
}

/**
 * Now: the session it's on, live (the one asking the viewer first, then the one it's working on),
 * else its latest open chat; or one chosen from its sessions. The transcript is the chat's (the
 * person's words, its last steps, its answer streaming, a request answered in place), with its
 * plan above while it works; the composer under it steers it while it works and, idle, carries the
 * chat on or starts one. In the dock, the whole session (its work log, terminal and checks) is its
 * expanded page.
 */
function NowPane({ bot: b, chosen, form, onExpand }: { bot: BotRow; chosen?: string; form: "dock" | "page"; onExpand?: (session?: string) => void }) {
  const team = useTeam();
  const inbox = useInbox(true);
  const live = team.sessions[b.id] ?? [];
  const asking = inbox.items.find((i) => i.bot.id === b.id)?.request.session;
  const [fresh, setFresh] = useState(false);
  // The latest open chat, read once, for when it isn't on anything.
  const [chat, setChat] = useState<string | null | undefined>(undefined);
  const busyId = asking ?? live[0]?.id;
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
      if (chosen) setPanelSession(s.id);
      return;
    }
    await viewerBots.message(b.owner, b.handle, shown.id, { message, key: newKey() });
    reread();
  };
  const off = b.estop || b.state !== "active";
  const plan = shown ? planOf(shown) : [];
  const where = shown ? subjectHref(shown.subject) : null;
  const ask = (
    <div className="flex flex-col items-center justify-center gap-3 py-12 text-center">
      <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={44} asleep={off} />
      <p className="max-w-[36ch] text-[13px] leading-relaxed text-muted">
        {off ? `@${b.handle} is ${b.estop ? "stopped" : "paused"}.` : `Ask @${b.handle} anything about the repositories it can read. A chat posts nothing anywhere; it pushes only to its own branch.`}
      </p>
    </div>
  );
  const context = shown && (
    <div className="flex min-w-0 items-center gap-2 text-[12px] text-subtle">
      <span className="min-w-0 flex-1 truncate">
        {where ? (
          <Link href={where} className="text-muted hover:text-fg">
            {subjectLine(shown.subject)}
          </Link>
        ) : (
          <span className="text-muted">{subjectTitle(shown.subject)}</span>
        )}
        {turn?.asked_by && <> · asked by @{turn.asked_by}</>}
        {!going && sessionLine(shown, Math.floor(Date.now() / 1000)) && <> · {sessionLine(shown, Math.floor(Date.now() / 1000))}</>}
      </span>
      {chosen && chosen !== busyId && busyId && (
        <button type="button" onClick={() => setPanelSession(undefined)} className="shrink-0 text-muted hover:text-fg">
          Back to now
        </button>
      )}
      {(shown.subject.kind === "chat" || !shown.open) && (
        <button type="button" onClick={() => (setFresh(true), chosen && setPanelSession(undefined))} className="shrink-0 text-muted hover:text-fg">
          New chat
        </button>
      )}
      {form === "dock" ? (
        <button type="button" onClick={() => onExpand?.(shown.id)} title="The whole session: its work log, terminal and checks" className="inline-flex shrink-0 items-center gap-1 text-muted hover:text-fg">
          Session
          <Maximize2 className="size-3.5" />
        </button>
      ) : (
        <Link href={sessionHref(b.owner, b.handle, shown.id)} className="inline-flex shrink-0 items-center gap-1 text-muted hover:text-fg">
          Whole session
          <ArrowUpRight className="size-3.5" />
        </Link>
      )}
    </div>
  );
  const body = (
    <>
      {plan.length > 0 && going && (
        <div className="mb-5 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-3">
          <PlanList plan={plan} moving={turn?.state === "running"} />
        </div>
      )}
      <ChatTranscript session={shown} owner={b.owner} handle={b.handle} avatar={b.avatar} onChanged={reread} empty={id && !shown ? <Rows n={2} /> : ask} />
    </>
  );
  const composer = (
    <Composer
      running={going}
      label={`Message @${b.handle}`}
      placeholder={off ? `@${b.handle} is ${b.estop ? "stopped" : "paused"}` : going ? `Message @${b.handle}: it reads it at its next step` : shown?.open ? `Ask @${b.handle} to do more here` : `Ask @${b.handle}`}
      disabled={off}
      onSend={send}
      stopping={stopping}
      onStop={() => {
        if (!shown) return;
        setStopping(true);
        void viewerBots.stop(b.owner, b.handle, shown.id).then((s) => (setSession(s), putTeamSession(s)), () => setStopping(false));
      }}
    />
  );
  if (form === "page")
    return (
      <section className={`${sheet} flex min-h-[520px] flex-col overflow-hidden`}>
        {context && <div className="border-b border-line px-4 py-2.5">{context}</div>}
        <div className="min-h-0 flex-1 overflow-y-auto px-4 py-5 sm:px-6">{body}</div>
        <div className="border-t border-line px-3 pt-3 pb-1.5 sm:px-4">{composer}</div>
      </section>
    );
  return (
    <>
      {context && <div className="shrink-0 border-b border-line px-4 py-2">{context}</div>}
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 py-4">{body}</div>
      <div className="shrink-0 border-t border-line px-3 pt-2.5 pb-1">{composer}</div>
    </>
  );
}

function Sessions({ bot: b, form }: { bot: BotRow; form: "dock" | "page" }) {
  const list = useLoad(() => viewerBots.botSessions(b.owner, b.handle), [b.owner, b.handle]);
  // Each session moves on the owner's stream, whole: its row is kept as it is now (a new one goes
  // on top). A slow read only while the stream is down.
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
  // Stopping a bot ends its sessions: read them again at once, not at the next poll.
  const stateSeen = useRef(`${b.estop}:${b.state}`);
  useEffect(() => {
    const now = `${b.estop}:${b.state}`;
    if (stateSeen.current === now) return;
    stateSeen.current = now;
    void reload();
  }, [b.estop, b.state, reload]);
  const now = useNow(true, Math.floor(Date.now() / 1000));
  const limit = budgetOf(b, false);
  const spent = b.usd_month ?? 0;
  const alert = !!limit && spent >= limit.usd * 0.8;
  if (list.status === "loading") return <Rows n={4} />;
  if (list.status === "absent") return <NoBotsHere what="Sessions" />;
  if (list.status === "error") return <Failed what="its sessions" error={list.error} onRetry={() => void list.reload()} />;
  const rows = (list.data ?? []).filter((s) => s.subject.kind !== "test");
  const open = rows.filter((s) => s.open);
  const past = rows.filter((s) => !s.open);
  return (
    <div className="space-y-6">
      {alert && <BudgetAlert spent={spent} budget={limit.usd} fallback={limit.fallback} handle={b.handle} href={botAppHref(b.owner, b.handle, "settings") + "#budget"} />}
      {!rows.length ? (
        <FirstRun
          face={b}
          size={form === "dock" ? 64 : 96}
          title="No sessions yet"
          action={
            <Link href={botAppHref(b.owner, b.handle)} className={solid}>
              <Plus className="size-3.5" />
              Start a chat
            </Link>
          }
        >
          What @{b.handle} works on shows here. Mention it on a pull request or an issue, hand it an issue, or start a chat to try it.
        </FirstRun>
      ) : (
        <>
          {open.length > 0 && <SessionGroup title="Open" rows={open} now={now} bot={b} />}
          {past.length > 0 && <SessionGroup title="Earlier" rows={past} now={now} bot={b} />}
        </>
      )}
    </div>
  );
}

/** A session's row from the whole record the stream carries. */
function summaryOf(s: SessionView): SessionSummary {
  const { id, bot, handle, owner, subject, open, ended, display, waiting_for, held, halted, branch, change_id, turn_count, started_by, created_at, updated_at } = s;
  return { id, bot, handle, owner, subject, open, ended, display, waiting_for, held, halted, branch, change_id, turn_count, started_by, created_at, updated_at };
}

/** A bot's sessions, open then earlier. A row opens the session: in the panel, its Now; on the page, its own page. */
function SessionGroup({ title, rows, now, bot }: { title: string; rows: SessionSummary[]; now: number; bot: BotRow }) {
  return (
    <section>
      <h2 className="mb-2 px-1 text-[12px] font-medium text-subtle">{title}</h2>
      <ul className={`${sheet} divide-y divide-line overflow-hidden`}>
        {rows.map((s) => {
          const where = subjectHref(s.subject);
          return (
            <li key={s.id} className="relative flex items-center gap-3 px-4 py-3 transition-colors duration-150 hover:bg-fg/[0.025]">
              <StateGlyph state={s.display} word={false} />
              <Link href={sessionHref(bot.owner, bot.handle, s.id)} className="min-w-0 flex-1 outline-none after:absolute after:inset-0 focus-visible:after:ring-2 focus-visible:after:ring-accent/70">
                <span className="block truncate text-[13.5px]">{subjectTitle(s.subject)}</span>
                <span className="mt-0.5 block truncate text-[12px] text-muted">
                  {s.subject.repo ? (
                    <span className="font-mono text-[11.5px]">
                      {s.subject.repo}#{s.subject.number}
                    </span>
                  ) : s.subject.kind === "test" ? (
                    "Test chat"
                  ) : (
                    "Direct chat"
                  )}
                  {/* What it waits on, or how it ended, first: a narrow row truncates from the end.
                      The words follow the glyph (`display`): `ended` is "stopped" for a finished chat a person closed too. */}
                  {sessionLine(s, now) && ` · ${sessionLine(s, now)}`}
                  <span className="text-subtle">
                    {" "}
                    · asked by @{s.started_by} · {s.turn_count} {s.turn_count === 1 ? "turn" : "turns"}
                  </span>
                </span>
              </Link>
              {bot.can_lead && s.subject.kind === "work" && (
                <Link href={`${botAppHref(bot.owner, bot.handle)}/goals/${encodeURIComponent(s.subject.id)}`} className="relative z-10 text-[12px] text-subtle hover:text-fg">
                  Team
                </Link>
              )}
              {where && (
                <Link href={where} className="relative z-10 hidden text-[12px] text-subtle hover:text-fg @md:block">
                  {s.subject.kind === "change" ? "Pull request" : "Issue"}
                </Link>
              )}
              <span className="w-16 shrink-0 text-right text-[12px] text-subtle tabular-nums">{ago(s.updated_at, now)}</span>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

/** The profile link a page's actions carry. */
export function ProfileLink({ owner, handle }: { owner: string; handle: string }) {
  return (
    <Link href={botHref(owner, handle)} className={ghost}>
      Profile
      <ArrowUpRight className="size-3.5" />
    </Link>
  );
}
