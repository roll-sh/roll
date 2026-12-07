import { ArrowUpRight, OctagonX, Plus } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { AppShell } from "@/components/app-shell";
import { confirmAction } from "@/components/confirm-dialog";
import { Link } from "@/components/link";
import { Switch } from "@/components/ui";
import { botHref, newKey, subjectHref, subjectTitle, viewerBots, type BotRow, type SessionSummary, type SessionView } from "@/lib/bots-api";
import { activeTurn, againLine, budgetOf, heldWhy, modelName } from "@/lib/bot-state";
import { newer, usePollWhenDown, useBotStream } from "@/lib/bots-live";
import { ago } from "@/lib/time";
import { DotLine, errorText, Failed, FirstRun, ghost, NoBotsHere, Rows, sheet, solid, Tabs, Tag, usd, useLoad, useWho } from "./app-ui";
import { BotAvatar } from "./bot-avatar";
import { BotChip } from "./bot-chip";
import { botAppHref } from "./bots-list";
import { ChatTranscript, Composer } from "./chat";
import { useNow } from "./clock";
import { AuditLog, BotSettings } from "./bot-settings";
import { InstructionsEditor } from "./instructions-editor";
import { MemoryList } from "./memory-list";
import { predict, useOwnerContext } from "./owner-context";
import { RunsOn } from "./runs-on";
import { StateGlyph } from "./state-glyph";

import type { BotPageTab } from "@/lib/bots-tabs";

/**
 * A bot in the app (`/app/bots/{owner}/{handle}`, docs/code/bots.md §10.2.4): who it is and what
 * it's doing, on and off and the emergency stop in its header, then its sessions, a direct chat,
 * its instructions (versions and what changed), its memory, its settings (what it runs on, what it
 * may touch, when it works, its budget) and its audit log. A bot's profile (`/{owner}/@{handle}`)
 * is what anyone sees; this is what its members work with.
 */
export function BotPage({ owner, handle, tab }: { owner: string; handle: string; tab: BotPageTab }) {
  const who = useWho();
  const bot = useLoad(who.status === "in" ? () => viewerBots.appBot(owner, handle) : null, [owner, handle, who.status]);
  const b = bot.data;
  // Its record moves with its sessions on the owner's stream; a slow read only while that's down.
  const live = useBotStream(b ? [b.owner] : [], (ev) => {
    if (ev.type === "bot" && b && ev.bot.id === b.id && newer(b, ev.bot)) bot.set(ev.bot);
  });
  usePollWhenDown(live || !b, () => void bot.reload());
  const ctx = useOwnerContext(b ? owner : null, !!b && !(b.owner === who.handle));
  const crumb = (
    <span className="flex min-w-0 items-center gap-1.5">
      <Link href="/app/bots" className="text-muted hover:text-fg">
        Bots
      </Link>
      <span className="text-line-3">/</span>
      <span className="truncate">{b?.display_name ?? `@${handle}`}</span>
    </span>
  );
  if (who.status === "out") return <AppShell crumb={crumb}><div className={`${sheet} px-6 py-8 text-[13px] text-muted`}>Sign in to see this bot.</div></AppShell>;
  return (
    <AppShell crumb={crumb} actions={b ? <Link href={botHref(b.owner, b.handle)} className={ghost}>Profile<ArrowUpRight className="size-3.5" /></Link> : undefined}>
      <div className="mx-auto max-w-5xl">
        {bot.status === "loading" ? (
          <Rows n={4} />
        ) : bot.status === "absent" ? (
          <NoSuchBot owner={owner} handle={handle} />
        ) : bot.status === "error" ? (
          <Failed what={`@${handle}`} error={bot.error} onRetry={() => void bot.reload()} />
        ) : (
          b && (
            <>
              <Header bot={b} viewer={who.handle} ctx={ctx} onChanged={(n) => bot.set({ ...b, ...n })} />
              <div className="mt-6 mb-6 border-b border-line">
                <Tabs
                  label={`@${b.handle}`}
                  current={tab}
                  href={(t) => botAppHref(owner, handle, t === "sessions" ? undefined : t)}
                  tabs={[
                    { id: "sessions", label: "Sessions", count: b.busy || null },
                    { id: "chat", label: "Chat" },
                    { id: "instructions", label: "Instructions" },
                    { id: "memory", label: "Memory" },
                    { id: "settings", label: "Settings" },
                    { id: "audit", label: "Audit log" },
                  ]}
                />
              </div>
              <div key={tab} className="bot-arrive">
                {tab === "sessions" ? (
                  <Sessions bot={b} />
                ) : tab === "chat" ? (
                  <Chat bot={b} />
                ) : tab === "instructions" ? (
                  <InstructionsEditor owner={owner} handle={handle} onSaved={(rev) => bot.set({ ...b, instructions_rev: rev })} />
                ) : tab === "memory" ? (
                  <MemoryList owner={owner} handle={handle} />
                ) : tab === "settings" ? (
                  <BotSettings bot={b} ctx={ctx} viewer={who.handle} onChanged={(n) => bot.set(n)} />
                ) : (
                  <AuditLog owner={owner} handle={handle} />
                )}
              </div>
            </>
          )
        )}
      </div>
    </AppShell>
  );
}

function NoSuchBot({ owner, handle }: { owner: string; handle: string }) {
  return (
    <div className={`${sheet} px-6 py-10 text-center`}>
      <p className="text-[14px] font-medium">
        No bot @{handle} in {owner}
      </p>
      <p className="mx-auto mt-1.5 max-w-sm text-[12.5px] text-muted">It may have been renamed or removed, or this roll doesn&apos;t serve bots yet.</p>
      <Link href="/app/bots" className={`${ghost} mt-4`}>
        All bots
      </Link>
    </div>
  );
}

function Header({ bot: b, viewer, ctx, onChanged }: { bot: BotRow; viewer: string | null; ctx: ReturnType<typeof useOwnerContext>; onChanged: (b: Partial<BotRow>) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const stopped = b.estop || !!ctx?.settings.estop;
  const display = stopped ? "blocked" : b.display;
  const decision = predict(b, ctx, viewer);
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
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={56} state={display === "done" ? undefined : display} />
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
            <span className="text-muted">{modelName(b.model, b.provider)}{b.effort ? `, ${b.effort} effort` : ""}</span>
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

function Sessions({ bot: b }: { bot: BotRow }) {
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
          title="No sessions yet"
          action={
            <Link href={botAppHref(b.owner, b.handle, "chat")} className={solid}>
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

/** Why a session's turn waits, in a few words, with when it looks again in the reader's clock. */
function heldLine(s: SessionSummary, now: number): string {
  const why = s.held ? heldWhy(s.held, s.handle) : null;
  if (!why) return "on hold";
  return `on hold: ${why.text.charAt(0).toLowerCase()}${why.text.slice(1).replace(/\.$/, "")}${againLine(why, now).replace(/^ It /, ", ").replace(/\.$/, "")}`;
}

export function BudgetAlert({ spent, budget, fallback = false, handle, href }: { spent: number; budget: number; fallback?: boolean; handle: string; href?: string }) {
  const over = spent >= budget;
  const of = fallback ? `${usd(budget)} (the default on a key)` : usd(budget);
  return (
    <div role="status" className={`flex flex-wrap items-center gap-3 rounded-xl border px-4 py-2.5 text-[13px] ${over ? "border-danger/40 bg-danger/[0.05]" : "border-line-2 bg-fg/[0.03]"}`}>
      <span className="min-w-0 flex-1">
        <span className="font-medium">{over ? `@${handle} has spent its ${of} for this month.` : `@${handle} has spent ${Math.round((spent / budget) * 100)}% of its budget.`}</span>{" "}
        <span className="text-muted">{over ? "Work on a key waits until the 1st, or until its budget is raised." : `${usd(spent)} of ${of}. At 100% work on a key waits.`}</span>
      </span>
      {href && (
        <Link href={href} className={ghost}>
          {over ? "Raise the budget" : "Budget"}
        </Link>
      )}
    </div>
  );
}

/** A session's row from the whole record the stream carries. */
function summaryOf(s: SessionView): SessionSummary {
  const { id, bot, handle, owner, subject, open, ended, display, waiting_for, held, branch, change_id, turn_count, started_by, created_at, updated_at } = s;
  return { id, bot, handle, owner, subject, open, ended, display, waiting_for, held, branch, change_id, turn_count, started_by, created_at, updated_at };
}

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
              <Link href={`${botAppHref(bot.owner, bot.handle)}/sessions/${encodeURIComponent(s.id)}`} className="min-w-0 flex-1 outline-none after:absolute after:inset-0 focus-visible:after:ring-2 focus-visible:after:ring-accent/70">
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
                  {/* What it waits on, or how it ended, first: on a phone the line truncates from the end.
                      The words follow the glyph (`display`): `ended` is "stopped" for a finished chat a person closed too. */}
                  {s.waiting_for ? ` · waiting for @${s.waiting_for}` : s.held ? ` · ${heldLine(s, now)}` : s.display === "stopped" || s.display === "failed" ? ` · ${s.display}` : ""}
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
                <Link href={where} className="relative z-10 hidden text-[12px] text-subtle hover:text-fg sm:block">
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

/** A direct chat: the latest open one, or a new one with the first message. */
function Chat({ bot: b }: { bot: BotRow }) {
  const list = useLoad(() => viewerBots.botSessions(b.owner, b.handle), [b.owner, b.handle]);
  const [session, setSession] = useState<SessionView | null>(null);
  const [fresh, setFresh] = useState(false);
  const picked = useRef(false);
  useEffect(() => {
    if (picked.current || list.status !== "ready") return;
    picked.current = true;
    const chat = list.data.find((s) => s.subject.kind === "chat" && s.open);
    if (chat) void viewerBots.session(b.owner, b.handle, chat.id).then(setSession, () => null);
  }, [list.status, list.data, b.owner, b.handle]);
  const going = !!session && !!activeTurn(session.turns) && ["queued", "dispatching", "running", "waiting", "stopping"].includes(activeTurn(session.turns)!.state);
  const held = !!session && activeTurn(session.turns)?.state === "held";
  // The chat moves on the owner's stream, whole; while that's down, it's read again (every 3 s while
  // it works, 15 s while a turn holds).
  const live = useBotStream([b.owner], (ev) => {
    if (ev.type === "bot_session" && ev.session.id === session?.id) setSession((s) => (s && newer(s, ev.session) ? ev.session : s));
  });
  useEffect(() => {
    if (live || (!going && !held) || !session) return;
    const t = window.setInterval(() => void viewerBots.session(b.owner, b.handle, session.id).then(setSession, () => null), going ? 3000 : 15_000);
    return () => window.clearInterval(t);
  }, [live, going, held, session?.id, b.owner, b.handle]); // eslint-disable-line react-hooks/exhaustive-deps
  const send = async (message: string) => {
    if (!session || fresh) {
      const s = await viewerBots.startSession(b.owner, b.handle, { subject: { kind: "chat" }, message, key: newKey() });
      setFresh(false);
      setSession(s);
      return;
    }
    await viewerBots.message(b.owner, b.handle, session.id, { message, key: newKey() });
    setSession(await viewerBots.session(b.owner, b.handle, session.id));
  };
  const [stopping, setStopping] = useState(false);
  useEffect(() => {
    if (!going) setStopping(false);
  }, [going]);
  if (list.status === "absent") return <NoBotsHere what="Chats" />;
  const stopped = b.estop || b.state !== "active";
  return (
    <section className={`${sheet} flex min-h-[520px] flex-col overflow-hidden`}>
      <div className="flex items-center justify-between gap-3 border-b border-line px-4 py-2.5">
        <p className="min-w-0 truncate text-[13px] font-medium">
          {session && !fresh ? subjectTitle(session.subject) : "New chat"}
          <span className="font-normal text-subtle"> · only you see this</span>
        </p>
        {session && !fresh && (
          <button type="button" onClick={() => setFresh(true)} className="shrink-0 py-1 text-[12px] whitespace-nowrap text-muted hover:text-fg">
            New chat
          </button>
        )}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-5 sm:px-6">
        <ChatTranscript
          session={fresh ? null : session}
          owner={b.owner}
          handle={b.handle}
          avatar={b.avatar}
          empty={
            <div className="flex flex-col items-center justify-center gap-3 py-16 text-center">
              <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={44} />
              <p className="max-w-[40ch] text-[13px] leading-relaxed text-muted">Ask @{b.handle} anything about the repositories it can read. A chat posts nothing anywhere; it pushes only to its own branch.</p>
            </div>
          }
        />
      </div>
      <div className="border-t border-line px-3 pt-3 pb-1.5 sm:px-4">
        <Composer
          running={going && !fresh}
          label={`Message @${b.handle}`}
          placeholder={stopped ? `@${b.handle} is ${b.estop ? "stopped" : "paused"}` : going ? `Message @${b.handle}` : `Ask @${b.handle}`}
          disabled={stopped}
          onSend={send}
          stopping={stopping}
          onStop={() => {
            if (!session) return;
            setStopping(true);
            void viewerBots.stop(b.owner, b.handle, session.id).then(setSession, () => setStopping(false));
          }}
        />
      </div>
    </section>
  );
}
