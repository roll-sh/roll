import { Bot, ChevronDown, Eye, GitMerge, GitPullRequest, Users, type LucideIcon } from "lucide-react";
import { Connecting } from "@/components/loading";
import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { HoverCard, tip } from "@/components/hover";
import { Link } from "@/components/link";
import type { ProfileDay, ProfileMonth, ProfileUsage, Repo, RepoCount } from "@/lib/code-api";
import { languageColor } from "@/lib/language-colors";
import { mainLanguage } from "@/lib/owner-page";
import {
  byCount,
  contributedTo,
  dayLabel,
  dayValue,
  inRepos,
  kindColor,
  monthLabel,
  monthTotal,
  percent,
  plural,
  tokens,
  total,
  usageSummary,
  type Layer,
  type ProfileDayCount,
} from "@/lib/profile";

const H2 = "text-[14.5px] font-semibold tracking-[-0.02em]";
const UNDER = "underline-offset-[3px] outline-none hover:underline focus-visible:underline";

/** The repos the page already has in hand, by full name: a card about one of them needs no request. */
export const KnownRepos = createContext<Map<string, Repo>>(new Map());

/** A language's dot and name. */
export function LanguageDot({ name }: { name: string }) {
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <i aria-hidden className="size-2 shrink-0 rounded-full" style={{ background: languageColor(name) }} />
      <span className="truncate">{name}</span>
    </span>
  );
}

const month = (r: Repo) => (r.stats.merges_daily ?? []).reduce((s, n) => s + n, 0);

/** What a repo is, for the card that opens over its name: read once, when the card first opens. */
function RepoCard({ full }: { full: string }) {
  const known = useContext(KnownRepos).get(full.toLowerCase());
  const [repo, setRepo] = useState<Repo | null | undefined>(known);
  useEffect(() => {
    if (known) return;
    let live = true;
    void import("@/lib/repo-data")
      .then((m) => m.viewerCode().repo(full))
      .then(
        (r) => live && setRepo(r),
        () => live && setRepo(null),
      );
    return () => {
      live = false;
    };
  }, [full, known]);
  const lang = repo ? mainLanguage(repo) : null;
  return (
    <div>
      <p className="truncate font-semibold tracking-[-0.02em]">{full}</p>
      {repo === undefined ? (
        <Connecting shape="lines" rows={2} label="Loading the repository…" />
      ) : repo === null ? (
        <p className="mt-2 text-muted">This repository can't be read.</p>
      ) : (
        <>
          <p className="mt-2 text-muted">{repo.description || <span className="text-subtle">No description</span>}</p>
          <div className="mt-3 flex flex-wrap items-center gap-x-4 gap-y-1.5 border-t border-line pt-3 text-[12.5px] text-muted">
            {lang && <LanguageDot name={lang} />}
            <span className="flex items-center gap-1.5">
              <GitMerge className="size-3.5" />
              <span className="font-mono text-fg tabular-nums">{month(repo).toLocaleString("en-US")}</span> in 30 days
            </span>
            <span className="flex items-center gap-1.5">
              <Users className="size-3.5" />
              <span className="font-mono text-fg tabular-nums">{repo.stats.contributors}</span>
            </span>
          </div>
        </>
      )}
    </div>
  );
}

/** A repo's name as a link, with its card on hover: in a sentence, or (`block`) cut to its box's width. */
export function RepoLink({ full, children, className = "", block = false }: { full: string; children?: ReactNode; className?: string; block?: boolean }) {
  return (
    <HoverCard card={() => <RepoCard full={full} />} className={block ? "flex min-w-0" : undefined}>
      <Link href={`/${full}`} className={`${UNDER} ${block ? "truncate" : ""} ${className}`}>
        {children ?? full}
      </Link>
    </HoverCard>
  );
}

// ── the overview: where, and what kind ──

const AXES: { key: Exclude<Layer, "all">; label: string; at: [x: number, y: number]; anchor: "middle" | "start" | "end" }[] = [
  { key: "reviews", label: "Reviews", at: [0, -1], anchor: "middle" },
  { key: "agents", label: "By agents", at: [1, 0], anchor: "start" },
  { key: "changes", label: "Pull requests", at: [0, 1], anchor: "middle" },
  { key: "landings", label: "Landings", at: [-1, 0], anchor: "end" },
];

/** The kinds of contribution as a shape on four axes: how far out a corner sits is that kind's share. */
function Radar({ shares }: { shares: Record<Exclude<Layer, "all">, number> }) {
  const cx = 170;
  const cy = 112;
  const R = 78;
  const reach = (v: number) => 14 + Math.sqrt(v) * (R - 14);
  const corners = AXES.map((a) => [cx + a.at[0] * reach(shares[a.key]), cy + a.at[1] * reach(shares[a.key])] as const);
  return (
    <svg width="340" height="230" viewBox="0 0 340 230" role="img" aria-label="Contributions by kind" className="mx-auto block h-auto max-w-full text-fg">
      <path d={`M${cx - R},${cy}H${cx + R}M${cx},${cy - R}V${cy + R}`} className="stroke-line-2" />
      <polygon points={corners.map((c) => c.join(",")).join(" ")} fill="currentColor" fillOpacity={0.08} stroke="currentColor" strokeOpacity={0.55} strokeWidth={1.25} strokeLinejoin="round" />
      {AXES.map((a, i) => {
        const x = cx + a.at[0] * (R + 12);
        const y = a.at[1] === 0 ? cy - 6 : a.at[1] < 0 ? cy - R - 22 : cy + R + 16;
        return (
          <g key={a.key}>
            <circle cx={corners[i][0]} cy={corners[i][1]} r={3.5} fill={kindColor(a.key)} />
            <text x={x} y={y} textAnchor={a.anchor} className="fill-muted text-[11.5px]">
              {a.label}
            </text>
            <text x={x} y={y + 15} textAnchor={a.anchor} className="fill-fg font-mono text-[11.5px]">
              {Math.round(shares[a.key] * 100)}%
            </text>
          </g>
        );
      })}
    </svg>
  );
}

/** Where a person contributed these months, and how their year splits by kind. */
export function ActivityOverview({ months, days, wide }: { months: ProfileMonth[]; days: ProfileDayCount[]; wide: boolean }) {
  const repos = contributedTo(months);
  const named = repos.slice(0, 3);
  const sums = { landings: 0, reviews: 0, changes: 0, agents: 0 };
  for (const d of days) {
    sums.landings += d.landings;
    sums.reviews += d.reviews;
    sums.changes += d.changes;
    sums.agents += d.agents;
  }
  const all = sums.landings + sums.reviews + sums.changes + sums.agents;
  const shares = { landings: all ? sums.landings / all : 0, reviews: all ? sums.reviews / all : 0, changes: all ? sums.changes / all : 0, agents: all ? sums.agents / all : 0 };
  return (
    <div className={`rounded-xl border border-line bg-panel px-[22px] py-5 ${wide ? "md:flex md:items-center md:gap-10" : ""}`}>
      <div className="min-w-0 flex-1">
        <h2 className={H2}>Activity overview</h2>
        <p className="mt-1.5 text-[13px] leading-relaxed text-muted">
          {named.length === 0 ? (
            "Nothing in the last six months yet."
          ) : (
            <>
              Contributed to{" "}
              {named.map((r, i) => (
                <span key={r.repo}>
                  {i > 0 && (i === named.length - 1 && repos.length === named.length ? " and " : ", ")}
                  <RepoLink full={r.repo} className="text-fg" />
                </span>
              ))}
              {repos.length > named.length && ` and ${plural(repos.length - named.length, "other repository", "other repositories")}`}
            </>
          )}
        </p>
      </div>
      <div className={wide ? "max-md:mt-2 md:shrink-0" : "mt-2"}>
        <Radar shares={shares} />
      </div>
    </div>
  );
}

// ── agents and tokens ──

const SPLIT = [
  { key: "input", label: "input", color: "var(--viz-2)" },
  { key: "output", label: "output", color: "var(--viz-1)" },
  { key: "cached", label: "cached", color: "var(--viz-other)" },
] as const;
const MODEL_COLORS = ["var(--viz-2)", "var(--viz-1)", "var(--viz-4)", "var(--viz-3)", "var(--viz-other)"];

function Tile({ value, name, title, sub }: { value: string; name: string; title: string; sub: string }) {
  return (
    <div {...tip(title, sub)}>
      <p className="font-mono text-[21px] leading-none font-semibold tracking-[-0.04em] tabular-nums">{value}</p>
      <p className="mt-1.5 text-[12px] text-muted">{name}</p>
    </div>
  );
}

/**
 * A person's agents over the last 30 days: runs, tokens and how much of what they landed an agent
 * wrote; tokens a day; what the tokens were (in, out, cached) and which models used them. It's
 * theirs to show: `mine` gets the switch, and reads it even while it's off.
 */
export function AgentsTokens({
  usage,
  agentShare,
  today,
  mine,
  onShow,
}: {
  usage: ProfileUsage;
  /** Agent landings out of all landings in the calendar's year, 0 to 1. */
  agentShare: number;
  /** Unix day of the last bar. */
  today: number;
  mine: boolean;
  onShow: (show: boolean) => void;
}) {
  const u = usageSummary(usage);
  const most = Math.max(1, ...u.daily.map((d) => d.tokens));
  const models = [...usage.models].sort((a, b) => b.tokens - a.tokens).slice(0, 5);
  const modelSum = models.reduce((s, m) => s + m.tokens, 0);
  return (
    <div className="rounded-xl border border-line bg-panel px-[22px] py-5">
      <div className="flex items-baseline justify-between gap-4">
        <h2 className={H2}>Agents &amp; tokens</h2>
        <span className="text-[12.5px] text-muted">last 30 days</span>
      </div>
      <div className="mt-4 grid grid-cols-3 gap-2.5">
        <Tile value={u.runs.toLocaleString("en-US")} name="agent runs" title={plural(u.runs, "agent run")} sub="in the last 30 days" />
        <Tile value={tokens(u.tokens)} name="tokens" title={`${tokens(u.tokens)} tokens`} sub={`${tokens(u.input)} in · ${tokens(u.output)} out · ${tokens(u.cached)} cached`} />
        <Tile
          value={`${Math.round(agentShare * 100)}%`}
          name="landed by agents"
          title={`${Math.round(agentShare * 100)}% of landings`}
          sub="in the last year were written by an agent"
        />
      </div>
      {u.tokens === 0 ? (
        <p className="mt-6 text-[13px] text-subtle">No agent runs in the last 30 days.</p>
      ) : (
        <>
          <div className="mt-[18px] flex h-[54px] items-end gap-[3px]">
            {u.daily.map((d, i) => {
              const last = i === u.daily.length - 1;
              return (
                <i
                  key={i}
                  {...tip(`${tokens(d.tokens)} tokens · ${plural(d.runs, "run")}`, last ? "today" : dayLabel(today - (u.daily.length - 1 - i)))}
                  style={{ height: `${Math.max(4, (d.tokens / most) * 100)}%`, background: last ? "var(--accent)" : "var(--viz-2)" }}
                  className={`min-h-0.5 flex-1 rounded-t-[2px] transition-opacity duration-100 hover:opacity-100 ${last ? "" : d.tokens ? "opacity-60" : "opacity-20"}`}
                />
              );
            })}
          </div>
          <div className="mt-4 flex h-1.5 gap-0.5 overflow-hidden rounded-full">
            {SPLIT.map((s) => u[s.key] > 0 && <i key={s.key} style={{ flex: u[s.key], background: s.color }} />)}
          </div>
          <p className="mt-2.5 flex flex-wrap gap-x-4 gap-y-1 text-[12px] text-muted">
            {SPLIT.map((s) => (
              <span key={s.key} className="flex items-center gap-1.5">
                <i aria-hidden className="size-[7px] rounded-full" style={{ background: s.color }} />
                {s.label} <span className="font-mono text-fg tabular-nums">{tokens(u[s.key])}</span>
              </span>
            ))}
          </p>
          {models.length > 0 && (
            <ul className="mt-4 grid gap-2.5 text-[12.5px]">
              {models.map((m, i) => (
                <li key={m.model} className="grid grid-cols-[minmax(0,9.5rem)_1fr_2.5rem] items-center gap-3" {...tip(m.model, `${tokens(m.tokens)} tokens`)}>
                  <span className="truncate font-mono text-[12px]">{m.model}</span>
                  <span className="h-1 overflow-hidden rounded-full bg-panel-2">
                    <i className="block h-full rounded-full" style={{ width: `${percent(m.tokens, modelSum)}%`, background: MODEL_COLORS[i] }} />
                  </span>
                  <span className="text-right font-mono text-muted tabular-nums">{percent(m.tokens, modelSum)}%</span>
                </li>
              ))}
            </ul>
          )}
        </>
      )}
      {mine && (
        <p className="mt-5 flex flex-wrap items-center justify-between gap-x-4 gap-y-1 border-t border-line pt-3.5 text-[12.5px] text-muted">
          {usage.public ? "Everyone sees this on your profile." : "Only you see this."}
          <button type="button" onClick={() => onShow(!usage.public)} className={`text-accent ${UNDER}`}>
            {usage.public ? "Hide it" : "Show it on your profile"}
          </button>
        </p>
      )}
    </div>
  );
}

// ── contribution activity ──

function Bars({ rows, unit, color }: { rows: RepoCount[]; unit: [one: string, many: string]; color: string }) {
  const sorted = byCount(rows);
  const most = Math.max(1, ...sorted.map((r) => r.count));
  return (
    <ul className="grid gap-2 pt-2 pb-1">
      {sorted.map((r) => (
        <li key={r.repo ?? ""} className="grid grid-cols-[minmax(0,13.75rem)_1fr_5.5rem] items-center gap-3.5 text-[13px] max-sm:grid-cols-[minmax(0,1fr)_3.5rem_5.5rem]">
          {r.repo ? <RepoLink full={r.repo} block /> : <span className="truncate text-muted">Private repositories</span>}
          <span className="h-1 rounded-full bg-panel-2">
            <i className="block h-full rounded-full opacity-85" style={{ width: `${(r.count / most) * 100}%`, background: color }} />
          </span>
          <span className="text-right font-mono text-[12px] text-muted tabular-nums">{plural(r.count, unit[0], unit[1])}</span>
        </li>
      ))}
    </ul>
  );
}

/** One line of the timeline: its kind's icon on the line, what happened, and (opened) where. */
function Event({ icon: Icon, color, children, more, open: start = false }: { icon: LucideIcon; color: string; children: ReactNode; more?: ReactNode; open?: boolean }) {
  const [open, setOpen] = useState(start);
  const line = <span className="min-w-0">{children}</span>;
  return (
    <div className="relative py-2.5">
      <span className="absolute top-2 -left-[46px] grid size-[31px] place-items-center rounded-full border border-line-2 bg-bg" style={{ color }}>
        <Icon className="size-[15px]" strokeWidth={1.5} />
      </span>
      {more ? (
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
          className="group flex w-full items-center gap-3 rounded-md py-1 text-left text-[14.5px] outline-none focus-visible:ring-2 focus-visible:ring-accent/70"
        >
          {line}
          <ChevronDown className={`ml-auto size-4 shrink-0 text-subtle transition-[rotate,color] duration-200 ease-out-soft group-hover:text-fg motion-reduce:transition-none ${open ? "rotate-180" : ""}`} />
        </button>
      ) : (
        <p className="py-1 text-[14.5px]">{line}</p>
      )}
      {more && (
        <div className={`grid transition-[grid-template-rows] duration-250 ease-out-soft motion-reduce:transition-none ${open ? "grid-rows-[1fr]" : "grid-rows-[0fr]"}`}>
          <div className="overflow-hidden" inert={!open}>
            {more}
          </div>
        </div>
      )}
    </div>
  );
}

const B = ({ children }: { children: ReactNode }) => <b className="font-semibold">{children}</b>;
const TIMELINE = "relative ml-[15px] border-l border-line pl-[30px]";

/**
 * A stretch of time's lines, a kind each. `where` false: only how many (which repos isn't known).
 */
function Kinds({
  landings,
  agents = [],
  changes,
  reviews,
  open = false,
  where = true,
}: {
  landings: RepoCount[];
  agents?: RepoCount[];
  changes: RepoCount[];
  reviews: RepoCount[];
  open?: boolean;
  where?: boolean;
}) {
  const line = (key: Exclude<Layer, "all">, icon: LucideIcon, rows: RepoCount[], unit: [string, string], say: (n: number) => ReactNode, first = false) => {
    const n = total(rows);
    if (n === 0) return null;
    const color = kindColor(key);
    return (
      <Event icon={icon} color={color} open={first && open} more={where ? <Bars rows={rows} unit={unit} color={color} /> : undefined}>
        {say(n)} {where && inRepos(rows)}
      </Event>
    );
  };
  return (
    <>
      {line("landings", GitMerge, landings, ["landing", "landings"], (n) => <>Landed <B>{plural(n, "changeset")}</B></>, true)}
      {line("agents", Bot, agents, ["landing", "landings"], (n) => <>Landed <B>{plural(n, "pull request")}</B> an agent wrote</>)}
      {line("changes", GitPullRequest, changes, ["pull request", "pull requests"], (n) => <>Opened <B>{plural(n, "pull request")}</B></>)}
      {line("reviews", Eye, reviews, ["review", "reviews"], (n) => <>Reviewed <B>{plural(n, "pull request")}</B></>)}
    </>
  );
}

/**
 * What a person did, newest month first, a line a kind (opened: the repos it was in). With a day
 * picked on the calendar it's that day alone: its counts at once, and where, once that's read.
 */
export function ContributionActivity({
  months,
  picked,
  detail,
  onClear,
  mine,
}: {
  months: ProfileMonth[];
  /** The calendar's picked day, with its counts. */
  picked: ProfileDayCount | null;
  /** That day by repo: undefined while it's read, null when it can't be. */
  detail: ProfileDay | null | undefined;
  onClear: () => void;
  mine: boolean;
}) {
  const [shown, setShown] = useState(1);
  const busy = months.filter((m) => monthTotal(m) > 0);
  return (
    <section>
      <h2 className={H2}>Contribution activity</h2>
      {picked ? (
        <>
          <p className="mt-3.5 flex flex-wrap items-center gap-x-2.5 text-[13px] text-muted">
            <span>
              Showing <span className="font-medium text-fg">{dayLabel(picked.day)}</span>
            </span>
            <button type="button" onClick={onClear} className={`underline ${UNDER}`}>
              Show everything
            </button>
          </p>
          <div className={`mt-2 ${TIMELINE}`}>
            {dayValue(picked, "all") === 0 ? (
              <p className="py-3.5 text-[14px] text-muted">Nothing that day.</p>
            ) : detail ? (
              <Kinds key={detail.day} landings={detail.landings} agents={detail.agent_landings} changes={detail.changes} reviews={detail.reviews} open />
            ) : (
              // The counts are already here; which repos they were in is on its way (or can't be had).
              <Kinds
                key="counts"
                landings={picked.landings ? [{ repo: null, count: picked.landings }] : []}
                agents={picked.agents ? [{ repo: null, count: picked.agents }] : []}
                changes={picked.changes ? [{ repo: null, count: picked.changes }] : []}
                reviews={picked.reviews ? [{ repo: null, count: picked.reviews }] : []}
                where={false}
              />
            )}
          </div>
        </>
      ) : busy.length === 0 ? (
        <p className="mt-3.5 rounded-xl border border-dashed border-line px-6 py-10 text-center text-[13px] text-subtle">
          {mine ? "Land a changeset, open a pull request or review one, and it shows up here." : "Nothing in the last six months."}
        </p>
      ) : (
        <>
          {busy.slice(0, shown).map((m, i) => (
            <div key={m.month} className="mt-3.5">
              <p className="flex items-center gap-3.5 text-[12.5px] font-medium after:h-px after:flex-1 after:bg-line">
                {monthLabel(m.month)} <span className="font-normal text-muted">{plural(monthTotal(m), "contribution")}</span>
              </p>
              <div className={`mt-1 ${TIMELINE}`}>
                <Kinds landings={m.landings} changes={m.changes} reviews={m.reviews} open={i === 0} />
              </div>
            </div>
          ))}
          {shown < busy.length && (
            <button
              type="button"
              onClick={() => setShown(shown + 1)}
              className="mt-[18px] flex h-8 w-full items-center justify-center rounded-lg border border-line-2 text-[13px] font-medium tracking-[-0.01em] outline-none transition-colors duration-150 hover:bg-panel-2 focus-visible:ring-2 focus-visible:ring-accent/70"
            >
              Show more activity
            </button>
          )}
        </>
      )}
    </section>
  );
}
