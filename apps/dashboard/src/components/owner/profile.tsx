import { useReducedMotion } from "@roll/brand";
import { BookMarked, Bot, CalendarDays, Eye, Flame, GitMerge, GitPullRequest, Link2, Users, type LucideIcon } from "lucide-react";
import { lazy, Suspense, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ACTION_QUIET } from "@/components/header-actions";
import { HoverCard, tip, Tips } from "@/components/hover";
import { Link } from "@/components/link";
import { FollowButton, FollowCounts, quiet, useFollow } from "@/components/owner/follow";
import { Empty, StarredRepos } from "@/components/owner/owner-repos";
import { Pinned } from "@/components/owner/pins";
import { ActivityOverview, AgentsTokens, ContributionActivity, KnownRepos } from "@/components/owner/profile-activity";
import { Contributions } from "@/components/owner/profile-calendar";
import { Portrait } from "@/components/repo/avatar";
import { PAGE } from "@/components/repo/public-header";
import { codeApi, type Owner, type OwnerProfile, type ProfileContributions, type ProfileDay, type ProfileOrg, type Repo } from "@/lib/code-api";
import { topRepos, type RepoFilter } from "@/lib/owner-page";
import {
  DAY,
  dayLabel,
  dayParts,
  dayValue,
  kindColor,
  landingDays,
  milestones,
  plural,
  profileDays,
  streaks,
  type Glyph,
  type Layer,
  type Milestone,
  type ProfileDayCount,
} from "@/lib/profile";
import { useViewer } from "@/lib/viewer";

// The Repositories tab: loaded when it opens (its filters are Base UI selects the Overview doesn't need).
const OwnerRepositories = lazy(() => import("@/components/owner/repositories-tab").then((m) => ({ default: m.OwnerRepositories })));

const H2 = "text-[14.5px] font-semibold tracking-[-0.02em]";
const QUIET = "text-[12.5px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:text-fg focus-visible:underline";
const LIFT = "transition-[translate,border-color] duration-200 ease-out-soft hover:-translate-y-0.5 hover:border-fg/30 motion-reduce:transition-none motion-reduce:hover:translate-y-0";

const host = (url: string) => url.replace(/^https?:\/\//, "").replace(/\/$/, "");
const since = (ts: number) => new Date(ts * 1000).toLocaleDateString("en-US", { month: "short", year: "numeric", timeZone: "UTC" });

// ── streak, milestones, organisations ──

function Block({ title, aside, children }: { title: string; aside?: ReactNode; children: ReactNode }) {
  return (
    <section>
      <div className="mb-3.5 flex items-baseline justify-between gap-4">
        <h2 className={H2}>{title}</h2>
        {aside}
      </div>
      {children}
    </section>
  );
}

/** Days in a row, the longest run, the last two weeks a bar a day, and (to its owner) what today would make it. */
function Streak({ days, mine }: { days: ProfileDayCount[]; mine: boolean }) {
  const run = streaks(days, true);
  const next = run.current + 1;
  const best = run.current > 1 && run.current === run.longest ? "the longest yet" : `longest ${run.longest}`;
  const nudge = !mine ? "" : run.today ? ` · tomorrow makes it ${next}` : run.current > 0 ? ` · contribute today to make it ${next}` : " · contribute today to start one";
  const recent = days.slice(-14);
  return (
    <Block
      title="Streak"
      aside={
        <span tabIndex={0} className={`${QUIET} cursor-default`} {...tip("How it counts", "A day counts with a landing, a pull request\nopened or a review. Days are UTC.")}>
          How it counts
        </span>
      }
    >
      <p className="flex items-center gap-3.5">
        <span className="font-mono text-[30px] leading-none font-semibold tracking-[-0.05em] tabular-nums">{run.current}</span>
        <span className="text-[13px] leading-[1.35] text-muted">
          {run.current === 1 ? "day" : "days"} in a row
          <span className="block text-subtle">
            {best}
            {nudge}
          </span>
        </span>
      </p>
      <div className="mt-3 flex gap-[5px]">
        {recent.map((d, i) => {
          const n = dayValue(d, "all");
          const today = i === recent.length - 1;
          return (
            <i
              key={d.day}
              {...tip(today ? "Today" : dayLabel(d.day, false), n ? dayParts(d) : today ? "Nothing yet" : "Nothing")}
              className={`h-[5px] flex-1 rounded-full ${today ? "bg-accent" : "bg-fg"} ${n ? (today ? "" : "opacity-85") : today ? "opacity-35" : "opacity-[0.14]"}`}
            />
          );
        })}
      </div>
    </Block>
  );
}

const GLYPHS: Record<Glyph, { icon: LucideIcon; color: string }> = {
  merge: { icon: GitMerge, color: kindColor("landings") },
  streak: { icon: Flame, color: "var(--fg)" },
  review: { icon: Eye, color: kindColor("reviews") },
  change: { icon: GitPullRequest, color: kindColor("changes") },
  agent: { icon: Bot, color: kindColor("agents") },
};

function Badge({ m }: { m: Milestone }) {
  const { icon: Icon, color } = GLYPHS[m.glyph];
  return (
    <li tabIndex={0} {...tip(m.title, m.detail)} aria-label={`${m.title}. ${m.detail}`} className={`relative grid size-12 place-items-center rounded-full border border-line-2 bg-panel outline-none focus-visible:ring-2 focus-visible:ring-accent/70 ${LIFT}`} style={{ color }}>
      {m.mark ? <span className="font-mono text-[13px] font-semibold tracking-[-0.04em]">{m.mark}</span> : <Icon className="size-[19px]" strokeWidth={1.5} />}
      {m.mark && (
        <span className="absolute -right-1 -bottom-0.5 grid size-[18px] place-items-center rounded-full border border-line-2 bg-bg">
          <Icon className="size-2.5" strokeWidth={1.75} />
        </span>
      )}
    </li>
  );
}

/** The milestones reached, and how far the closest one still is. */
function Milestones({ earned, next, mine }: { earned: Milestone[]; next: Milestone | null; mine: boolean }) {
  if (earned.length === 0 && !next) {
    return (
      <Block title="Milestones">
        <p className="text-[13px] text-subtle">{mine ? "Your first landing earns the first one." : "None yet."}</p>
      </Block>
    );
  }
  return (
    <Block title="Milestones">
      {earned.length > 0 && (
        <ul className="flex flex-wrap gap-2.5">
          {earned.map((m) => (
            <Badge key={m.id} m={m} />
          ))}
        </ul>
      )}
      {next && (
        <div className={earned.length ? "mt-4" : ""} {...tip(next.title, `${(next.need - next.have).toLocaleString("en-US")} to go`)}>
          <p className="flex items-baseline justify-between gap-3 text-[12.5px] text-muted">
            <span className="truncate">
              Next: <span className="text-fg">{next.title}</span>
            </span>
            <span className="shrink-0 font-mono text-[12px] tabular-nums">
              {next.have.toLocaleString("en-US")} / {next.need.toLocaleString("en-US")}
            </span>
          </p>
          <div className="mt-2 h-1 overflow-hidden rounded-full bg-panel-2">
            <i className="block h-full rounded-full" style={{ width: `${Math.max(3, (next.have / next.need) * 100)}%`, background: GLYPHS[next.glyph].color }} />
          </div>
        </div>
      )}
    </Block>
  );
}

function Organisations({ orgs }: { orgs: ProfileOrg[] }) {
  return (
    <Block title="Organisations">
      <ul className="flex flex-wrap gap-2">
        {orgs.map((o) => (
          <li key={o.name}>
            <HoverCard
              card={() => (
                <>
                  <div className="flex items-center gap-3">
                    <Portrait name={o.name} size={44} org />
                    <span className="min-w-0">
                      <span className="block truncate font-semibold tracking-[-0.02em]">{o.display_name || o.name}</span>
                      <span className="block truncate font-mono text-[12px] text-muted">@{o.name}</span>
                    </span>
                  </div>
                  {o.bio && <p className="mt-2.5 text-muted">{o.bio}</p>}
                  <p className="mt-3 flex gap-4 border-t border-line pt-3 text-[12.5px] text-muted">
                    <span className="flex items-center gap-1.5">
                      <BookMarked className="size-3.5" />
                      <span className="font-mono text-fg tabular-nums">{o.repos_count}</span> {o.repos_count === 1 ? "repository" : "repositories"}
                    </span>
                    <span className="flex items-center gap-1.5">
                      <Users className="size-3.5" />
                      <span className="font-mono text-fg tabular-nums">{o.members_count}</span> {o.members_count === 1 ? "member" : "members"}
                    </span>
                  </p>
                </>
              )}
            >
              <Link href={`/${o.name}`} aria-label={o.display_name || o.name} className={`block rounded-[24%] outline-none focus-visible:ring-2 focus-visible:ring-accent/70 ${LIFT}`}>
                <Portrait name={o.name} size={36} org />
              </Link>
            </HoverCard>
          </li>
        ))}
      </ul>
    </Block>
  );
}

// ── the page ──

/**
 * A person's page, whichever of its public tabs is open: who they are stays down the left, and the
 * right is the tab (Overview, their Repositories, their Stars). Down the left, who they are: their portrait (lit while they're contributing
 * today), name, Follow, who follows them, their streak, milestones and organisations. Overview, on
 * the right: what they pinned, their year of contributions a dot a day, where and how they contribute,
 * their agents' usage (when they show it) and their months of activity. Everything answers the
 * pointer: days, bars and counts say what they are, names open a card. Without the profile's own
 * read (an older API, or one that failed) it's their repositories and a year of landings.
 */
export function PersonProfile({
  owner: o,
  profile,
  now,
  tab,
  filter,
}: {
  owner: Owner & { repos: Repo[] };
  profile: OwnerProfile | null;
  now: number;
  tab: "overview" | "repositories" | "stars";
  filter: RepoFilter;
}) {
  const viewer = useViewer();
  const reduced = useReducedMotion();
  const mine = viewer.status === "signed_in" && viewer.handle?.toLowerCase() === o.name.toLowerCase();
  const today = Math.floor(now / DAY);

  // What the viewer changes here shows at once, and goes back if the API says no.
  const follow = useFollow(o.name, profile);
  const [pins, setPins] = useState<Repo[]>([]);
  const [usage, setUsage] = useState(profile?.usage ?? null);
  useEffect(() => {
    setPins(profile?.pins ?? []);
    setUsage(profile?.usage ?? null);
  }, [profile]);
  const showUsage = async (show: boolean) => {
    const was = usage;
    if (!was) return;
    setUsage({ ...was, public: show });
    try {
      await codeApi.updateOwner(o.name, { show_usage: show });
    } catch {
      setUsage(was);
    }
  };

  // The calendar: the last year as it came with the page, a past year read when it's asked for.
  const [layer, setLayer] = useState<Layer>("all");
  const [year, setYear] = useState<number | null>(null);
  const [past, setPast] = useState<Record<number, ProfileContributions>>({});
  const [picked, setPicked] = useState<number | null>(null);
  const [detail, setDetail] = useState<ProfileDay | null>();
  const activity = useRef<HTMLDivElement>(null);
  const lastYear = useMemo(
    () => (profile ? profileDays(profile.contributions) : landingDays(o.merges_yearly ?? [], today)),
    [profile, o.merges_yearly, today],
  );
  const loaded = year !== null && past[year] ? year : null;
  const days = useMemo(() => (loaded !== null ? profileDays(past[loaded]) : lastYear), [loaded, past, lastYear]);
  const pickYear = (y: number | null) => {
    setPicked(null);
    setYear(y);
    if (y === null || past[y]) return;
    quiet()
      .then((code) => code.ownerProfile(o.name, { year: y }))
      .then(
        (p) => setPast((had) => ({ ...had, [y]: p.contributions })),
        () => setYear((at) => (at === y ? null : at)),
      );
  };
  useEffect(() => {
    if (picked === null || !profile) return;
    let live = true;
    setDetail(undefined);
    quiet()
      .then((code) => code.ownerProfile(o.name, { day: picked }))
      .then(
        (p) => live && setDetail(p.day ?? null),
        () => live && setDetail(null),
      );
    return () => {
      live = false;
    };
  }, [picked, o.name, profile]);
  const pickDay = (day: number | null) => {
    setPicked(day);
    // The day's activity is under the calendar: bring it into view if it isn't.
    if (day !== null) requestAnimationFrame(() => activity.current?.scrollIntoView({ block: "nearest", behavior: reduced ? "auto" : "smooth" }));
  };

  const known = useMemo(() => new Map([...o.repos, ...pins].map((r) => [r.full_name.toLowerCase(), r])), [o.repos, pins]);
  const run = streaks(lastYear, true);
  const earned = profile ? milestones(profile.totals, run.longest) : null;
  const last = lastYear[lastYear.length - 1];
  const rolling = !!last && dayValue(last, "all") > 0;
  const landed = lastYear.reduce((s, d) => s + d.landings + d.agents, 0);
  const byAgents = lastYear.reduce((s, d) => s + d.agents, 0);

  return (
    <Tips>
      <KnownRepos.Provider value={known}>
        <main className={`${PAGE} py-8 lg:py-10`}>
          <div className="grid gap-x-14 gap-y-10 lg:grid-cols-[18rem_minmax(0,1fr)] lg:grid-rows-[auto_1fr]">
            <div className="min-w-0">
              <div className="flex items-center gap-5 lg:block">
                <div className="relative w-fit shrink-0">
                  <Portrait name={o.name} size={264} className="size-24 lg:size-64" />
                  {rolling && (
                    <span
                      {...tip("Contributed today", dayParts(last))}
                      className="absolute right-0 bottom-0 flex h-[30px] items-center gap-[7px] rounded-full border border-line-2 bg-bg px-2.5 text-[12px] text-muted lg:right-4 lg:bottom-4"
                    >
                      <i className="pulse-dot size-1.5 rounded-full bg-accent" />
                      <span className="max-lg:sr-only">rolling</span>
                    </span>
                  )}
                </div>
                <div className="min-w-0 lg:mt-[22px]">
                  <h1 className="text-[24px] leading-[1.1] font-semibold tracking-[-0.045em] text-balance lg:text-[27px]">{o.display_name || o.name}</h1>
                  <p className="mt-1.5 font-mono text-[13px] text-muted">{o.name}</p>
                </div>
              </div>
              {o.bio && <p className="mt-3.5 text-[14.5px] leading-normal text-pretty text-fg/80">{o.bio}</p>}
              <div className="mt-[18px]">
                {mine ? (
                  <Link href={`/${o.name}?tab=settings`} className={`${ACTION_QUIET} w-full justify-center`}>
                    Edit profile
                  </Link>
                ) : (
                  <FollowButton follow={follow} viewer={viewer} ready={!!profile} className="w-full justify-center" />
                )}
              </div>
              {profile && (
                <p className="mt-3.5">
                  <FollowCounts owner={o.name} followers={follow.count} following={profile.following} />
                </p>
              )}
              <ul className="mt-4 grid gap-[7px] text-[13px] text-fg/80">
                {o.url && (
                  <li className="flex min-w-0 items-center gap-[9px]">
                    <Link2 className="size-[15px] shrink-0 text-subtle" strokeWidth={1.5} />
                    <a href={o.url} rel="nofollow noreferrer" target="_blank" className="truncate text-accent hover:underline">
                      {host(o.url)}
                    </a>
                  </li>
                )}
                <li className="flex items-center gap-[9px]">
                  <CalendarDays className="size-[15px] shrink-0 text-subtle" strokeWidth={1.5} />
                  On roll since {since(o.created_at)}
                </li>
              </ul>
            </div>

            {tab !== "overview" && (
              <div className="min-w-0 max-w-[1080px] lg:row-span-2">
                {tab === "repositories" ? (
                  <Suspense fallback={null}>
                    <OwnerRepositories owner={o.name} repos={o.repos} filter={filter} now={now} />
                  </Suspense>
                ) : (
                  <StarredRepos owner={o.name} now={now} mine={mine} />
                )}
              </div>
            )}
            <div className={`min-w-0 max-w-[1080px] space-y-10 lg:row-span-2 ${tab === "overview" ? "" : "hidden"}`}>
              {o.repos.length === 0 && pins.length === 0 && !mine ? (
                <Empty>No repositories here yet.</Empty>
              ) : (
                <Pinned owner={o.name} repos={o.repos} pins={pins} onPins={setPins} manages={mine && !!profile} contributed={profile?.contributed} fallback={{ title: "Popular repositories", repos: topRepos(o.repos) }} />
              )}

              {days.length > 1 && (
                <Contributions
                  days={days}
                  live={loaded === null}
                  layers={!!profile}
                  layer={layer}
                  onLayer={setLayer}
                  years={profile?.years ?? []}
                  year={loaded}
                  onYear={pickYear}
                  picked={picked}
                  onPick={pickDay}
                  busy={year !== loaded}
                />
              )}

              {profile && (
                <div className={usage ? "grid gap-3.5 xl:grid-cols-2" : ""}>
                  <ActivityOverview months={profile.activity} days={lastYear} wide={!usage} />
                  {usage && <AgentsTokens usage={usage} agentShare={landed ? byAgents / landed : 0} today={today} mine={mine} onShow={showUsage} />}
                </div>
              )}

              {profile && (
                <div ref={activity} className="scroll-mt-[calc(var(--public-top)+1.5rem)] scroll-mb-6">
                  <ContributionActivity months={profile.activity} picked={picked === null ? null : (days.find((d) => d.day === picked) ?? null)} detail={detail} onClear={() => setPicked(null)} mine={mine} />
                </div>
              )}
            </div>

            {profile && (
              <div className="min-w-0 space-y-8">
                <Streak days={lastYear} mine={mine} />
                {earned && <Milestones earned={earned.earned} next={earned.next} mine={mine} />}
                {profile.orgs.length > 0 && <Organisations orgs={profile.orgs} />}
              </div>
            )}
          </div>
        </main>
      </KnownRepos.Provider>
    </Tips>
  );
}
