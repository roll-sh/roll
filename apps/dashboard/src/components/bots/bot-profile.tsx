import { AtSign, CalendarDays, Check, Copy, Cpu, Eye, GitPullRequest, MessageSquare, UserRound, UsersRound, Waypoints } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Tips } from "@/components/hover";
import { Link } from "@/components/link";
import { Contributions } from "@/components/owner/profile-calendar";
import { Portrait } from "@/components/repo/avatar";
import { PAGE } from "@/components/repo/public-header";
import { useDismiss } from "@/components/menu-keys";
import { mentionOf, subjectHref, subjectTitle, type PublicActivity, type PublicBot } from "@/lib/bots-api";
import type { BotPage } from "@/lib/bots-read";
import { copyPlain } from "@/lib/clipboard";
import { activityDays, activityStats, STATES } from "@/lib/bot-state";
import type { Layer } from "@/lib/profile";
import { ago } from "@/lib/time";
import { LiveBotAvatar } from "./live-avatar";
import { modelText } from "./bot-card";
import { BotChip } from "./bot-chip";
import { RollingNumber } from "./clock";
import { StateGlyph } from "./state-glyph";

export type BotTab = "activity" | "about";

const H2 = "text-[14.5px] font-semibold tracking-[-0.02em]";
const since = (ts: number) => new Date(ts * 1000).toLocaleDateString("en-US", { month: "short", year: "numeric", timeZone: "UTC" });

/**
 * A bot's profile (`/{owner}/@{handle}`, docs/code/bots.md §10.2.2), laid out as a person's is: on
 * the left who it is (its hexagon, name, handle, role, what it's doing now, who made it and what
 * it runs), how to ask it, and when it was made; on the right its Activity (the numbers of the
 * last 30 days, the year's calendar coloured by kind as a person's is, and its sessions newest
 * first; picking a day narrows the list to it) or About.
 */
export function BotProfile({ page, tab }: { page: BotPage; tab: BotTab }) {
  const { bot: b, org, activity, now } = page;
  return (
    <Tips>
      <main className={`${PAGE} py-8 lg:py-10`}>
        <div className="grid gap-x-14 gap-y-10 lg:grid-cols-[18rem_minmax(0,1fr)]">
          <Card bot={b} org={org} />
          <div className="min-w-0 max-w-[1080px]">{tab === "about" ? <About bot={b} org={org} /> : <Activity bot={b} activity={activity} now={now} />}</div>
        </div>
      </main>
    </Tips>
  );
}

// ── who it is ──

function Card({ bot: b, org }: { bot: PublicBot; org: boolean }) {
  const meta = STATES[b.display];
  return (
    <div className="min-w-0">
      <div className="flex items-center gap-5 lg:block">
        <LiveBotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={256} state={b.display} className="size-24 lg:size-64" />
        <div className="min-w-0 lg:mt-[22px]">
          <h1 className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1 text-[24px] leading-[1.1] font-semibold tracking-[-0.045em] text-balance lg:text-[27px]">
            {b.display_name}
            <BotChip className="translate-y-px" />
          </h1>
          <p className="mt-1.5 font-mono text-[13px] text-muted">
            @{b.owner}/{b.handle}
          </p>
        </div>
      </div>
      {b.role && <p className="mt-3.5 text-[14.5px] leading-normal text-pretty text-fg/80">{b.role}</p>}
      <p className="mt-3.5 flex items-center gap-2 text-[13px]" aria-live="polite">
        <StateGlyph state={b.display} label={meta.busy ? `${meta.label} now` : b.display === "done" ? "Free" : meta.label} />
      </p>
      <div className="mt-[18px]">
        <AskButton bot={b} />
      </div>
      <ul className="mt-5 grid gap-[9px] text-[13px] text-fg/80">
        <Fact icon={UserRound}>
          Made by{" "}
          <Link href={`/${encodeURIComponent(b.made_by)}`} className="inline-flex items-center gap-1.5 align-middle font-medium text-fg hover:underline">
            <Portrait name={b.made_by} size={16} />
            {b.made_by}
          </Link>
        </Fact>
        {b.personal ? (
          <Fact icon={UserRound}>
            {b.made_by}&apos;s own bot, in{" "}
            <Link href={`/${encodeURIComponent(b.owner)}?tab=bots`} className="font-medium text-fg hover:underline">
              {b.owner}
            </Link>
          </Fact>
        ) : (
          <Fact icon={org ? UsersRound : UserRound}>
            <Link href={`/${encodeURIComponent(b.owner)}?tab=bots`} className="inline-flex items-center gap-1.5 align-middle font-medium text-fg hover:underline">
              <Portrait name={b.owner} size={16} org={org} />
              {b.owner}
            </Link>
            &apos;s bot
          </Fact>
        )}
        <Fact icon={Cpu}>
          <span className={`truncate ${b.model ? "font-mono text-[12.5px]" : ""}`} title={modelText(b)}>
            {modelText(b)}
          </span>
        </Fact>
        {b.can_lead && <Fact icon={Waypoints}>Can lead a goal: plans it and hands parts to other bots</Fact>}
        <Fact icon={CalendarDays}>Made {since(b.created_at)}</Fact>
      </ul>
    </div>
  );
}

function Fact({ icon: Icon, children }: { icon: typeof Cpu; children: ReactNode }) {
  return (
    <li className="flex min-w-0 items-center gap-[9px]">
      <Icon className="size-[15px] shrink-0 text-subtle" strokeWidth={1.5} />
      <span className="min-w-0">{children}</span>
    </li>
  );
}

/**
 * Ask @rev: a bot is asked where the work is, so this says how (mention it, hand it an issue, ask
 * for its review) and copies the mention. A chat of its own comes with the agents popup.
 */
function AskButton({ bot: b }: { bot: PublicBot }) {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, () => setOpen(false), root, trigger);
  const mention = mentionOf(b, `${b.owner}/`);
  const copy = async () => {
    try {
      await copyPlain(mention);
      setCopied(true);
      setTimeout(() => setCopied(false), 1400);
    } catch {
      // A browser that won't let the page copy: the mention is right there to select.
    }
  };
  return (
    <div className="relative" onKeyDown={(e) => e.key === "Escape" && open && (setOpen(false), trigger.current?.focus())}>
      <button
        ref={trigger}
        type="button"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen((o) => !o)}
        className="inline-flex h-8 w-full items-center justify-center gap-2 rounded-lg border border-line-2 bg-panel text-[13px] font-medium outline-none transition-colors duration-150 hover:bg-panel-2 focus-visible:ring-2 focus-visible:ring-accent/60 max-sm:h-9"
      >
        <AtSign className="size-3.5 text-muted" /> Ask @{b.handle}
      </button>
      {open && (
        <div ref={root} role="dialog" aria-label={`How to ask @${b.handle}`} className="pop pop-in absolute top-full left-0 z-50 mt-1.5 w-[min(320px,calc(100vw-32px))] origin-top-left rounded-xl p-1.5">
          <p className="px-2.5 pt-1.5 pb-2 text-[12.5px] text-muted">@{b.handle} works where the work is. In any of its owner&apos;s repos:</p>
          <ul className="grid gap-0.5">
            <Way icon={MessageSquare} title="Mention it" text="in a pull request's conversation or an issue's comments, and say what to do." />
            <Way icon={UserRound} title="Hand it an issue" text="as the issue's delegate, under its assignee." />
            <Way icon={Eye} title="Ask for its review" text="on a pull request, as you'd ask a person." />
          </ul>
          <div className="mt-1.5 flex items-center gap-2 border-t border-line px-2.5 pt-2.5 pb-1.5">
            <code title={mention} className="min-w-0 flex-1 truncate rounded-md bg-fg/[0.06] px-2 py-1 font-mono text-[12.5px] select-all">
              {mention}
            </code>
            <button
              type="button"
              onClick={copy}
              className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
            >
              {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
              {copied ? "Copied" : "Copy"}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

function Way({ icon: Icon, title, text }: { icon: typeof Eye; title: string; text: string }) {
  return (
    <li className="flex gap-2.5 rounded-lg px-2.5 py-2">
      <Icon className="mt-px size-3.5 shrink-0 text-subtle" />
      <p className="text-[12.5px] leading-[1.4] text-fg/80">
        <span className="font-medium text-fg">{title}</span> {text}
      </p>
    </li>
  );
}

// ── activity ──

const MORE = 20;

function Activity({ bot: b, activity, now }: { bot: PublicBot; activity: PublicActivity[] | null; now: number }) {
  // Only work on a pull request or an issue is public: a chat is its asker's (roll answers chats a
  // repo was picked for too).
  const list = useMemo(() => (activity ?? []).filter((a) => a.subject.kind === "change" || a.subject.kind === "work"), [activity]);
  const days = useMemo(() => activityDays(list, now), [list, now]);
  const stats = activityStats(list, now);
  const [layer, setLayer] = useState<Layer>("all");
  const [picked, setPicked] = useState<number | null>(null);
  const all = picked === null ? list : list.filter((a) => Math.floor(a.at / 86400) === picked);
  // The latest twenty, then twenty more at a time: a year of work is hundreds of rows.
  const [limit, setLimit] = useState(MORE);
  useEffect(() => setLimit(MORE), [picked]);
  const shown = all.slice(0, limit);
  return (
    <div className="space-y-10">
      <section aria-label="The last 30 days">
        <dl className="grid grid-cols-2 gap-px overflow-hidden rounded-xl border border-line bg-line sm:grid-cols-4">
          <Stat label="Sessions" value={stats.sessions} />
          <Stat label="Pull requests opened" value={stats.changes} />
          <Stat label="Reviews" value={stats.reviews} />
          <Stat label="Landed" value={stats.landings} />
        </dl>
        <p className="mt-2 text-[12px] text-subtle">In the last 30 days, in repos you can read.</p>
      </section>

      <Contributions
        days={days}
        live
        layers
        layer={layer}
        kinds={["all", "landings", "reviews", "changes"]}
        onLayer={setLayer}
        years={[]}
        year={null}
        onYear={() => {}}
        picked={picked}
        onPick={setPicked}
        busy={false}
      />

      <section aria-labelledby="bot-activity">
        <div className="mb-3.5 flex items-baseline justify-between gap-4">
          <h2 id="bot-activity" className={H2}>
            {picked === null ? "Recent sessions" : `On ${new Date(picked * 86400 * 1000).toLocaleDateString("en-US", { month: "long", day: "numeric", timeZone: "UTC" })}`}
          </h2>
          {picked !== null && (
            <button type="button" onClick={() => setPicked(null)} className="text-[12.5px] text-muted transition-colors hover:text-fg">
              Show all
            </button>
          )}
        </div>
        {activity === null ? (
          <p className="rounded-xl border border-dashed border-line px-4 py-5 text-[13px] text-subtle">Its activity can&apos;t be read right now.</p>
        ) : shown.length === 0 ? (
          <p className="rounded-xl border border-dashed border-line px-4 py-5 text-[13px] text-subtle">
            {picked === null ? `@${b.handle} hasn't worked anywhere you can see yet.` : "Nothing that day."}
          </p>
        ) : (
          <>
            <ol className="overflow-hidden rounded-xl border border-line bg-panel">
              {shown.map((a) => (
                <ActivityRow key={`${a.session}:${a.at}:${a.verb}`} a={a} now={now} />
              ))}
            </ol>
            {all.length > shown.length && (
              <button type="button" onClick={() => setLimit((n) => n + MORE)} className="mt-3 inline-flex h-8 items-center rounded-lg px-2.5 text-[12.5px] text-muted outline-none transition-colors hover:bg-fg/[0.04] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60 max-sm:h-9">
                Show {Math.min(MORE, all.length - shown.length)} more <span className="ml-1.5 font-mono text-[11.5px] text-subtle tabular-nums">{all.length - shown.length} left</span>
              </button>
            )}
          </>
        )}
      </section>
    </div>
  );
}

function Stat({ label, value }: { label: string; value: number }) {
  return (
    <div className="bg-panel px-4 py-3.5">
      <dt className="text-[12px] text-muted">{label}</dt>
      <dd className="mt-1 text-[22px] leading-none font-semibold tracking-[-0.04em]">
        <RollingNumber value={value} />
      </dd>
    </div>
  );
}

function ActivityRow({ a, now }: { a: PublicActivity; now: number }) {
  const href = subjectHref(a.subject);
  const ref = a.subject.repo && a.subject.number !== null ? `${a.subject.repo}#${a.subject.number}` : null;
  const Icon = a.subject.kind === "change" ? GitPullRequest : MessageSquare;
  return (
    <li className="group relative flex min-w-0 items-center gap-3 border-b border-line px-4 py-3 last:border-b-0 has-[a:hover]:bg-fg/[0.02]">
      <StateGlyph state={a.display} word={false} />
      <div className="min-w-0 flex-1">
        <p className="flex min-w-0 items-baseline gap-1.5 text-[13px]">
          <span className="shrink-0 text-muted">{a.verb}</span>
          {ref && <span className="shrink-0 font-mono text-[12.5px] text-fg/85">{ref}</span>}
        </p>
        <p className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[13px]">
          <Icon className="size-3.5 shrink-0 text-subtle" />
          {href ? (
            <Link href={href} className="truncate font-medium text-fg outline-none after:absolute after:inset-0 hover:underline focus-visible:underline">
              {subjectTitle(a.subject)}
            </Link>
          ) : (
            <span className="truncate font-medium">{subjectTitle(a.subject)}</span>
          )}
        </p>
      </div>
      <span className="shrink-0 font-mono text-[11.5px] text-subtle">{ago(a.at, now)}</span>
    </li>
  );
}

// ── about ──

function About({ bot: b, org }: { bot: PublicBot; org: boolean }) {
  const mention = mentionOf(b, `${b.owner}/`);
  return (
    <div className="max-w-[680px] space-y-9">
      <section>
        <h2 className={H2}>What it does</h2>
        <p className="mt-2.5 text-[14px] leading-[1.55] text-pretty text-fg/85">{b.role || `${b.made_by} hasn't written @${b.handle}'s role yet.`}</p>
      </section>
      <section>
        <h2 className={H2}>How to ask it</h2>
        <ol className="mt-3 grid gap-3 text-[13.5px] leading-[1.5] text-fg/85">
          <li>
            <span className="font-medium text-fg">Mention it.</span> Write <code className="rounded bg-fg/[0.06] px-1 font-mono text-[12.5px]">{mention}</code> in a pull
            request&apos;s conversation or an issue&apos;s comments in {b.owner}&apos;s repos, and say what to do. It answers under your comment at once, then keeps one comment up to
            date while it works.
          </li>
          <li>
            <span className="font-medium text-fg">Hand it an issue.</span> Make it the issue&apos;s delegate, under the assignee: the person still answers for it, @{b.handle} does
            it on a branch of its own and opens a pull request.
          </li>
          <li>
            <span className="font-medium text-fg">Ask for its review</span> on a pull request, as you would a person.
          </li>
        </ol>
        <p className="mt-3 text-[12.5px] text-subtle">It asks in the thread when it needs a decision, and stops when you say so. What it pushed stays.</p>
      </section>
      <section>
        <h2 className={H2}>Who&apos;s behind it</h2>
        <dl className="mt-3 grid grid-cols-[8rem_minmax(0,1fr)] gap-x-4 gap-y-2.5 text-[13px]">
          <dt className="text-muted">Owner</dt>
          <dd className="flex min-w-0 items-center gap-1.5">
            <Portrait name={b.owner} size={16} org={org} />
            <Link href={`/${encodeURIComponent(b.owner)}`} className="truncate hover:underline">
              {b.owner}
            </Link>
          </dd>
          <dt className="text-muted">Made by</dt>
          <dd className="flex min-w-0 items-center gap-1.5">
            <Portrait name={b.made_by} size={16} />
            <Link href={`/${encodeURIComponent(b.made_by)}`} className="truncate hover:underline">
              {b.made_by}
            </Link>
            {b.personal && <span className="text-subtle">· their own bot</span>}
          </dd>
          <dt className="text-muted">Model</dt>
          <dd className="truncate font-mono text-[12.5px]">{modelText(b)}</dd>
          {b.home && (
            <>
              <dt className="text-muted">Runs on</dt>
              <dd className="truncate">{b.home.label}</dd>
            </>
          )}
          {b.stats && (
            <>
              <dt className="text-muted">All told</dt>
              <dd>
                {b.stats.sessions} {b.stats.sessions === 1 ? "session" : "sessions"} · {b.stats.done} done · {b.stats.changes} {b.stats.changes === 1 ? "pull request" : "pull requests"}
              </dd>
            </>
          )}
          <dt className="text-muted">Leads goals</dt>
          <dd>{b.can_lead ? "Yes: it can plan a goal and hand its parts to other bots" : "No"}</dd>
          <dt className="text-muted">Made</dt>
          <dd>{new Date(b.created_at * 1000).toLocaleDateString("en-US", { month: "long", day: "numeric", year: "numeric", timeZone: "UTC" })}</dd>
        </dl>
      </section>
    </div>
  );
}
