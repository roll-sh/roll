import type { ReactNode } from "react";
import { GitMerge, TrendingUp, Users } from "lucide-react";
import { Link } from "@/components/link";
import { Topic } from "@/components/owner/topic";
import { Sparkline } from "@/components/repo/meta";
import { StarButton } from "@/components/repo/star";
import { feedHref, gained, WINDOW_LABEL, WINDOW_WORDS, WINDOWS, type FeedView, type Place, type Trending, type TrendingPeople, type TrendingRepo } from "@/lib/feed-api";
import type { Repo } from "@/lib/code-api";
import { languageColor } from "@/lib/language-colors";
import { mainLanguage } from "@/lib/owner-page";
import { formatCount } from "@/lib/format-count";
import { Skeleton } from "@/components/loading";
import { Faces, PersonRow, pill, RailTitle, RepoFacts, RepoRow, ROWS } from "./shared";

/** Today, this week or this month: each the same page over another window. */
export function WindowPicker({ view, place }: { view: FeedView; place: Place }) {
  return (
    <nav aria-label="Window" className="flex gap-1">
      {WINDOWS.map((w) => (
        <Link key={w} href={feedHref({ ...view, window: w }, place)} aria-current={w === view.window ? "page" : undefined} className={pill(w === view.window)} resetScroll={false}>
          {WINDOW_LABEL[w]}
        </Link>
      ))}
    </nav>
  );
}

/** Every language, or one of the languages the list has, each with its colour. */
function Languages({ view, languages, place }: { view: FeedView; languages: string[]; place: Place }) {
  const shown = view.language && !languages.includes(view.language) ? [view.language, ...languages] : languages;
  if (shown.length < 2 && !view.language) return null;
  return (
    <nav aria-label="Language" className="flex flex-wrap gap-1">
      <Link href={feedHref({ ...view, language: "" }, place)} aria-current={view.language ? undefined : "page"} className={pill(!view.language)} resetScroll={false}>
        Every language
      </Link>
      {shown.slice(0, 8).map((l) => (
        <Link key={l} href={feedHref({ ...view, language: l }, place)} aria-current={l === view.language ? "page" : undefined} className={pill(l === view.language)} resetScroll={false}>
          <i aria-hidden className="size-2 rounded-full" style={{ background: languageColor(l) }} />
          {l}
        </Link>
      ))}
    </nav>
  );
}

/** What a page of trending says above its list, with the window to its right. */
export function TrendingHead({ title, lead, view, place }: { title: string; lead: string; view: FeedView; place: Place }) {
  return (
    <div className="flex flex-wrap items-end justify-between gap-x-6 gap-y-4">
      <div>
        <h1 className="text-[26px] leading-tight font-semibold tracking-[-0.045em]">{title}</h1>
        <p className="mt-1.5 text-[14px] text-muted">{lead}</p>
      </div>
      <WindowPicker view={view} place={place} />
    </div>
  );
}

function Row({ item: t, view }: { item: TrendingRepo; view: FeedView }) {
  const r = t.repo;
  const lang = mainLanguage(r);
  return (
    <li className="flex items-start gap-4 border-b border-line py-6 sm:gap-5">
      <span aria-hidden className="w-7 shrink-0 pt-[3px] text-right font-mono text-[15px] text-subtle tabular-nums">
        {t.rank}
      </span>
      <div className="min-w-0 flex-1">
        <h3 className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
          <Link
            href={`/${r.full_name}`}
            className="min-w-0 truncate text-[19px] leading-tight font-semibold tracking-[-0.03em] text-accent underline-offset-[3px] outline-none hover:underline focus-visible:underline"
          >
            <span className="font-normal">{r.owner}/</span>
            {r.name}
          </Link>
        </h3>
        {r.description && <p className="mt-1.5 max-w-[72ch] text-[14px] leading-relaxed text-pretty text-muted">{r.description}</p>}
        {(r.topics?.length ?? 0) > 0 && (
          <div className="mt-3 flex flex-wrap gap-1.5">
            {r.topics?.slice(0, 5).map((topic) => (
              <Topic key={topic} owner={r.owner} topic={topic} />
            ))}
          </div>
        )}
        <div className="mt-3">
          <RepoFacts repo={r}>
            {t.stars_gained > 0 && (
              <span className="flex items-center gap-1 text-fg" title={`Stars gained ${WINDOW_WORDS[view.window]}`}>
                <TrendingUp className="size-3.5" />
                <span className="font-mono tabular-nums">{gained(t.stars_gained)}</span>
                <span className="text-muted">{WINDOW_WORDS[view.window]}</span>
              </span>
            )}
            {t.people.length > 0 && (
              <span className="flex items-center gap-2">
                <Faces people={t.people} size={18} />
                <span>
                  {t.contributors} {t.contributors === 1 ? "person" : "people"} landing
                </span>
              </span>
            )}
          </RepoFacts>
        </div>
      </div>
      <div className="flex shrink-0 flex-col items-end gap-4">
        <StarButton repo={r} />
        {t.daily.length > 1 && t.stars_gained > 0 && (
          <span className="max-sm:hidden" style={{ color: lang ? languageColor(lang) : undefined }}>
            <Sparkline values={t.daily} width={156} height={28} label={`Stars gained ${WINDOW_WORDS[view.window]}`} />
          </span>
        )}
      </div>
    </li>
  );
}

/** Nothing listed: no feed on this roll, or nothing moved in this window. */
function Quiet({ children }: { children: string }) {
  return <p className="border-y border-line py-14 text-center text-[13.5px] text-muted">{children}</p>;
}

/** The repositories gaining attention fastest, ranked, with the window and the language to narrow them. */
export function TrendingRepos({ trending, view, place }: { trending: Trending | null; view: FeedView; place: Place }) {
  return (
    <section className="flex flex-col gap-5">
      {place === "public" && <TrendingHead title="Trending" lead={`The repositories gaining stars fastest ${WINDOW_WORDS[view.window]}.`} view={view} place={place} />}
      {trending && (
        <div className="empty:hidden">
          <Languages view={view} languages={trending.languages} place={place} />
        </div>
      )}
      <div className="empty:hidden">
        {!trending ? (
          <Quiet>Trending can&apos;t be read right now.</Quiet>
        ) : trending.items.length === 0 ? (
          !trending.recent.length && <Quiet>{view.language ? `Nothing in ${view.language} is trending ${WINDOW_WORDS[view.window]}.` : `Nothing is trending ${WINDOW_WORDS[view.window]} yet.`}</Quiet>
        ) : (
          <ol className="border-t border-line">
            {trending.items.map((t) => (
              <Row key={t.repo.id} item={t} view={view} />
            ))}
          </ol>
        )}
      </div>
      {trending && trending.recent.length > 0 && (
        <section className={trending.items.length ? "mt-5" : place === "public" ? "mt-4" : ""}>
          <h2 className="text-[15px] font-semibold tracking-[-0.02em]">New and recently active</h2>
          <p className="mt-1 mb-3.5 text-[13px] text-muted">{trending.items.length ? "Not trending, but someone's working on them." : `Too few stars ${WINDOW_WORDS[view.window]} to say what's trending. These are being worked on.`}</p>
          <div className={ROWS}>
            {trending.recent.map((r) => (
              <RepoRow key={r.id} repo={r} />
            ))}
          </div>
        </section>
      )}
    </section>
  );
}

/** The people gaining followers fastest, with what they landed and the repo behind it. */
export function TrendingPeopleList({ people, view, place }: { people: TrendingPeople | null; view: FeedView; place: Place }) {
  return (
    <section>
      {place === "public" && <TrendingHead title="People" lead={`Who's gaining followers fastest ${WINDOW_WORDS[view.window]}.`} view={view} place={place} />}
      <div className={place === "public" ? "mt-6" : ""}>
        {!people ? (
          <Quiet>This list can&apos;t be read right now.</Quiet>
        ) : people.items.length === 0 ? (
          <Quiet>{`Nobody is trending ${WINDOW_WORDS[view.window]} yet.`}</Quiet>
        ) : (
          <ol className="border-t border-line">
            {people.items.map((p) => (
              <li key={p.owner.name} className="flex items-start gap-4 border-b border-line py-5 sm:gap-5">
                <span aria-hidden className="w-7 shrink-0 pt-2 text-right font-mono text-[15px] text-subtle tabular-nums">
                  {p.rank}
                </span>
                <div className="min-w-0 flex-1">
                  <PersonRow owner={p.owner} following={p.viewer_follows} />
                  {p.owner.bio && <p className="mt-2.5 max-w-[68ch] text-[13.5px] leading-relaxed text-pretty text-muted">{p.owner.bio}</p>}
                  <p className="mt-3 flex flex-wrap items-center gap-x-4 gap-y-1 text-[12.5px] text-muted">
                    {p.followers_gained > 0 && (
                      <span className="flex items-center gap-1 text-fg" title={`Followers gained ${WINDOW_WORDS[view.window]}`}>
                        <Users className="size-3.5" />
                        <span className="font-mono tabular-nums">{gained(p.followers_gained)}</span>
                        <span className="text-muted">{WINDOW_WORDS[view.window]}</span>
                      </span>
                    )}
                    {p.landings > 0 && (
                      <span className="flex items-center gap-1" title={`Landings ${WINDOW_WORDS[view.window]}`}>
                        <GitMerge className="size-3.5" />
                        <span className="font-mono tabular-nums">{formatCount(p.landings)}</span>
                      </span>
                    )}
                    {p.repo && (
                      <Link href={`/${p.repo.full_name}`} className="min-w-0 truncate font-mono text-[12px] outline-none hover:text-fg focus-visible:text-fg">
                        {p.repo.full_name}
                      </Link>
                    )}
                  </p>
                </div>
              </li>
            ))}
          </ol>
        )}
      </div>
    </section>
  );
}

/** A repo in a side panel's list: its name, and `children` as the line under it. */
function ShortRow({ repo, rank, children }: { repo: Repo; rank?: number; children: ReactNode }) {
  return (
    <li className="flex items-baseline gap-3">
      {rank !== undefined && (
        <span aria-hidden className="w-4 shrink-0 text-right font-mono text-[12px] text-subtle tabular-nums">
          {rank}
        </span>
      )}
      <div className="min-w-0 flex-1">
        <Link href={`/${repo.full_name}`} title={repo.full_name} className="block truncate text-[13.5px] font-medium tracking-[-0.01em] outline-none hover:underline focus-visible:underline">
          <span className="font-normal text-muted">{repo.owner}/</span>
          {repo.name}
        </Link>
        <p className="mt-0.5 truncate text-[12px] text-muted">{children}</p>
      </div>
    </li>
  );
}

/** The top of trending in a side panel, or what's new and active while there's nothing to rank. */
export function MovingRail({ trending, place }: { trending: Trending; place: Place }) {
  const { items, recent, window } = trending;
  if (!items.length && !recent.length) return null;
  return (
    <section>
      <RailTitle
        more={
          <Link href={feedHref({ tab: "trending", window, language: "" }, place)} className="text-[12px] text-muted outline-none hover:text-fg focus-visible:text-fg">
            See all
          </Link>
        }
      >
        {items.length ? `Trending ${WINDOW_WORDS[window]}` : "New and recently active"}
      </RailTitle>
      <ol className="space-y-3.5">
        {items.length
          ? items.slice(0, 5).map((t) => (
              <ShortRow key={t.repo.id} repo={t.repo} rank={t.rank}>
                {t.stars_gained > 0 ? (
                  <>
                    <span className="font-mono text-fg tabular-nums">{gained(t.stars_gained)}</span> {t.stars_gained === 1 ? "star" : "stars"}
                  </>
                ) : (
                  `${t.contributors} ${t.contributors === 1 ? "person" : "people"} landing`
                )}
                {mainLanguage(t.repo) ? ` · ${mainLanguage(t.repo)}` : ""}
              </ShortRow>
            ))
          : recent.slice(0, 5).map((r) => (
              <ShortRow key={r.id} repo={r}>
                {r.description || mainLanguage(r) || "No description"}
              </ShortRow>
            ))}
      </ol>
    </section>
  );
}

/** The shape of a list here while it's read for the first time. */
export function FeedSkeleton({ label }: { label: string }) {
  return (
    <div role="status" aria-label={label} className="skeleton-in border-t border-line">
      {[46, 34, 52, 40].map((w) => (
        <div key={w} className="flex gap-3.5 border-b border-line py-5">
          <Skeleton className="size-9 shrink-0 rounded-full" />
          <div className="min-w-0 flex-1 space-y-3 pt-1.5">
            <Skeleton className="h-3" style={{ width: `${w}%` }} />
            <Skeleton className="h-16 rounded-xl opacity-60" />
          </div>
        </div>
      ))}
    </div>
  );
}
