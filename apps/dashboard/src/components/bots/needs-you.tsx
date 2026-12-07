import { ArrowUp, ArrowUpRight, Check } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { AnimatedHeight } from "@/components/agents/animated-height";
import { AppShell } from "@/components/app-shell";
import { Markdown } from "@/components/code/markdown";
import { Link } from "@/components/link";
import { ApiError } from "@/lib/code-call";
import { subjectHref, subjectTitle, viewerBots, type InboxItem, type RequestKind } from "@/lib/bots-api";
import { sessionHref } from "@/lib/bots-palette";
import { dropInboxItem, refreshInbox, restoreInboxItem, useInbox } from "@/lib/bots-inbox";
import { useBotStream } from "@/lib/bots-live";
import { useOrgs } from "@/lib/org-scope";
import { duration, wordsAnswer, wordsPlaceholder } from "@/lib/bot-state";
import { ago, formatDateTime } from "@/lib/time";
import { errorText, Failed, FirstRun, ghost, H1, LEAD, NoBotsHere, Rows, sheet, Tag, usd, useLoad, useWho } from "./app-ui";
import { StateGlyph } from "./state-glyph";
import { BotAvatar } from "./bot-avatar";
import { botAppHref } from "./bots-list";
import { useNow } from "./clock";
import { Busy } from "./session-parts";

const KIND: Record<RequestKind, string> = {
  question: "Question",
  plan: "Plan to approve",
  approve_run: "Run outside code",
  access: "Access",
  credential: "Whose plan",
  review_ready: "Ready for review",
  blocked: "Blocked",
};

/** What happens at the deadline (`on_deadline`: `expire`, or an option's id, with or without `default:`). */
const deadlineWord = (r: InboxItem["request"]) => {
  const d = r.on_deadline ?? "expire";
  const o = d === "expire" ? undefined : r.options.find((x) => x.id === d.replace(/^default:/, ""));
  if (o) return `, it goes with “${o.label}”.`;
  return ", it stops waiting and the bot goes on without an answer.";
};

/** An answer that didn't go, in words: someone was first, it ran out, or it isn't this person's to answer. */
function answerError(e: unknown): string {
  if (e instanceof ApiError) {
    if (e.status === 409) return "Someone answered it already.";
    if (e.status === 410) return "It expired before it was answered.";
    if (e.status === 404) return "It isn't yours to answer any more.";
  }
  return errorText(e);
}

/** How long an answered card stays to say what was sent, before it folds away. */
const SAID_MS = 1400;

/**
 * Needs you (`/app/bots/inbox`, docs/code/bots.md §10.2.7): every question, plan and approval bots
 * have waiting on the viewer, across every owner, oldest first. Each is answered where it is: one
 * press on a choice (or its number key), or a line in their own words. An answered card says what
 * it sent, then folds away; one whose answer failed stays, saying why.
 */
export function NeedsYou() {
  const who = useWho();
  const inbox = useInbox(who.status === "in");
  // Requests move on their bots' owners' streams: every owner this viewer answers for (theirs and
  // their orgs'), followed while the page is open; the store stops polling while all are live.
  const { orgs } = useOrgs();
  useBotStream(who.status === "in" ? [who.handle ?? "", ...orgs.map((o) => o.name)] : [], () => {}, true);
  const now = useNow(true, Math.floor(Date.now() / 1000));
  // Answered cards, kept a moment after the store drops them so they can say so and fold.
  const [leaving, setLeaving] = useState<Map<string, { item: InboxItem; said: string; folding: boolean }>>(new Map());
  const timers = useRef(new Set<number>());
  useEffect(() => () => timers.current.forEach((t) => window.clearTimeout(t)), []);

  const answered = useCallback((item: InboxItem, said: string) => {
    dropInboxItem(item.request.id);
    setLeaving((m) => new Map(m).set(item.request.id, { item, said, folding: false }));
    const t = window.setTimeout(() => {
      timers.current.delete(t);
      setLeaving((m) => {
        const x = m.get(item.request.id);
        return x ? new Map(m).set(item.request.id, { ...x, folding: true }) : m;
      });
    }, SAID_MS);
    timers.current.add(t);
    void refreshInbox();
  }, []);
  const gone = (id: string) => setLeaving((m) => (m.has(id) ? (m.delete(id), new Map(m)) : m));

  const rows = useMemo(() => {
    const open = inbox.items.filter((i) => !leaving.has(i.request.id)).map((item) => ({ item, said: null as string | null, folding: false }));
    return [...open, ...[...leaving.values()]].sort((a, b) => a.item.request.created_at - b.item.request.created_at);
  }, [inbox.items, leaving]);
  const waiting = inbox.items.length;

  const crumb = (
    <span className="flex min-w-0 items-center gap-1.5">
      <Link href="/app/bots" className="text-muted hover:text-fg">
        Bots
      </Link>
      <span className="text-line-3">/</span>
      <span className="truncate">Needs you</span>
    </span>
  );
  return (
    <AppShell crumb={crumb}>
      <div className="mx-auto max-w-3xl space-y-6">
        <header>
          <h1 className={`${H1} flex items-baseline gap-2.5`}>
            Needs you
            {waiting > 0 && <span className="font-mono text-[15px] font-normal tracking-normal text-accent tabular-nums">{waiting}</span>}
          </h1>
          <p className={`${LEAD} mt-1.5 max-w-[60ch]`}>Questions and approvals bots are waiting on, oldest first. Answer here and the bot goes on at once.</p>
        </header>
        {who.status === "out" ? (
          <div className={`${sheet} px-6 py-8 text-center text-[13px] text-muted`}>Sign in to see what bots are waiting on.</div>
        ) : who.status === "loading" || inbox.status === "idle" || (inbox.status === "loading" && !rows.length) ? (
          <Rows n={3} />
        ) : inbox.status === "absent" ? (
          <NoBotsHere />
        ) : inbox.status === "error" && !rows.length ? (
          <Failed what="what's waiting on you" error={inbox.error ?? ""} onRetry={() => void refreshInbox()} />
        ) : !rows.length ? (
          <FirstRun
            face={{ owner: "inbox", handle: "inbox", avatar: { kind: "generated", seed: "needs-you" } }}
            size={64}
            title="Nothing waits on you"
            action={
              <Link href="/app/bots" className={ghost}>
                See your bots
              </Link>
            }
          >
            When a bot asks you something or needs an approval, it shows here and as a count on Bots in the sidebar.
          </FirstRun>
        ) : (
          <ol className="space-y-3" aria-label="Waiting on you, oldest first">
            {rows.map((r) => (
              <li key={r.item.request.id}>
                <AnimatedHeight closed={r.folding} onClosed={() => gone(r.item.request.id)}>
                  <div className="pb-0.5">{r.said !== null ? <Said item={r.item} said={r.said} /> : <InboxCard item={r.item} now={now} onAnswered={answered} />}</div>
                </AnimatedHeight>
              </li>
            ))}
          </ol>
        )}
        {who.status === "in" && inbox.status !== "absent" && <Today now={now} />}
      </div>
    </AppShell>
  );
}

/**
 * The viewer's day (`GET /v1/code/bots/digest`, UTC): each running goal they can read (done of
 * all, what's blocked, who it needs, spend) and the bots' sessions that moved today. Nothing when
 * there's nothing to say. (roll sends no digest message: this is where it's read.)
 */
function Today({ now }: { now: number }) {
  const d = useLoad(() => viewerBots.digest(), []);
  if (d.status !== "ready") return null;
  const { goals, sessions } = d.data;
  if (!goals.length && !sessions.length) return null;
  const shown = sessions.slice(0, 8);
  return (
    <section aria-label="Today" className="space-y-2.5 pt-4">
      <h2 className="px-1 text-[12px] font-medium text-subtle">Today</h2>
      <div className={`${sheet} divide-y divide-line overflow-hidden`}>
        {goals.map((g) => (
          <Link key={g.work.id} href={`/${g.work.repo}/work/${g.work.number}`} className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5 px-4 py-3 text-[13px] transition-colors duration-150 hover:bg-fg/[0.025]">
            <span className="min-w-0 flex-1 truncate">
              <span className="text-subtle">Goal </span>
              {g.work.title}
            </span>
            <span className="shrink-0 text-[12px] text-muted tabular-nums">
              {g.done} of {g.total} done
              {g.blocked.length > 0 && ` · ${g.blocked.length} waiting`}
              {g.needs.length > 0 && ` · needs ${g.needs.map((n) => `@${n.user}`).join(", ")}`}
              {g.usd > 0 && ` · ${usd(g.usd)}`}
            </span>
          </Link>
        ))}
        {shown.map((x) => (
          <Link key={x.id} href={sessionHref(x.owner, x.handle, x.id)} className="flex min-w-0 items-center gap-2.5 px-4 py-2.5 text-[13px] transition-colors duration-150 hover:bg-fg/[0.025]">
            <StateGlyph state={x.display} word={false} />
            <span className="shrink-0 font-medium">@{x.handle}</span>
            <span className="min-w-0 flex-1 truncate text-muted">{subjectTitle(x.subject)}</span>
            <span className="shrink-0 text-[12px] text-subtle tabular-nums">{ago(x.updated_at, now)}</span>
          </Link>
        ))}
        {sessions.length > shown.length && <p className="px-4 py-2 text-[12px] text-subtle">and {sessions.length - shown.length} more sessions</p>}
      </div>
    </section>
  );
}

function Said({ item, said }: { item: InboxItem; said: string }) {
  return (
    <div role="status" className={`${sheet} flex items-center gap-3 px-4 py-3 text-[13px]`}>
      <span className="grid size-5 place-items-center rounded-full border border-line-2 text-ok">
        <Check className="size-3.5" />
      </span>
      <span className="min-w-0 truncate">
        <span className="text-muted">Sent to @{item.bot.handle}:</span> {said}
      </span>
    </div>
  );
}

/** One request, answered in place: a choice (or its number key), or words. */
export function InboxCard({ item, now, onAnswered }: { item: InboxItem; now: number; onAnswered: (item: InboxItem, said: string) => void }) {
  const r = item.request;
  const [text, setText] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const subject = subjectHref(item.subject);
  const session = `${botAppHref(item.owner, item.bot.handle)}/sessions/${encodeURIComponent(r.session)}`;
  const answer = async (option: string | null, said: string) => {
    if (busy) return;
    const words = text.trim() || null;
    setBusy(option ?? "text");
    setError(null);
    try {
      await viewerBots.answer(item.owner, r.id, option ? { option, text: words } : { text: words });
      onAnswered(item, words && option ? `${said}: “${words}”` : said);
    } catch (e) {
      restoreInboxItem(item);
      setError(answerError(e));
      setBusy(null);
    }
  };
  const onKey = (e: KeyboardEvent<HTMLElement>) => {
    if (e.target instanceof HTMLInputElement || e.metaKey || e.ctrlKey || e.altKey) return;
    const n = Number(e.key);
    const o = Number.isInteger(n) && n >= 1 ? r.options[n - 1] : undefined;
    if (!o) return;
    e.preventDefault();
    void answer(o.id, o.label);
  };
  const subjectWord = item.subject.kind === "change" ? "Pull request" : item.subject.kind === "work" ? "Issue" : item.subject.kind === "chat" ? "A chat" : "A test chat";
  return (
    <article
      tabIndex={0}
      onKeyDown={onKey}
      aria-label={`@${item.bot.handle}: ${r.title}`}
      className={`${sheet} group/card bot-arrive overflow-hidden outline-none focus-visible:ring-2 focus-visible:ring-accent/50`}
    >
      <header className="flex items-center gap-2.5 border-b border-line px-4 py-2.5">
        <BotAvatar owner={item.owner} handle={item.bot.handle} avatar={item.bot.avatar} size={22} state="needs_you" />
        <span className="min-w-0 flex-1 truncate text-[12.5px]">
          <span className="font-medium">{item.bot.display_name}</span> <span className="text-subtle">@{item.bot.handle}</span>
          <span className="text-line-3"> · </span>
          {subject ? (
            <Link href={subject} className="text-muted hover:text-fg">
              {subjectWord}{" "}
              <span className="font-mono text-[11.5px]">
                {item.subject.repo}#{item.subject.number}
              </span>
            </Link>
          ) : (
            <span className="text-muted">{subjectWord}</span>
          )}
        </span>
        <Tag>{KIND[r.kind]}</Tag>
        <time dateTime={new Date(r.created_at * 1000).toISOString()} title={formatDateTime(r.created_at)} className="hidden shrink-0 text-[11.5px] text-subtle tabular-nums sm:inline">
          {ago(r.created_at, now)}
        </time>
      </header>
      <div className="px-4 pt-3.5 pb-4">
        <p className="text-[14px] leading-snug font-medium text-pretty">{r.title}</p>
        {r.body && <Markdown source={r.body} className="mt-1 text-[13px] text-muted" />}
        {item.subject.title && subject && <p className="mt-2 truncate text-[12px] text-subtle">On “{item.subject.title}”</p>}
        {r.deadline && (
          <p className="mt-2 text-[12px] text-subtle">
            {r.deadline > now ? `If no one answers in ${duration(r.deadline - now)}` : "Its deadline has passed"}
            {deadlineWord(r)}
          </p>
        )}
        <div className="mt-3.5 flex flex-wrap items-center gap-2">
          {r.options.map((o, i) => (
            <button
              key={o.id}
              type="button"
              disabled={busy !== null}
              onClick={() => void answer(o.id, o.label)}
              className={`inline-flex h-8 items-center gap-2 rounded-lg px-3 text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 ${
                o.primary ? "bg-fg text-bg hover:opacity-90" : "border border-line text-fg/85 hover:border-line-2 hover:text-fg"
              }`}
            >
              {busy === o.id ? <Busy on>{o.label}…</Busy> : o.label}
              {r.options.length > 1 && i < 9 && (
                <kbd aria-hidden className={`hidden font-mono text-[10.5px] font-normal opacity-0 transition-opacity duration-150 group-focus-within/card:opacity-60 sm:inline ${o.primary ? "text-bg" : "text-subtle"}`}>
                  {i + 1}
                </kbd>
              )}
            </button>
          ))}
          {item.subject.kind === "work" && r.kind === "plan" && (
            <Link href={`${botAppHref(item.owner, item.bot.handle)}/goals/${encodeURIComponent(item.subject.id)}`} className="inline-flex h-8 items-center gap-1 rounded-lg px-2 text-[12.5px] text-muted hover:text-fg">
              Read the plan
              <ArrowUpRight className="size-3.5" />
            </Link>
          )}
          <Link href={session} className="ml-auto inline-flex h-8 items-center gap-1 rounded-lg px-2 text-[12.5px] text-muted hover:text-fg">
            Session
            <ArrowUpRight className="size-3.5" />
          </Link>
        </div>
        <form
          className="mt-3 flex items-center gap-1.5 rounded-lg border border-line bg-bg/40 pr-1 pl-2.5 transition-colors focus-within:border-line-2"
          onSubmit={(e) => {
            e.preventDefault();
            const words = text.trim();
            if (words && wordsAnswer(r)) void answer(null, `“${words}”`);
          }}
        >
          <input
            value={text}
            onChange={(e) => setText(e.target.value)}
            aria-label={`Answer @${item.bot.handle} in words`}
            placeholder={wordsPlaceholder(r, item.bot.handle)}
            className="h-8 min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-subtle"
          />
          <button type="submit" disabled={!text.trim() || busy !== null || !wordsAnswer(r)} aria-label="Send" className="grid size-6 max-sm:size-9 place-items-center rounded-md bg-fg text-bg transition disabled:opacity-30 outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
            {busy === "text" ? <span className="size-1.5 animate-pulse rounded-full bg-bg motion-reduce:animate-none" /> : <ArrowUp className="size-3.5" />}
          </button>
        </form>
        {error && (
          <p role="alert" className="mt-2 text-[12px] text-danger">
            {error}
          </p>
        )}
      </div>
    </article>
  );
}
