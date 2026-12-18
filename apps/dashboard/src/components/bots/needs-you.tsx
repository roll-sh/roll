import { ArrowUpRight, Check } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AnimatedHeight } from "@/components/agents/animated-height";
import { AppShell } from "@/components/app-shell";
import { Link } from "@/components/link";
import { subjectHref, subjectTitle, viewerBots, type InboxItem, type RequestKind } from "@/lib/bots-api";
import { goalHref } from "@/lib/bot-goal";
import { botAppHref, sessionHref } from "@/lib/bots-panel";
import { dropInboxItem, refreshInbox, restoreInboxItem, useInbox } from "@/lib/bots-inbox";
import { useBotStream } from "@/lib/bots-live";
import { useOrgs } from "@/lib/org-scope";
import { duration, sessionLine } from "@/lib/bot-state";
import { ago, formatDateTime } from "@/lib/time";
import { Failed, FirstRun, H1, LEAD, NoBotsHere, Rows, sheet, Tag, usd, useLoad, useWho } from "./app-ui";
import { StateGlyph } from "./state-glyph";
import { BotAvatar } from "./bot-avatar";
import { BotsCrumb, ShrinkButton } from "./expanded";
import { useNow } from "./clock";
import { DenialNote, RequestChoices, RequestWords, RequestWordsBox, useAnswer } from "./request-answer";
import { ProfileSecretForm } from "./space-cards";
import { ConnectGithubButton, RepoPicker } from "./github-cards";

const KIND: Record<RequestKind, string> = {
  question: "Question",
  approval: "Approval",
  plan: "Plan to approve",
  approve_run: "Run outside code",
  access: "Access",
  credential: "Whose plan",
  review_ready: "Ready for review",
  blocked: "Blocked",
  github: "GitHub",
};

/** What happens at the deadline (`on_deadline`: `expire`, or an option's id, with or without `default:`). */
const deadlineWord = (r: InboxItem["request"]) => {
  const d = r.on_deadline ?? "expire";
  const o = d === "expire" ? undefined : r.options.find((x) => x.id === d.replace(/^default:/, ""));
  if (o) return `, it goes with “${o.label}”.`;
  return ", it stops waiting and the bot goes on without an answer.";
};

/** How long an answered card stays to say what was sent, before it folds away. */
const SAID_MS = 1400;

/**
 * Needs you (the top of the sidebar's Bots and the teammate panel; expanded, `/dashboard/bots/inbox`;
 * docs/code/bots.md §10.2): every question, plan and approval bots
 * have waiting on the viewer, across every owner, oldest first. Each is answered where it is: one
 * press on a choice (or its number key), or a line in their own words. An answered card says what
 * it sent, then folds away; one whose answer failed stays, saying why.
 */
export function NeedsYou() {
  const who = useWho();
  const inbox = useInbox(who.status === "in");
  const now = useNow(true, Math.floor(Date.now() / 1000));
  const waiting = inbox.items.length;
  return (
    <AppShell crumb={<BotsCrumb parts={["Needs you"]} />} actions={<ShrinkButton view={{ kind: "inbox" }} />}>
      <div className="mx-auto max-w-3xl space-y-6">
        <header>
          <h1 className={`${H1} flex items-baseline gap-2.5`}>
            Needs you
            {waiting > 0 && <span className="font-mono text-[15px] font-normal tracking-normal text-accent tabular-nums">{waiting}</span>}
          </h1>
          <p className={`${LEAD} mt-1.5 max-w-[60ch]`}>Questions and approvals bots are waiting on, oldest first. Answer here and the bot goes on at once.</p>
        </header>
        <NeedsYouList />
        {who.status === "in" && inbox.status !== "absent" && <Today now={now} />}
      </div>
    </AppShell>
  );
}

/**
 * The requests themselves, oldest first, each answered in place; an answered one says what was
 * sent, then folds away. The page's list and the teammate panel's (`dense`: a narrower column).
 */
export function NeedsYouList({ dense = false }: { dense?: boolean }) {
  const who = useWho();
  const inbox = useInbox(who.status === "in");
  // Requests move on their bots' owners' streams: every owner this viewer answers for (theirs and
  // their orgs'), followed while it's shown; the store stops polling while all are live.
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

  if (who.status === "out") return <div className={`${sheet} px-6 py-8 text-center text-[13px] text-muted`}>Sign in to see what bots are waiting on.</div>;
  if (who.status === "loading" || inbox.status === "idle" || (inbox.status === "loading" && !rows.length)) return <Rows n={3} />;
  if (inbox.status === "absent") return <NoBotsHere />;
  if (inbox.status === "error" && !rows.length) return <Failed what="what's waiting on you" error={inbox.error ?? ""} onRetry={() => void refreshInbox()} />;
  if (!rows.length)
    return (
      <FirstRun face={{ owner: "inbox", handle: "inbox", avatar: { kind: "generated", seed: "needs-you" } }} size={dense ? 52 : 64} title="Nothing waits on you">
        When a bot asks you something or needs an approval, it shows here and as a count on Bots in the sidebar.
      </FirstRun>
    );
  return (
    <ol className={dense ? "space-y-2.5" : "space-y-3"} aria-label="Waiting on you, oldest first">
      {rows.map((r) => (
        <li key={r.item.request.id}>
          <AnimatedHeight closed={r.folding} onClosed={() => gone(r.item.request.id)}>
            <div className="pb-0.5">{r.said !== null ? <Said item={r.item} said={r.said} /> : <InboxCard item={r.item} now={now} onAnswered={answered} />}</div>
          </AnimatedHeight>
        </li>
      ))}
    </ol>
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
          <Link key={x.id} href={x.subject.kind === "chat" ? botAppHref(x.owner, x.handle) : sessionHref(x.owner, x.handle, x.id)} className="flex min-w-0 items-center gap-2.5 px-4 py-2.5 text-[13px] transition-colors duration-150 hover:bg-fg/[0.025]">
            <StateGlyph state={x.display} word={false} />
            <span className="shrink-0 font-medium">@{x.handle}</span>
            <span className="min-w-0 flex-1 truncate text-muted" title={sessionLine(x, now) ?? undefined}>
              {subjectTitle(x.subject)}
              {sessionLine(x, now) && <span className="text-subtle"> · {sessionLine(x, now)}</span>}
            </span>
            <span className="shrink-0 text-[12px] text-subtle tabular-nums">{ago(x.updated_at, now)}</span>
          </Link>
        ))}
        {sessions.length > shown.length && <p className="px-4 py-2 text-[12px] text-subtle">and {sessions.length - shown.length} more sessions</p>}
      </div>
    </section>
  );
}

function Said({ item, said }: { item: InboxItem; said: string }) {
  if (item.request.sandbox)
    return (
      <div role="status" className={`${sheet} px-4 py-3 text-[13px] wrap-anywhere`}>
        <p className="font-medium">{item.request.title.replace(/\?$/, "")}</p>
        <p className="text-muted">{said}</p>
      </div>
    );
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
/** `here`: shown on its own session's page, so it doesn't name or link the session. */
export function InboxCard({ item, now, onAnswered, here = false }: { item: InboxItem; now: number; onAnswered: (item: InboxItem, said: string) => void; here?: boolean }) {
  const r = item.request;
  const x = useAnswer(r, item.owner, (said) => onAnswered(item, said), () => restoreInboxItem(item));
  const subject = subjectHref(item.subject);
  // A chat's request opens the chat (the panel inside the dashboard); work's, its session's screen.
  const session = item.subject.kind === "chat" ? botAppHref(item.owner, item.bot.handle) : sessionHref(item.owner, item.bot.handle, r.session);
  const subjectWord = item.subject.kind === "change" ? "Pull request" : item.subject.kind === "work" ? "Issue" : "Your chat";
  return (
    <article
      tabIndex={0}
      onKeyDown={x.onKey}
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
        <Tag>{KIND[r.kind] ?? "Request"}</Tag>
        <time dateTime={new Date(r.created_at * 1000).toISOString()} title={formatDateTime(r.created_at)} className="hidden shrink-0 text-[11.5px] text-subtle tabular-nums sm:inline">
          {ago(r.created_at, now)}
        </time>
      </header>
      <div className="px-4 pt-3.5 pb-4">
        <RequestWords request={r} handle={item.bot.handle} owner={item.owner} />
        {r.profile_secret && <ProfileSecretForm request={{ ...r, profile_secret: r.profile_secret }} owner={item.owner} onSaved={() => onAnswered(item, "Saved to your own secrets")} />}
        {!here && item.subject.title && subject && <p className="mt-2 truncate text-[12px] text-subtle">On “{item.subject.title}”</p>}
        {r.deadline && (
          <p className="mt-2 text-[12px] text-subtle">
            {r.deadline > now ? `If no one answers in ${duration(r.deadline - now)}` : "Its deadline has passed"}
            {deadlineWord(r)}
          </p>
        )}
        <div className="mt-3.5">
          <RequestChoices
            answering={x}
            keys
            after={
              <>
                {item.subject.kind === "work" && r.kind === "plan" && item.subject.id && (
                  <Link href={goalHref(item.owner, item.bot.handle, item.subject.id)} className="inline-flex h-8 items-center gap-1 rounded-lg px-2 text-[12.5px] text-muted hover:text-fg">
                    Read the plan
                    <ArrowUpRight className="size-3.5" />
                  </Link>
                )}
                {r.github && !r.place && (r.github.action === "pick" ? <RepoPicker request={{ ...r, github: r.github }} owner={item.owner} onPicked={() => onAnswered(item, "Picked a repository")} /> : (r.github.action === "connect" || r.github.action === "install") && <ConnectGithubButton request={{ ...r, github: r.github }} />)}
                {!here && (
                  <Link href={session} className="ml-auto inline-flex h-8 items-center gap-1 rounded-lg px-2 text-[12.5px] text-muted hover:text-fg max-sm:min-h-9">
                    {item.subject.kind === "chat" ? "Chat" : "Session"}
                    <ArrowUpRight className="size-3.5" />
                  </Link>
                )}
              </>
            }
          />
          <DenialNote request={r} />
        </div>
        <RequestWordsBox answering={x} handle={item.bot.handle} className="mt-3" />
      </div>
    </article>
  );
}
