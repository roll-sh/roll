import { ArrowUpRight, EyeOff } from "lucide-react";
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { HoverCard, Tips } from "@/components/hover";
import { Link } from "@/components/link";
import { FollowButton, FollowCounts, PersonCard, useFollow } from "@/components/owner/follow";
import { HorizonField } from "@/components/owner/horizon-field";
import { Empty, RepoList } from "@/components/owner/owner-repos";
import { Pinned } from "@/components/owner/pins";
import { KnownRepos } from "@/components/owner/profile-activity";
import { Portrait } from "@/components/repo/avatar";
import { Languages } from "@/components/repo/meta";
import { PAGE } from "@/components/repo/public-header";
import type { AffiliatedOrg, Owner, OwnerProfile, Repo } from "@/lib/code-api";
import { firstLine } from "@/lib/code-names";
import { filterRepos, mergesDaily, topRepos } from "@/lib/owner-page";
import { formatCount } from "@/lib/format-count";
import type { OwnerLanding } from "@/lib/repo-read";
import { ago } from "@/lib/time";
import { useViewer } from "@/lib/viewer";

const H2 = "text-[14.5px] font-semibold tracking-[-0.02em]";
const LIFT = "transition-transform duration-200 ease-out-soft hover:-translate-y-0.5 motion-reduce:transition-none motion-reduce:hover:translate-y-0";

/** A landing in the last hour is the one thing here that is still warm: it gets the accent. */
const fresh = (at: number, now: number) => now - at < 3600;
const since = (ts: number) => new Date(ts * 1000).toLocaleDateString("en-US", { month: "short", year: "numeric", timeZone: "UTC" });
const host = (url: string) => url.replace(/^https?:\/\//, "").replace(/\/$/, "");
const sum = (repos: Repo[], pick: (r: Repo) => number) => repos.reduce((s, r) => s + pick(r), 0);

function Outside({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a href={href} rel="nofollow noreferrer" target="_blank" className="inline-flex min-w-0 items-center gap-1 text-accent hover:underline">
      <span className="truncate">{children}</span>
      <ArrowUpRight className="size-3.5 shrink-0" />
    </a>
  );
}

const Sep = () => (
  <span aria-hidden className="px-1">
    ·
  </span>
);

/** Someone's portrait as a link to them, with who they are on hover. */
function Face({ person: p, size, className = "" }: { person: Owner; size: number; className?: string }) {
  return (
    <HoverCard width={280} card={() => <PersonCard owner={p} />}>
      <Link href={`/${p.name}`} aria-label={p.display_name || p.name} className={`block rounded-full outline-none focus-visible:ring-2 focus-visible:ring-accent/70 ${LIFT} ${className}`}>
        <Portrait name={p.name} size={size} />
      </Link>
    </HoverCard>
  );
}

/** The first few members, overlapping, and how many there are in all. */
function Crowd({ owner, people }: { owner: string; people: NonNullable<OwnerProfile["people"]> }) {
  const first = people.items.slice(0, 5);
  return (
    <span className="flex items-center gap-2.5 text-[13px] text-muted">
      {first.length > 0 && (
        <span className="flex -space-x-2">
          {first.map((p) => (
            <Face key={p.name} person={p} size={28} className="ring-2 ring-bg" />
          ))}
        </span>
      )}
      <Link href={`/${owner}#people`} className="inline-flex min-h-6 items-center gap-1 outline-none transition-colors duration-150 hover:text-fg focus-visible:text-fg focus-visible:underline">
        <span className="font-semibold text-fg tabular-nums">{people.count.toLocaleString("en-US")}</span> {people.count === 1 ? "member" : "members"}
      </Link>
    </span>
  );
}

const NAMED = 5;

/** An organisation's people: the first few by name, the rest as portraits, and how many keep it private. */
function People({ owner, people, member }: { owner: string; people: NonNullable<OwnerProfile["people"]>; member: boolean }) {
  const hidden = people.count - people.items.length;
  // The first few by name; everyone after them as a face.
  const named = people.items.slice(0, NAMED);
  const rest = people.items.slice(NAMED, NAMED + 24);
  return (
    <section id="people" className="scroll-mt-[calc(var(--public-top)+1.5rem)]">
      <div className="mb-3.5 flex items-baseline justify-between gap-4">
        <h2 className={H2}>
          People <span className="ml-1 rounded-full bg-panel-2 px-1.5 py-px font-mono text-[11px] font-normal text-muted tabular-nums">{people.count}</span>
        </h2>
        {member && (
          <Link href={`/${owner}?tab=people`} className="inline-flex min-h-6 items-center text-[12.5px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:underline">
            Manage
          </Link>
        )}
      </div>
      {named.length > 0 && (
        <ul className="space-y-1">
          {named.map((p) => (
            <li key={p.name}>
              <HoverCard width={280} card={() => <PersonCard owner={p} />} className="block">
                <Link
                  href={`/${p.name}`}
                  className="-mx-2 flex items-center gap-3 rounded-lg px-2 py-1.5 outline-none transition-colors duration-150 hover:bg-panel focus-visible:ring-2 focus-visible:ring-accent/70"
                >
                  <Portrait name={p.name} size={36} />
                  <span className="min-w-0">
                    <span className="block truncate text-[13.5px] font-medium">{p.display_name || p.name}</span>
                    <span className="block truncate font-mono text-[11.5px] text-subtle">{p.name}</span>
                  </span>
                </Link>
              </HoverCard>
            </li>
          ))}
        </ul>
      )}
      {rest.length > 0 && (
        <ul className="mt-3 flex flex-wrap gap-2">
          {rest.map((p) => (
            <li key={p.name}>
              <Face person={p} size={36} />
            </li>
          ))}
        </ul>
      )}
      {hidden > 0 && (
        <p className={`text-[12.5px] text-subtle ${people.items.length ? "mt-3" : ""}`}>
          {people.items.length ? `and ${hidden.toLocaleString("en-US")} more who keep it private` : `${people.count === 1 ? "Its member keeps" : "Its members keep"} their membership private.`}
        </p>
      )}
    </section>
  );
}

/** Only their own people see that two orgs are affiliated, until an owner says it publicly. */
const Hidden = () => (
  <span title="Only your people see this: it isn't shown publicly" className="inline-flex shrink-0 text-subtle">
    <EyeOff aria-hidden className="size-3.5" strokeWidth={1.5} />
    <span className="sr-only">Not shown publicly</span>
  </span>
);

/** The organisations affiliated with this one (docs/orgs.md), each with a page of its own. */
function AffiliatedOrgs({ owner, orgs, manager }: { owner: string; orgs: AffiliatedOrg[]; manager: boolean }) {
  return (
    <section id="affiliated" className="scroll-mt-[calc(var(--public-top)+1.5rem)]">
      <div className="mb-3.5 flex items-baseline justify-between gap-4">
        <h2 className={H2}>
          Affiliated organisations <span className="ml-1 rounded-full bg-panel-2 px-1.5 py-px font-mono text-[11px] font-normal text-muted tabular-nums">{orgs.length}</span>
        </h2>
        {manager && (
          <Link href={`/${owner}?tab=settings#affiliated`} className="inline-flex min-h-6 items-center text-[12.5px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:underline">
            Manage
          </Link>
        )}
      </div>
      <ul className="space-y-1">
        {orgs.map((o) => (
          <li key={o.name}>
            <Link href={`/${o.name}`} className="-mx-2 flex items-center gap-3 rounded-lg px-2 py-1.5 outline-none transition-colors duration-150 hover:bg-panel focus-visible:ring-2 focus-visible:ring-accent/70">
              <Portrait name={o.name} size={36} org />
              <span className="min-w-0 flex-1">
                <span className="flex items-center gap-2">
                  <span className="truncate text-[13.5px] font-medium">{o.display_name || o.name}</span>
                  {!o.public && <Hidden />}
                </span>
                <span className={`block truncate text-subtle ${o.bio ? "text-[12.5px]" : "font-mono text-[11.5px]"}`}>{o.bio || o.name}</span>
              </span>
            </Link>
          </li>
        ))}
      </ul>
    </section>
  );
}

const PAGE_OF_REPOS = 6;

/**
 * Every repository under the cards, the most recently updated first: a few at first, more on
 * asking, and the Repositories tab for searching and filtering them.
 */
function AllRepos({ owner, repos, now }: { owner: string; repos: Repo[]; now: number }) {
  const [shown, setShown] = useState(PAGE_OF_REPOS);
  const sorted = useMemo(() => filterRepos(repos, { q: "", language: "", type: "all", sort: "updated" }), [repos]);
  const left = sorted.length - shown;
  return (
    <section>
      <div className="mb-3.5 flex items-baseline justify-between gap-4">
        <h2 className={H2}>
          Repositories <span className="ml-1.5 font-mono text-[12.5px] font-normal text-subtle tabular-nums">{sorted.length}</span>
        </h2>
        <Link href={`/${owner}?tab=repositories`} className="inline-flex min-h-6 items-center text-[12.5px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:underline">
          Search and filter
        </Link>
      </div>
      <RepoList repos={sorted.slice(0, shown)} now={now} />
      {left > 0 && (
        <button
          type="button"
          onClick={() => setShown(shown + PAGE_OF_REPOS)}
          className="mt-5 flex h-9 w-full items-center justify-center rounded-lg border border-line text-[13px] text-muted outline-none transition-colors duration-150 hover:border-line-2 hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70"
        >
          Show {Math.min(left, PAGE_OF_REPOS)} more
        </button>
      )}
    </section>
  );
}

/** What the organisation's repositories are written in, by bytes, across all of them. */
function allLanguages(repos: Repo[]): Record<string, number> {
  const out: Record<string, number> = {};
  for (const r of repos) for (const [name, bytes] of Object.entries(r.languages)) out[name] = (out[name] ?? 0) + bytes;
  return out;
}

/**
 * An organisation's Overview. Its name stands on a horizon of dots (a month of landings, today at
 * the right edge) with Follow, who follows it and its people under it; then one line of facts.
 * Under that, what it pinned and its busiest repositories as the same rows the Repositories tab
 * has; beside them its people as portraits, the languages it's written in and the latest landings
 * across its repositories.
 */
export function OrgOverview({
  owner: o,
  profile,
  landings,
  now,
  member,
  manager,
}: {
  owner: Owner & { repos: Repo[] };
  profile: OwnerProfile | null;
  landings: OwnerLanding[];
  now: number;
  /** The viewer is one of its people; `manager`: they manage it (and choose its pins). */
  member: boolean;
  manager: boolean;
}) {
  const viewer = useViewer();
  const follow = useFollow(o.name, profile);
  const [pins, setPins] = useState<Repo[]>([]);
  useEffect(() => setPins(profile?.pins ?? []), [profile]);
  const known = useMemo(() => new Map([...o.repos, ...pins].map((r) => [r.full_name.toLowerCase(), r])), [o.repos, pins]);
  const daily = mergesDaily(o.repos);
  const month = daily.reduce((s, n) => s + n, 0);
  const top = topRepos(o.repos);
  const latest = landings.slice(0, 6);
  const today = sum(o.repos, (r) => r.stats.merges_today);
  const languages = allLanguages(o.repos);
  const people = profile?.people;
  const { parent = null, orgs: affiliated = [] } = profile?.affiliated ?? {};
  const numbers = [
    [o.repos.length, o.repos.length === 1 ? "repository" : "repositories"],
    [sum(o.repos, (r) => r.stats.changesets), "changesets"],
    [sum(o.repos, (r) => r.stats.open_changes), "open pull requests"],
  ] as const;
  return (
    <Tips>
      <KnownRepos.Provider value={known}>
        <section className="relative overflow-hidden border-b border-line">
          <div aria-hidden className="pointer-events-none absolute inset-0 text-fg [mask-image:linear-gradient(to_right,transparent_40%,black)] max-sm:opacity-60 xl:[mask-image:linear-gradient(to_right,transparent_16%,black_86%)]">
            <HorizonField values={daily} className="absolute right-0 bottom-0 max-w-none" />
          </div>
          <div className={`${PAGE} relative flex min-h-[19rem] flex-col justify-end pt-12 pb-10 sm:min-h-[25rem] sm:pb-12`}>
            {daily.length > 1 && (
              <p className="absolute top-8 right-4 text-right text-[12.5px] text-muted sm:right-8 lg:right-12">
                <span className="block font-mono text-[34px] leading-none font-medium tracking-[-0.04em] text-fg tabular-nums">{formatCount(month)}</span>
                <span className="mt-2 block">
                  {month === 1 ? "merge" : "merges"} in the last {daily.length} days
                </span>
              </p>
            )}
            <Portrait name={o.name} size={52} org />
            <h1 className="mt-7 text-[44px] leading-[0.95] font-semibold tracking-[-0.06em] text-balance sm:text-[64px] lg:text-[80px]">{o.display_name || o.name}</h1>
            {o.bio && <p className="mt-6 max-w-2xl text-[16px] leading-relaxed text-pretty text-muted sm:text-[18px]">{o.bio}</p>}
            {profile && (
              <div className="mt-7 flex flex-wrap items-center gap-x-6 gap-y-3">
                <FollowButton follow={follow} viewer={viewer} ready className="px-5" />
                <FollowCounts owner={o.name} followers={follow.count} />
                {people && people.count > 0 && <Crowd owner={o.name} people={people} />}
              </div>
            )}
          </div>
        </section>
        <section className="border-b border-line">
          <div className={`${PAGE} flex flex-wrap items-center justify-between gap-x-12 gap-y-3 py-5 text-[13px] text-muted`}>
            <ul className="flex min-w-0 flex-wrap items-center gap-x-9 gap-y-2">
              <li className="font-mono text-[12.5px] text-subtle">@{o.name}</li>
              <li>Organisation</li>
              {parent && (
                <li className="flex min-w-0 items-center gap-1.5">
                  Affiliated with
                  <Link href={`/${parent.name}`} className="inline-flex min-w-0 items-center gap-1.5 font-medium text-fg outline-none hover:underline focus-visible:underline">
                    <Portrait name={parent.name} size={16} org />
                    <span className="truncate">{parent.display_name || parent.name}</span>
                  </Link>
                  {!parent.public && <Hidden />}
                </li>
              )}
              {o.url && (
                <li className="flex min-w-0">
                  <Outside href={o.url}>{host(o.url)}</Outside>
                </li>
              )}
              <li>Since {since(o.created_at)}</li>
            </ul>
            <ul className="flex flex-wrap items-center gap-x-9 gap-y-2">
              {numbers.map(([n, label]) => (
                <li key={label}>
                  <span className="mr-1.5 font-mono text-fg tabular-nums">{formatCount(n)}</span>
                  {label}
                </li>
              ))}
              <li className="flex items-center">
                <span className={`mr-2 size-1.5 rounded-full ${today > 0 ? "bg-accent" : "bg-line-2"}`} />
                <span className="mr-1.5 font-mono text-fg tabular-nums">{formatCount(today)}</span>
                {today === 1 ? "merge today" : "merges today"}
              </li>
            </ul>
          </div>
        </section>
        <main className={`${PAGE} py-10 sm:py-12`}>
          <div className="grid gap-x-16 gap-y-12 xl:grid-cols-[minmax(0,1fr)_21rem]">
            <div className="min-w-0 space-y-12">
              {o.repos.length === 0 && pins.length === 0 && !(manager && !!profile) ? (
                <Empty>No repositories here yet.</Empty>
              ) : (
                <Pinned owner={o.name} repos={o.repos} pins={pins} onPins={setPins} manages={manager && !!profile} fallback={{ title: "Popular repositories", repos: top }} />
              )}
              {o.repos.length > 0 && <AllRepos owner={o.name} repos={o.repos} now={now} />}
            </div>
            <aside className="min-w-0 space-y-10">
              {people && people.count > 0 && <People owner={o.name} people={people} member={member} />}
              {affiliated.length > 0 && <AffiliatedOrgs owner={o.name} orgs={affiliated} manager={manager} />}
              {Object.keys(languages).length > 0 && (
                <section>
                  <h2 className={`${H2} mb-3.5`}>Languages</h2>
                  <Languages languages={languages} />
                </section>
              )}
              {latest.length > 0 && (
                <section>
                  <h2 className={`${H2} flex items-center gap-2.5`}>
                    {fresh(latest[0].at, now) && <span className="pulse-dot size-1.5 rounded-full bg-accent" />}
                    Latest landings
                  </h2>
                  <ol className="mt-5 border-l border-line">
                    {latest.map((l, i) => (
                      <li key={`${l.repo}@${l.id}`} className="relative pb-6 pl-6 last:pb-1">
                        <span className={`absolute top-[7px] -left-[3.5px] size-1.5 rounded-full ${i === 0 && fresh(l.at, now) ? "bg-accent" : "bg-line-2"}`} />
                        <Link href={`/${l.repo}/changeset/${l.id}`} className="block truncate text-[14px] leading-6 hover:underline">
                          {firstLine(l.message) || "(no message)"}
                        </Link>
                        <p className="mt-1.5 truncate font-mono text-[11.5px] text-subtle">
                          {l.repo.split("/")[1]} <Sep /> {l.author} <Sep /> {ago(l.at, now)}
                        </p>
                      </li>
                    ))}
                  </ol>
                </section>
              )}
            </aside>
          </div>
        </main>
      </KnownRepos.Provider>
    </Tips>
  );
}
