import { GitMerge, GitPullRequest, Sparkles, Star, UserPlus, X, type LucideIcon } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { Connecting } from "@/components/loading";
import type { Owner, Repo } from "@/lib/code-api";
import { happened, names, personReason, reasonText, viewerFeed, type Feed, type FeedItem, type FeedKind, type Suggestions } from "@/lib/feed-api";
import { ago } from "@/lib/time";
import { noticeFailed } from "@/lib/notice";
import { Faces, PersonRow, RailTitle, RepoCard } from "./shared";

const KIND: Record<FeedKind, LucideIcon> = { starred: Star, created: Sparkles, opened: GitPullRequest, landed: GitMerge, followed: UserPlus, suggested: Sparkles };

const NAME = "font-medium text-fg outline-none hover:underline focus-visible:underline";

/** Who did it, as links: "ada", "ada and grace", "ada, grace and 2 others". */
function Who({ people }: { people: Owner[] }) {
  const [a, b, ...rest] = people;
  const link = (p: Owner) => (
    <Link href={`/${p.name}`} className={NAME}>
      {p.display_name || p.name}
    </Link>
  );
  if (!a) return null;
  if (!b) return link(a);
  if (rest.length === 0)
    return (
      <>
        {link(a)} and {link(b)}
      </>
    );
  return (
    <>
      {link(a)}, {link(b)} and <span title={names(rest)}>{rest.length} {rest.length === 1 ? "other" : "others"}</span>
    </>
  );
}

/** One thing that happened: who and what in a line, what it's about under it, and why it's here. */
function Item({ item, now, onHide }: { item: FeedItem; now: number; onHide: (item: FeedItem) => void }) {
  const { verb, named } = happened(item);
  const Icon = KIND[item.kind];
  const repo: Repo | undefined = item.repos[0];
  const target: Owner | undefined = item.owners[0];
  // What "Not interested" stops: the repo it's about, or the person it's from.
  const hides = item.kind === "followed" ? target?.name : repo?.full_name;
  return (
    <li className="group/item relative flex gap-3.5 border-b border-line py-5">
      <div className="flex w-9 shrink-0 justify-center pt-0.5">
        {item.actors.length === 1 ? (
          <Link href={`/${item.actors[0].name}`} className="rounded-full outline-none focus-visible:ring-2 focus-visible:ring-accent/70">
            <Portrait name={item.actors[0].name} size={36} org={item.actors[0].kind === "org"} />
          </Link>
        ) : item.actors.length > 1 ? (
          <Faces people={item.actors.slice(0, 2)} size={21} />
        ) : (
          <span className="grid size-9 place-items-center rounded-full border border-line bg-panel text-muted">
            <Icon className="size-4" />
          </span>
        )}
      </div>
      <div className="min-w-0 flex-1">
        <p className="pr-8 text-[13.5px] leading-relaxed text-muted">
          <Who people={item.actors} /> {verb}{" "}
          {named && item.kind === "followed" && target && (
            <Link href={`/${target.name}`} className={NAME}>
              {target.display_name || target.name}
            </Link>
          )}
          {named && item.kind !== "followed" && repo && (
            <Link href={`/${repo.full_name}`} className={NAME}>
              {repo.full_name}
            </Link>
          )}
          {item.kind !== "suggested" && <span className="text-subtle"> · {ago(item.at, now)}</span>}
        </p>
        {item.kind === "followed" ? (
          <div className="mt-3 space-y-3 rounded-xl border border-line bg-panel px-4 py-3.5">
            {item.owners.map((o) => (
              <PersonRow key={o.name} owner={o}>
                {o.bio}
              </PersonRow>
            ))}
          </div>
        ) : (
          <div className="mt-3 space-y-2">
            {item.repos.map((r) => (
              <RepoCard key={r.id} repo={r} />
            ))}
          </div>
        )}
        <p className="mt-2.5 text-[12px] text-subtle">{reasonText(item.reason)}</p>
      </div>
      {hides && (
        <button
          type="button"
          onClick={() => onHide(item)}
          aria-label="Not interested"
          title="Not interested"
          className="absolute top-4 right-0 grid size-7 place-items-center rounded-md text-subtle opacity-0 outline-none transition-[opacity,background-color,color] duration-150 group-hover/item:opacity-100 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg focus-visible:opacity-100 max-md:opacity-100"
        >
          <X className="size-3.5" />
        </button>
      )}
    </li>
  );
}

/**
 * A person's feed: what the people they follow did, what's moving in the repos they star, and
 * what they might want next, ranked by the API (docs/code/feed.md) and read in their browser.
 * "Not interested" takes an item out at once and tells the API to keep it out.
 */
export function ForYou({ now }: { now: number }) {
  const [feed, setFeed] = useState<Feed | null>();
  const [more, setMore] = useState(false);
  useEffect(() => {
    let live = true;
    viewerFeed.feed().then(
      (f) => live && setFeed(f),
      () => live && setFeed(null),
    );
    return () => {
      live = false;
    };
  }, []);
  const next = async () => {
    if (!feed?.next || more) return;
    setMore(true);
    try {
      const page = await viewerFeed.feed(feed.next);
      setFeed({ ...page, items: [...feed.items, ...page.items] });
    } catch {
      // The button stays: another press asks again.
    } finally {
      setMore(false);
    }
  };
  const hide = useCallback((item: FeedItem) => {
    let at = -1;
    setFeed((f) => {
      if (!f) return f;
      at = f.items.findIndex((i) => i.id === item.id);
      return { ...f, items: f.items.filter((i) => i.id !== item.id) };
    });
    const what = item.kind === "followed" ? item.owners[0] && { owner: item.owners[0].name } : item.repos[0] && { repo: item.repos[0].full_name };
    // A hide that didn't take puts the item back where it was, and says so.
    if (what)
      viewerFeed.hide(what).catch((e) => {
        setFeed((f) => (f && !f.items.some((i) => i.id === item.id) ? { ...f, items: [...f.items.slice(0, Math.max(0, at)), item, ...f.items.slice(Math.max(0, at))] } : f));
        noticeFailed("Couldn't hide it", e);
      });
  }, []);

  return (
    <section>
      <h1 className="text-[26px] leading-tight font-semibold tracking-[-0.045em]">For you</h1>
      <p className="mt-1.5 text-[14px] text-muted">From the people you follow and the repositories you star.</p>
      <div className="mt-6">
        {feed === undefined ? (
          <div className="border-t border-line pt-6">
            <Connecting shape="lines" rows={4} label="Loading your feed…" />
          </div>
        ) : feed === null ? (
          <p className="border-y border-line py-14 text-center text-[13.5px] text-muted">Your feed can&apos;t be read right now.</p>
        ) : (
          <>
            {feed.cold && (
              <p className="mb-1 rounded-xl border border-line bg-panel px-4 py-3 text-[13px] leading-relaxed text-muted">
                Follow people and star repositories and this becomes yours. Until then, here&apos;s what&apos;s moving on roll.
              </p>
            )}
            {feed.items.length === 0 ? (
              <p className="border-y border-line py-14 text-center text-[13.5px] text-muted">Nothing new. It fills as the people you follow land, star and open pull requests.</p>
            ) : (
              <ul className="border-t border-line">
                {feed.items.map((i) => (
                  <Item key={i.id} item={i} now={now} onHide={hide} />
                ))}
              </ul>
            )}
            {feed.next && (
              <button
                type="button"
                onClick={next}
                disabled={more}
                className="mt-5 flex h-9 w-full items-center justify-center rounded-lg border border-line text-[13px] text-muted outline-none transition-colors duration-150 hover:border-line-2 hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50"
              >
                {more ? <span className="shimmer">Loading…</span> : "Show more"}
              </button>
            )}
          </>
        )}
      </div>
    </section>
  );
}

/** Who a person might follow next, in the side panel: read in their browser, and absent when there's nobody. */
export function SuggestedPeople() {
  const [found, setFound] = useState<Suggestions | null>(null);
  useEffect(() => {
    let live = true;
    viewerFeed.suggestions().then(
      (s) => live && setFound(s),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, []);
  if (!found?.people.length) return null;
  return (
    <section>
      <RailTitle>Who to follow</RailTitle>
      <div className="space-y-3.5">
        {found.people.map((p) => (
          <PersonRow key={p.owner.name} owner={p.owner}>
            {personReason(p.reason)}
          </PersonRow>
        ))}
      </div>
    </section>
  );
}
