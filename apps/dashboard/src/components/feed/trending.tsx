import { GitMerge, TrendingUp, Users } from "lucide-react";
import { Link } from "@/components/link";
import { Topic } from "@/components/owner/owner-repos";
import { Sparkline } from "@/components/repo/meta";
import { StarButton } from "@/components/repo/star";
import { feedHref, gained, WINDOW_LABEL, WINDOW_WORDS, WINDOWS, type FeedView, type Trending, type TrendingPeople, type TrendingRepo } from "@/lib/feed-api";
import { languageColor } from "@/lib/language-colors";
import { mainLanguage } from "@/lib/owner-page";
import { formatCount } from "@/lib/format-count";
import { Faces, PersonRow, RepoFacts } from "./shared";

const PILL = "flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2.5 text-[12.5px] outline-none transition-colors duration-150 focus-visible:bg-fg/[0.06] focus-visible:text-fg";
const pill = (on: boolean) => `${PILL} ${on ? "bg-fg/[0.08] font-medium text-fg" : "text-muted hover:bg-fg/[0.06] hover:text-fg"}`;

/** Today, this week or this month: each the same page over another window. */
export function WindowPicker({ view, signedIn }: { view: FeedView; signedIn: boolean }) {
  return (
    <nav aria-label="Window" className="flex gap-1">
      {WINDOWS.map((w) => (
        <Link key={w} href={feedHref({ ...view, window: w }, signedIn)} aria-current={w === view.window ? "page" : undefined} className={pill(w === view.window)} resetScroll={false}>
          {WINDOW_LABEL[w]}
        </Link>
      ))}
    </nav>
  );
}

/** Every language, or one of the languages the list has, each with its colour. */
function Languages({ view, languages, signedIn }: { view: FeedView; languages: string[]; signedIn: boolean }) {
  const shown = view.language && !languages.includes(view.language) ? [view.language, ...languages] : languages;
  if (shown.length < 2 && !view.language) return null;
  return (
    <nav aria-label="Language" className="flex flex-wrap gap-1">
      <Link href={feedHref({ ...view, language: "" }, signedIn)} aria-current={view.language ? undefined : "page"} className={pill(!view.language)} resetScroll={false}>
        Every language
      </Link>
      {shown.slice(0, 8).map((l) => (
        <Link key={l} href={feedHref({ ...view, language: l }, signedIn)} aria-current={l === view.language ? "page" : undefined} className={pill(l === view.language)} resetScroll={false}>
          <i aria-hidden className="size-2 rounded-full" style={{ background: languageColor(l) }} />
          {l}
        </Link>
      ))}
    </nav>
  );
}

/** What a page of trending says above its list, with the window to its right. */
export function TrendingHead({ title, lead, view, signedIn }: { title: string; lead: string; view: FeedView; signedIn: boolean }) {
  return (
    <div className="flex flex-wrap items-end justify-between gap-x-6 gap-y-4">
      <div>
        <h1 className="text-[26px] leading-tight font-semibold tracking-[-0.045em]">{title}</h1>
        <p className="mt-1.5 text-[14px] text-muted">{lead}</p>
      </div>
      <WindowPicker view={view} signedIn={signedIn} />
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
            <span className="flex items-center gap-1 text-fg" title={`Stars gained ${WINDOW_WORDS[view.window]}`}>
              <TrendingUp className="size-3.5" />
              <span className="font-mono tabular-nums">{gained(t.stars_gained)}</span>
              <span className="text-muted">{WINDOW_WORDS[view.window]}</span>
            </span>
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
export function TrendingRepos({ trending, view, signedIn }: { trending: Trending | null; view: FeedView; signedIn: boolean }) {
  return (
    <section>
      <TrendingHead title="Trending" lead={`The repositories gaining stars fastest ${WINDOW_WORDS[view.window]}.`} view={view} signedIn={signedIn} />
      {trending && (
        <div className="mt-5">
          <Languages view={view} languages={trending.languages} signedIn={signedIn} />
        </div>
      )}
      <div className="mt-5">
        {!trending ? (
          <Quiet>Trending can&apos;t be read right now.</Quiet>
        ) : trending.items.length === 0 ? (
          <Quiet>{view.language ? `Nothing in ${view.language} is trending ${WINDOW_WORDS[view.window]}.` : `Nothing is trending ${WINDOW_WORDS[view.window]} yet.`}</Quiet>
        ) : (
          <ol className="border-t border-line">
            {trending.items.map((t) => (
              <Row key={t.repo.id} item={t} view={view} />
            ))}
          </ol>
        )}
      </div>
    </section>
  );
}

/** The people gaining followers fastest, with what they landed and the repo behind it. */
export function TrendingPeopleList({ people, view, signedIn }: { people: TrendingPeople | null; view: FeedView; signedIn: boolean }) {
  return (
    <section>
      <TrendingHead title="People" lead={`Who's gaining followers fastest ${WINDOW_WORDS[view.window]}.`} view={view} signedIn={signedIn} />
      <div className="mt-6">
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
                    <span className="flex items-center gap-1 text-fg" title={`Followers gained ${WINDOW_WORDS[view.window]}`}>
                      <Users className="size-3.5" />
                      <span className="font-mono tabular-nums">{gained(p.followers_gained)}</span>
                      <span className="text-muted">{WINDOW_WORDS[view.window]}</span>
                    </span>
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

/** The top of trending in a side panel, each a link to the repo. */
export function TrendingShort({ trending, view }: { trending: Trending; view: FeedView }) {
  return (
    <ol className="space-y-3.5">
      {trending.items.slice(0, 5).map((t) => (
        <li key={t.repo.id} className="flex items-baseline gap-3">
          <span aria-hidden className="w-4 shrink-0 text-right font-mono text-[12px] text-subtle tabular-nums">
            {t.rank}
          </span>
          <div className="min-w-0 flex-1">
            <Link href={`/${t.repo.full_name}`} className="block truncate text-[13.5px] font-medium tracking-[-0.01em] outline-none hover:underline focus-visible:underline">
              <span className="font-normal text-muted">{t.repo.owner}/</span>
              {t.repo.name}
            </Link>
            <p className="mt-0.5 truncate text-[12px] text-muted">
              <span className="font-mono text-fg tabular-nums">{gained(t.stars_gained)}</span> {WINDOW_WORDS[view.window]}
              {mainLanguage(t.repo) ? ` · ${mainLanguage(t.repo)}` : ""}
            </p>
          </div>
        </li>
      ))}
    </ol>
  );
}
