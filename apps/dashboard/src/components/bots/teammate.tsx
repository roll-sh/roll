import { openGatewayPopup } from "@/components/agents/gateway/popup-state";
import { useNavigate } from "@tanstack/react-router";
import { BookMarked, ChevronDown, Eraser, ListTodo, Maximize2, Minimize2, MoreHorizontal, Pause, Play, Trash2, UserRound, X } from "lucide-react";
import { Suspense, useEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { useKept } from "@/components/agents/ui/kept";
import { Menu, MenuItem, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Link } from "@/components/link";
import { useHere } from "@/lib/use-here";
import { sameHome, viewerBots, type BotRow, type SessionSummary } from "@/lib/bots-api";
import { blockerOf, type Blocker } from "@/lib/bot-blocker";
import { colorVars, useBotColor } from "@/lib/bot-color";
import { activeTurn, modelLabel, planOf, sessionLine, subjectLine } from "@/lib/bot-state";
import { hasJob, whenItWorks } from "@/lib/bot-templates";
import { routineWhen } from "@/lib/bot-together";
import { localZone } from "@/lib/automations-ui";
import { usePollWhenDown, useBotStream } from "@/lib/bots-live";
import { useInbox } from "@/lib/bots-inbox";
import { botAppHref, sessionHref, type PanelPane } from "@/lib/bots-panel";
import { mergeBot, putTeamBot, teamRow, useTeam, type TeamRow } from "@/lib/bots-team";
import { ago } from "@/lib/time";
import { Failed, Rows, useLoad, useWho } from "./app-ui";
import { errorText } from "@/lib/error-text";
import { BotAvatar } from "./bot-avatar";
import { BotChip } from "./bot-chip";
import { gone, ProfileBody, removeBot, RepositoryAccess, SETTINGS_GROUPS, type SettingsGroup } from "./bot-settings";
import { ChatTranscript, Composer, useOlderOnScroll, type ChatContext } from "./chat";
import { Clock, Countdown, useNow } from "./clock";
import { useOwnerContext, predict, type OwnerContext } from "./owner-context";
import { StateGlyph } from "./state-glyph";
import { useChat } from "./use-chat";
import { OpenAgent } from "./chat-together";
import { onDemand } from "@/components/on-demand";
import { Split, useRoomy } from "./split";

/** The agents' canvas is heavy: loaded only where there's room to show it. */
const BotCanvas = onDemand(() => import("./bot-canvas").then((m) => m.BotCanvas));

const icon = "grid size-8 place-items-center rounded-lg text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60 data-popup-open:bg-fg/[0.06] data-popup-open:text-fg";

export interface TeammateProps {
  owner: string;
  handle: string;
  /** What slides over the chat: nothing, the profile (at `group`), or its work. */
  pane: PanelPane;
  group?: string;
  /** `dock`: the panel beside any page; `page`: the panel expanded to the window. */
  form: "dock" | "page";
  /** A turn of the chat to land on (a link to it, `#turn-btn_…`). */
  turn?: string;
  onPane: (pane: PanelPane, group?: string) => void;
  /** The panel's ×. */
  onClose?: () => void;
  /** Open full view (the panel expanded to the window). */
  onExpand?: () => void;
  /** Back into the panel beside the page it came from (the expanded page's). */
  onShrink?: () => void;
}

const groupOf = (g: string | undefined): SettingsGroup | null => (g && (SETTINGS_GROUPS as readonly string[]).includes(g) ? (g as SettingsGroup) : null);

/**
 * A bot as a teammate (docs/code/bots.md §10.2): the viewer's one conversation with it, like a
 * messenger's. A slim header (its living head, its name and the "bot" chip, one line of what it's
 * doing or what it does, its model, "…"), a quiet line of the work it has open on issues and pull
 * requests, the conversation in one readable column, and the composer at its foot. Its profile
 * and its work list slide in from the right as a sheet. Two forms: `dock`, the panel beside any
 * page, and `page`, the panel expanded to the window, where the chat has a canvas of the bot's
 * work and agents beside it (`BotCanvas`).
 */
export function TeammateBot(p: TeammateProps) {
  const { owner, handle } = p;
  const who = useWho();
  const team = useTeam();
  const bot = useLoad(who.status === "in" ? () => viewerBots.appBot(owner, handle) : null, [owner, handle, who.status]);
  // The team's copy moves on every page; the bot's own read fills in until it's there.
  const mine = team.bots.find((x) => x.owner.toLowerCase() === owner.toLowerCase() && x.handle.toLowerCase() === handle.toLowerCase());
  const b = mine ? mergeBot(bot.data, mine) : bot.data ?? null;
  const live = useBotStream(b ? [b.owner] : [], (ev) => {
    if (ev.type === "bot" && b && ev.bot.id === b.id) {
      const next = mergeBot(b, ev.bot);
      if (next !== b) bot.set(next);
    }
  });
  usePollWhenDown(live || !b, () => void bot.reload());
  const ctx = useOwnerContext(b ? b.owner : null, !!b && b.owner !== who.handle);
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
  return <Messenger key={b.id} bot={b} ctx={ctx} viewer={who.handle} props={p} onChanged={changed} />;
}

const sheetTitles = { work: "Work", access: "Repository access", profile: "Profile" };

function Messenger({ bot: b, ctx, viewer, props: p, onChanged }: { bot: BotRow; ctx: OwnerContext | null; viewer: string | null; props: TeammateProps; onChanged: (b: Partial<BotRow>) => void }) {
  const chat = useChat(b, viewer);
  const pane = p.pane === "profile" && p.group === "access" ? "access" : p.pane;
  const sheet = useKept<keyof typeof sheetTitles>(pane === "chat" ? null : pane);
  const page = p.form === "page";
  // The full page with room for it has two sides: the chat, and a canvas of what the bot and its agents are doing.
  const beside = useRoomy() && page;
  const [agent, setAgent] = useState<string | null>(null);
  const talk = (
    <>
      <WorkLine bot={b} />
      <Conversation bot={b} ctx={ctx} c={chat} form={p.form} landing={p.turn} onAccess={() => p.onPane("profile", "access")} />
    </>
  );
  return (
    <div className="relative flex min-h-0 flex-1 overflow-hidden">
      <div className="flex min-w-0 flex-1 flex-col">
        <Header bot={b} ctx={ctx} viewer={viewer} props={p} onChanged={onChanged} onFresh={() => void chat.fresh().catch(() => null)} />
        {beside ? (
          <Split
            label="Resize the chat"
            left={<OpenAgent.Provider value={setAgent}>{talk}</OpenAgent.Provider>}
            right={
              <Suspense fallback={null}>
                <BotCanvas bot={b} chat={chat.chat} open={agent} onOpen={setAgent} />
              </Suspense>
            }
          />
        ) : (
          talk
        )}
      </div>
      {sheet.value && (
        <Sheet open={sheet.open} page={page} title={sheetTitles[sheet.value]} onClose={() => p.onPane("chat")}>
          {sheet.value === "work" && <WorkList bot={b} visible={sheet.open} />}
          {sheet.value === "access" && <RepositoryAccess bot={b} visible={sheet.open} />}
          {sheet.value === "profile" && <ProfileBody bot={b} ctx={ctx} viewer={viewer} onChanged={onChanged} open={groupOf(p.group)} visible={sheet.open} />}
        </Sheet>
      )}
    </div>
  );
}

function Note({ children }: { children: ReactNode }) {
  return <div className="px-6 py-10 text-center text-[13px] text-muted">{children}</div>;
}

/**
 * The sheet that slides in from the right (240 ms, the drawer curve) and back out: over the whole
 * panel, or on the full page (`page`) over its right side. It
 * mounts on first opening and stays, so going back and forth keeps where it was; still, inert and
 * hidden while shut. Escape closes it.
 */
function Sheet({ open, page, title, onClose, children }: { open: boolean; page: boolean; title: string; onClose: () => void; children: ReactNode }) {
  const close = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (open) close.current?.focus({ preventScroll: true });
  }, [open]);
  return (
    <div className={`absolute inset-y-0 right-0 z-30 w-full ${page ? "max-w-[420px]" : ""} ${open ? "" : "pointer-events-none"}`}>
      <aside
        inert={!open}
        aria-hidden={!open}
        aria-label={title}
        onKeyDown={(e) => {
          if (e.key === "Escape" && open && !(e.target instanceof HTMLTextAreaElement || (e.target instanceof HTMLInputElement && e.target.type !== "radio"))) {
            e.preventDefault();
            e.stopPropagation();
            onClose();
          }
        }}
        className={`absolute inset-y-0 right-0 flex w-full flex-col bg-sheet transition-[translate,opacity] duration-[240ms] ease-drawer motion-reduce:transition-none ${page ? "border-l border-line-2 shadow-sheet" : ""} ${open ? "translate-x-0 opacity-100" : "translate-x-6 opacity-0"}`}
      >
        <header className="flex h-14 shrink-0 items-center gap-2 border-b border-line pr-2.5 pl-4">
          <h2 className="flex-1 text-[14px] font-semibold tracking-[-0.02em]">{title}</h2>
          <button ref={close} type="button" onClick={onClose} aria-label={`Close ${title.toLowerCase()}`} title="Close (Esc)" className={icon}>
            <X className="size-4" />
          </button>
        </header>
        <div key={title} className="@container min-h-0 flex-1 overflow-y-auto overscroll-contain px-4">{children}</div>
      </aside>
    </div>
  );
}

/** The slim header: the head, the name with its chip, one line under it; its model, "…", and close or shrink. */
function Header({ bot: b, ctx, viewer, props: p, onChanged, onFresh }: { bot: BotRow; ctx: OwnerContext | null; viewer: string | null; props: TeammateProps; onChanged: (b: Partial<BotRow>) => void; onFresh: () => void }) {
  const team = useTeam();
  const inbox = useInbox(true);
  const navigate = useNavigate();
  const color = useBotColor(b.owner, b.handle, b.avatar);
  const now = Math.floor(Date.now() / 1000);
  const r = teamRow(b, team.sessions[b.id] ?? [], inbox.items, now, !!ctx?.settings.estop, inbox.status === "ready" ? viewer : null);
  const admin = !!ctx?.options?.manage;
  const mineToo = b.personal && !!viewer && b.owner_user === viewer;
  const pauses = admin || mineToo;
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
    if (k === "model") return p.onPane("profile", "model");
    // The gateway's Accounts, opened where the gateway lives.
    if (k === "gateway") openGatewayPopup("accounts");
    void navigate({ href: "/dashboard/agents" });
  };
  const stopped = b.estop || !!ctx?.settings.estop || b.state === "stopped";
  const page = p.form === "page";
  const goal = useGoalLine(b);
  return (
    <header className="@container relative shrink-0 border-b border-line" style={{ ["--tint" as string]: colorVars(color).fill }}>
      {/* A hint of its colour behind its head. */}
      <span aria-hidden className="pointer-events-none absolute inset-0 bg-[color-mix(in_oklab,var(--tint)_6%,transparent)]" />
      <div className={`relative flex min-h-14 items-center gap-1 py-2 pr-2 ${page ? "pl-4 sm:pl-5" : "pl-4"}`}>
        <button type="button" onClick={() => p.onPane(p.pane === "profile" && p.group !== "access" ? "chat" : "profile")} aria-label={`${b.display_name}'s profile`} className="mr-2 shrink-0 rounded-full outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
          <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={page ? 34 : 32} state={r.state} activity={r.activity} asleep={r.asleep} look />
        </button>
        <div className="min-w-0 flex-1">
          <h1 className="flex min-w-0 items-center gap-1.5 leading-tight">
            <span className="truncate text-[14.5px] font-semibold tracking-[-0.025em]">{b.display_name}</span>
            <BotChip />
          </h1>
          <StateLine row={r} about={goal ?? b.role} blocker={error ? { text: error, fix: null, until: null } : blocker} busy={busy} onFix={fix} now={now} />
        </div>
        <ModelChip bot={b} ctx={ctx} edits={admin || mineToo} onChanged={onChanged} narrow={!page} />
        <Menu>
          <MenuTrigger aria-label="More" title="More" className={icon}>
            <MoreHorizontal className="size-4" />
          </MenuTrigger>
          <MenuPopup align="end" className="min-w-44">
            <MenuItem onClick={() => p.onPane("profile")}>
              <UserRound className="size-3.5" />
              Profile
            </MenuItem>
            <MenuItem onClick={() => p.onPane("profile", "access")}>
              <BookMarked className="size-3.5" />
              Repository access
            </MenuItem>
            <MenuItem onClick={onFresh}>
              <Eraser className="size-3.5" />
              Start fresh
            </MenuItem>
            <MenuItem onClick={() => p.onPane("work")}>
              <ListTodo className="size-3.5" />
              Work
            </MenuItem>
            {pauses && !stopped && (
              <MenuItem disabled={busy} onClick={() => void run(() => (b.state === "active" ? viewerBots.pause(b.owner, b.handle) : viewerBots.resume(b.owner, b.handle)))}>
                {b.state === "active" ? <Pause className="size-3.5" /> : <Play className="size-3.5" />}
                {b.state === "active" ? "Pause" : "Resume"}
              </MenuItem>
            )}
            {(admin || mineToo) && (
              <>
                <MenuSeparator />
                <MenuItem
                  variant="destructive"
                  onClick={async () => {
                    if (!(await removeBot(b))) return;
                    void run(async () => {
                      await viewerBots.remove(b.owner, b.handle);
                      gone(b);
                      if (page) void navigate({ href: "/dashboard" });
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
        {p.onExpand && (
          <button type="button" onClick={p.onExpand} aria-label="Open full view" title="Open full view" className={icon}>
            <Maximize2 className="size-4" />
          </button>
        )}
        {p.onShrink && (
          <button type="button" onClick={p.onShrink} aria-label="Shrink" title="Back into the panel beside the page" className={icon}>
            <Minimize2 className="size-4" />
          </button>
        )}
        {p.onClose && (
          <button type="button" onClick={p.onClose} aria-label="Close" title="Close (Esc)" className={icon}>
            <X className="size-4" />
          </button>
        )}
      </div>
    </header>
  );
}

/** The model as a quiet chip; for someone who may change it, a picker of the models its computer has. */
function ModelChip({ bot: b, ctx, edits, onChanged, narrow }: { bot: BotRow; ctx: OwnerContext | null; edits: boolean; onChanged: (b: Partial<BotRow>) => void; narrow: boolean }) {
  const homes = ctx?.options?.homes ?? null;
  const label = modelLabel(b, homes);
  const home = homes?.find((h) => sameHome(h.home, b.home));
  const models = home?.providers.find((x) => x.id === b.provider)?.models ?? [];
  const value = b.model ?? models.find((m) => m.default)?.id ?? null;
  const chip = `mr-1 inline-flex h-7 min-w-0 shrink items-center gap-1 rounded-full border border-line-2 px-2.5 text-[12px] text-muted transition-colors duration-150 @max-[440px]:hidden ${narrow ? "max-w-[140px]" : "max-w-[180px]"}`;
  if (!edits || models.length < 2)
    return (
      <span className={chip} title={`Model: ${label}`}>
        <span className="truncate">{label}</span>
      </span>
    );
  return (
    <Menu>
      <MenuTrigger aria-label={`Model: ${label}`} title="Model" className={`${chip} hover:border-line-3 hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60 data-popup-open:text-fg`}>
        <span className="truncate">{label}</span>
        <ChevronDown aria-hidden className="size-3.5 shrink-0" />
      </MenuTrigger>
      <MenuPopup align="end" className="min-w-44">
        <MenuRadioGroup
          value={value}
          onValueChange={(v) => {
            const model = String(v);
            if (model === value) return;
            onChanged({ model });
            void viewerBots.patch(b.owner, b.handle, { model }).then(onChanged, () => onChanged({ model: b.model }));
          }}
        >
          {models.map((m) => (
            <MenuRadioItem key={m.id} value={m.id} closeOnClick>
              {m.name}
            </MenuRadioItem>
          ))}
        </MenuRadioGroup>
      </MenuPopup>
    </Menu>
  );
}

/**
 * What it's doing ("Reading src/lib.rs · 0:23"), what it asks, or why it can't run with the one
 * thing that fixes it; idle and able, what it does.
 */
function StateLine({ row: r, about, blocker, busy, onFix, now }: { row: TeamRow; about: string; blocker: Blocker | null; busy: boolean; onFix: (k: NonNullable<Blocker["fix"]>["kind"]) => void; now: number }) {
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
  if (!r.line || (r.kind === "idle" && r.tone !== "danger"))
    return about ? (
      <p key="about" className="fade-in mt-0.5 truncate text-[12px] text-muted">
        {about}
      </p>
    ) : null;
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

/** Suggestions for an empty chat: believable asks for what it does (a manager plans first). */
export function suggestions(b: Pick<BotRow, "can_lead" | "role">): string[] {
  if (b.can_lead) return ["Plan a feature", "What's left on the current goal?", "Break an issue into parts"];
  if (/review/i.test(b.role)) return ["Review the open pull requests", "What changed this week?", "Look for risky code"];
  if (/doc|writ|changelog/i.test(b.role)) return ["Update the README", "Write release notes for this week", "What changed this week?"];
  return ["Review the open pull requests", "Fix the failing checks", "What changed this week?"];
}

/**
 * The conversation: the transcript in one readable column, sitting at the foot of the page like a
 * messenger's (older turns load as the reader scrolls up), and the composer under it. Empty, the
 * bot says hello there, in roll's words, with a few things to ask.
 */
export function Conversation({ bot: b, ctx, c, form, landing, onAccess }: { bot: BotRow; ctx: OwnerContext | null; c: ReturnType<typeof useChat>; form: "dock" | "page"; landing?: string; onAccess: () => void }) {
  const [fill, setFill] = useState<{ text: string; at: number } | null>(null);
  const box = useRef<HTMLDivElement>(null);
  const chat = c.chat;
  useOlderOnScroll(box, chat?.older != null, c.older, chat?.turns[0]?.id);
  const routines = useRoutines(b, !!chat?.turns.some((t) => t.origin === "schedule"));
  const goals = useGoalLinks(b, !!chat?.turns.some((t) => t.origin === "progress"));
  const landed = useLanding(box, landing, c);
  const off = b.estop || b.state !== "active" || !!ctx?.settings.estop;
  const going = c.going;
  const label = c.question ? `Reply to ${b.display_name}` : `Message ${b.display_name}`;
  const placeholder = off ? (b.estop || ctx?.settings.estop ? "Stopped" : "Paused") : (c.pause ?? (going && !c.question ? "Tell it something while it works" : label));
  // Beside a page, it's told which one; as its own page, there's none. Left out of this page's messages once dismissed.
  const page = useHere();
  const [unsaid, setUnsaid] = useState<string | null>(null);
  const here = form === "dock" && page && page.href !== unsaid ? page : null;
  const plan = chat && going ? planOf(chat) : [];
  const column = form === "page" ? "max-w-[960px] px-4 sm:px-6" : "px-4";
  const ctxChat: ChatContext | null = chat
    ? {
        owner: b.owner,
        handle: b.handle,
        avatar: b.avatar,
        chat,
        plan: { turn: activeTurn(chat.turns)?.id ?? null, items: plan },
        routine: (m) => routines.find((x) => x.message.trim() === m.trim())?.when ?? null,
        goalHref: goals.goal,
        issueHref: goals.issue,
        landed,
        question: c.question,
        onAnswered: c.answered,
        onChanged: () => void c.reload(),
      }
    : null;
  const empty = <Hello bot={b} off={off} manage={!!ctx?.options?.manage} onPick={(text) => setFill({ text, at: Date.now() })} />;
  // Markdown links are ordinary anchors. Keep this bot's access link in the current chat.
  const followAccess = (e: MouseEvent) => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || !(e.target instanceof Element)) return;
    const link = e.target.closest("a");
    if (link?.getAttribute("href") !== `${botAppHref(b.owner, b.handle)}?settings=access` || link.target) return;
    e.preventDefault();
    onAccess();
  };
  return (
    <>
      <div
        ref={box}
        role="region"
        aria-label={`Conversation with ${b.display_name}`}
        tabIndex={0}
        onClick={followAccess}
        className="min-h-0 flex-1 overflow-y-auto overscroll-contain focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-accent/60"
      >
        <div className={`mx-auto flex min-h-full w-full flex-col justify-end pt-6 pb-4 ${column}`}>
          {c.state.status === "loading" ? (
            <Rows n={3} />
          ) : c.state.status === "error" ? (
            <Failed what="the chat" error={c.state.error} onRetry={() => void c.reload()} />
          ) : (
            ctxChat && (
              <ChatTranscript
                ctx={ctxChat}
                fresh={chat!.fresh}
                empty={empty}
                start={
                  chat!.older != null ? (
                    <div className="pb-6">
                      {c.olderBusy && <Rows n={2} />}
                    </div>
                  ) : (
                    <p className="pb-6 text-center text-[11.5px] text-subtle">The start of your chat with {b.display_name}</p>
                  )
                }
              />
            )
          )}
        </div>
      </div>
      <div className={`mx-auto w-full shrink-0 pb-3 ${column} ${form === "page" ? "sm:pb-5" : ""}`}>
        <Composer
          running={going}
          question={c.question?.id}
          requests={chat?.requests}
          fill={fill}
          label={label}
          draft={b.id}
          placeholder={placeholder}
          disabled={off || !chat || !!c.pause}
          here={here}
          onForget={() => setUnsaid(page?.href ?? null)}
          onSend={(m) => c.send(m, null, here)}
          stopping={c.stopping}
          onStop={() => void c.stop().catch(() => null)}
        />
      </div>
    </>
  );
}

/**
 * An empty chat's first line: the bot saying hello in roll's words (not a recorded message), and a few
 * things to ask. One with a job and no routine yet asks when to do it, of whoever may make its
 * routines: they settle that here, with the bot.
 */
function Hello({ bot: b, off, manage, onPick }: { bot: BotRow; off: boolean; manage: boolean; onPick: (text: string) => void }) {
  const unset = useLoad(
    manage && !off ? async () => hasJob((await viewerBots.instructions(b.owner, b.handle))?.text ?? "") && (await viewerBots.schedules(b.owner, b.handle))?.length === 0 : null,
    [b.owner, b.handle],
  );
  const asks = unset.data ? whenItWorks(localZone()) : suggestions(b).map((q) => ({ label: q, text: q }));
  return (
    <div className="bot-arrive space-y-3">
      <div className="flex items-start gap-3">
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={36} asleep={off} look />
        <div className="min-w-0 pt-0.5">
          <p className="text-[14px] font-semibold tracking-[-0.02em]">Hi, I&apos;m {b.display_name}.</p>
          <p className="mt-0.5 text-[13px] leading-relaxed text-muted">{unset.data ? "When should I do my job on my own? You can also just message me when you need me." : b.role ? `${b.role.replace(/\.$/, "")}. Ask me anything.` : "Ask me anything."}</p>
        </div>
      </div>
      {/* Which ones is still being read: none yet, so none changes under a click. */}
      {!off && !(manage && unset.status === "loading") && (
        <div className="flex flex-wrap gap-1.5 pl-12">
          {asks.map((q) => (
            <button
              key={q.label}
              type="button"
              onClick={() => onPick(q.text)}
              className="rounded-full border border-line-2 px-3 py-1.5 text-[12.5px] text-muted transition-colors duration-150 hover:border-line-3 hover:bg-fg/[0.04] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
            >
              {q.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * Lands on a turn a link named (`#turn-btn_…`): once the chat is read it scrolls that turn into
 * the middle of the view (reading older pages, a few at most, until it's there) and gives it a
 * faint wash that fades. Returns the turn landed on.
 */
function useLanding(box: React.RefObject<HTMLDivElement | null>, turn: string | undefined, c: ReturnType<typeof useChat>): string | null {
  const [landed, setLanded] = useState<string | null>(null);
  const tries = useRef(0);
  const chat = c.chat;
  useEffect(() => {
    tries.current = 0;
    setLanded(null);
  }, [turn]);
  useEffect(() => {
    if (!turn || !chat || landed === turn) return;
    if (chat.turns.some((t) => t.id === turn)) return setLanded(turn);
    if (chat.older != null && tries.current < 5 && !c.olderBusy) {
      tries.current++;
      void c.older();
    }
  }, [turn, chat, landed, box, c]);
  useEffect(() => {
    if (!landed) return;
    // After the lines are drawn (and the chat's own scroll to its end, which stops following now).
    const t = window.setTimeout(() => box.current?.querySelector(`[data-turn="${CSS.escape(landed)}"]`)?.scrollIntoView({ block: "center" }), 120);
    return () => window.clearTimeout(t);
  }, [landed, box]);
  return landed;
}

/**
 * Where a manager's goals and their issues are, for roll's lines about them: its sessions on issues
 * (a goal is one), by number. Read once when the chat has such a line.
 */
function useGoalLinks(b: BotRow, needed: boolean) {
  const [list, setList] = useState<SessionSummary[]>([]);
  useEffect(() => {
    if (!needed) return;
    let on = true;
    void viewerBots
      .botSessions(b.owner, b.handle)
      .then((xs) => on && setList((xs ?? []).filter((s) => s.subject.kind === "work" && s.subject.number != null)))
      .catch(() => null);
    return () => {
      on = false;
    };
  }, [needed, b.owner, b.handle]);
  const of = (n: number | null) => (n == null ? undefined : list.find((s) => s.subject.number === n));
  return {
    goal: (n: number) => {
      const s = of(n);
      return s?.subject.id ? `${botAppHref(b.owner, b.handle)}/goals/${encodeURIComponent(s.subject.id)}` : null;
    },
    // An issue of a goal is in the goal's repo.
    issue: (n: number, goal: number | null) => {
      const repo = of(goal)?.subject.repo ?? list[0]?.subject.repo;
      return repo ? `/${repo}/work/${n}` : null;
    },
  };
}

/** Its routines, read once when the chat has one of their turns, as "Every weekday at 9:00" by what they ask. */
function useRoutines(b: BotRow, needed: boolean): { message: string; when: string }[] {
  const [list, setList] = useState<{ message: string; when: string }[]>([]);
  useEffect(() => {
    if (!needed) return;
    let on = true;
    void viewerBots
      .schedules(b.owner, b.handle)
      .then((xs) => on && setList((xs ?? []).map((x) => ({ message: x.message, when: routineWhen(x, Math.floor(Date.now() / 1000)) }))))
      .catch(() => null);
    return () => {
      on = false;
    };
  }, [needed, b.owner, b.handle]);
  return list;
}

/**
 * A manager's open goal in a few words for its header ("Goal #18 · 0 of 1 done · 1 quiet"), from
 * the goal's own digest: its newest open session on an issue that's a goal. Null for any other bot.
 */
function useGoalLine(b: BotRow): string | null {
  const work = useOpenWork(b);
  const open = b.can_lead && work.status === "ready" ? (work.data ?? []).find((s) => s.open && s.subject.kind === "work" && s.subject.id) : undefined;
  const id = open?.subject.id ?? null;
  const goal = useLoad(id ? () => viewerBots.goal(id) : null, [id], 60_000);
  if (!open || goal.status !== "ready" || !goal.data) return null;
  const g = goal.data;
  return g.digest ? `Goal #${g.work.number} · ${g.digest.replace(/\.$/, "")}` : `Goal #${g.work.number} · ${g.state === "planning" ? "planning" : g.work.title}`;
}

/** Its open work on issues and pull requests, read again when its sessions move. */
function useOpenWork(b: BotRow) {
  const team = useTeam();
  const moved = (team.sessions[b.id] ?? [])
    .filter((s) => s.subject.kind !== "chat")
    .map((s) => `${s.id}:${s.display}`)
    .join();
  return useLoad(() => viewerBots.botSessions(b.owner, b.handle, true), [b.owner, b.handle, moved, b.busy], 60_000);
}

const shortSubject = (s: SessionSummary) => (s.subject.number == null ? subjectLine(s.subject) : s.subject.kind === "change" ? `PR #${s.subject.number}` : `#${s.subject.number}`);

/** One quiet line under the header while it has work open: "Working on #12 · PR #40", each its session's screen. */
function WorkLine({ bot: b }: { bot: BotRow }) {
  const work = useOpenWork(b);
  const open = (work.status === "ready" ? (work.data ?? []) : []).filter((s) => s.open && s.subject.kind !== "chat");
  if (!open.length) return null;
  const shown = open.slice(0, 3);
  const asks = open.some((s) => s.display === "needs_you");
  return (
    <div className="fade-in flex h-8 shrink-0 items-center gap-1.5 overflow-hidden border-b border-line px-4 text-[12px] text-subtle">
      <span className={`shrink-0 ${asks ? "text-accent" : ""}`}>{asks ? "Asks you on" : "Working on"}</span>
      {shown.map((s, i) => (
        <span key={s.id} className="flex min-w-0 shrink items-center gap-1.5">
          {i > 0 && <span aria-hidden>·</span>}
          <Link href={sessionHref(b.owner, b.handle, s.id)} title={subjectLine(s.subject)} className="truncate font-mono text-[11.5px] text-muted transition-colors hover:text-fg">
            {shortSubject(s)}
          </Link>
        </span>
      ))}
      {open.length > shown.length && <span className="shrink-0">+{open.length - shown.length}</span>}
    </div>
  );
}

/** Its work on issues and pull requests, newest first: each opens its session's screen. */
function WorkList({ bot: b, visible }: { bot: BotRow; visible: boolean }) {
  const list = useLoad(visible ? () => viewerBots.botSessions(b.owner, b.handle) : null, [b.owner, b.handle]);
  const now = useNow(visible, Math.floor(Date.now() / 1000));
  // Pages past the first 50, asked for with Older; `end` once a page brings nothing new.
  const [older, setOlder] = useState<{ rows: SessionSummary[]; end: boolean; busy: boolean; error: string | null }>({ rows: [], end: false, busy: false, error: null });
  useEffect(() => setOlder({ rows: [], end: false, busy: false, error: null }), [b.owner, b.handle, visible]);
  if (list.status === "loading") return <Rows n={4} className="pt-3" />;
  if (list.status === "error") return <Failed what="its work" error={list.error} onRetry={() => void list.reload()} />;
  const first = list.status === "ready" ? (list.data ?? []) : [];
  const seen = new Set(first.map((s) => s.id));
  const all = [...first, ...older.rows.filter((s) => !seen.has(s.id))];
  const rows = all.filter((s) => s.subject.kind !== "chat");
  const more = first.length >= 50 && !older.end;
  const loadOlder = async () => {
    const last = all.at(-1);
    if (!last) return;
    setOlder((o) => ({ ...o, busy: true, error: null }));
    try {
      const page = (await viewerBots.botSessions(b.owner, b.handle, false, last.updated_at)) ?? [];
      setOlder((o) => ({ rows: [...o.rows, ...page], end: page.length === 0, busy: false, error: null }));
    } catch (e) {
      setOlder((o) => ({ ...o, busy: false, error: e instanceof Error ? e.message : String(e) }));
    }
  };
  if (!rows.length) return <p className="py-10 text-center text-[13px] text-muted">No work on issues or pull requests yet. Mention @{b.handle} on one, or hand it an issue.</p>;
  return (
    <>
    <ul className="space-y-px py-3">
      {rows.map((s) => {
        const line = sessionLine(s, now);
        return (
          <li key={s.id}>
            <Link href={sessionHref(b.owner, b.handle, s.id)} className="flex items-center gap-3 rounded-lg px-2.5 py-2 transition-colors duration-150 outline-none hover:bg-fg/[0.04] focus-visible:ring-2 focus-visible:ring-accent/60">
              <StateGlyph state={s.display} word={false} />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13px]">{subjectLine(s.subject)}</span>
                {line && <span className="block truncate text-[11.5px] text-subtle">{line}</span>}
              </span>
              <span className="shrink-0 font-mono text-[11px] text-subtle tabular-nums">{ago(s.updated_at, now)}</span>
            </Link>
          </li>
        );
      })}
    </ul>
    {more && (
      <div className="flex items-center gap-3 pb-3">
        <button type="button" disabled={older.busy} onClick={() => void loadOlder()} className="h-7 rounded-md border border-line-2 px-2.5 text-[12.5px] text-muted transition-colors hover:bg-fg/[0.04] hover:text-fg disabled:opacity-40">
          {older.busy ? "Loading…" : "Older"}
        </button>
        {older.error && <span className="text-[12px] text-danger">{older.error}</span>}
      </div>
    )}
    </>
  );
}
