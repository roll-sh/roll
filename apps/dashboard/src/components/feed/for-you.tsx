import { Compass, FolderGit2, GitMerge, GitPullRequest, Star, Tag, UserPlus, X, type LucideIcon } from "lucide-react";
import { useState } from "react";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { changeHref, releaseHref } from "@/components/repo/paths";
import type { Owner, Repo } from "@/lib/code-api";
import { FEED_PATH, feedAfter, happened, hideFromFeed, hides, names, personReason, SUGGESTIONS_PATH, when, why, withPage, type Feed, type FeedItem, type FeedKind, type Suggestions } from "@/lib/feed-api";
import { isNo, setKnown, useKnown } from "@/lib/known";
import { noticeFailed } from "@/lib/notice";
import { Faces, PersonRow, RailTitle, RepoRow, ROWS } from "./shared";
import { FeedSkeleton } from "./trending";

const KIND: Record<FeedKind, LucideIcon> = { starred: Star, created: FolderGit2, opened: GitPullRequest, landed: GitMerge, released: Tag, followed: UserPlus, suggested: Compass };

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

/** What an item is about: the pull requests or the release by name, the repos, or the people. */
function About({ item }: { item: FeedItem }) {
  const repo: Repo | undefined = item.repos[0];
  const row = "flex min-h-10 items-center gap-2.5 px-4 py-2 text-[13px] outline-none transition-colors duration-150 first:rounded-t-xl last:rounded-b-xl hover:bg-fg/[0.03] focus-visible:bg-fg/[0.05]";
  if (repo && item.changes.length > 0) {
    const Icon = KIND[item.kind];
    return (
      <div className={ROWS}>
        {item.changes.map((c) => (
          <Link key={c.number} href={changeHref(repo.full_name, c.number)} className={row}>
            <Icon className="size-3.5 shrink-0 text-muted" strokeWidth={1.5} />
            <span title={c.title} className="min-w-0 truncate">
              {c.title}
            </span>
            <span className="shrink-0 font-mono text-[12px] text-subtle">#{c.number}</span>
          </Link>
        ))}
      </div>
    );
  }
  if (repo && item.release) {
    return (
      <div className={ROWS}>
        <Link href={releaseHref(repo.full_name, item.release.tag)} className={row}>
          <Tag className="size-3.5 shrink-0 text-muted" strokeWidth={1.5} />
          <span className="min-w-0 truncate font-medium">{item.release.name || item.release.tag}</span>
          {item.release.name && item.release.name !== item.release.tag && <span className="shrink-0 font-mono text-[12px] text-subtle">{item.release.tag}</span>}
        </Link>
      </div>
    );
  }
  const shown = item.kind === "followed" ? item.owners.length : item.repos.length;
  const several = item.kind !== "opened" && item.kind !== "landed";
  return (
    <>
      <div className={ROWS}>
        {item.repos.map((r) => (
          <RepoRow key={r.id} repo={r} />
        ))}
        {item.owners.map((o) => (
          <div key={o.name} className="px-4 py-3">
            <PersonRow owner={o}>{o.bio}</PersonRow>
          </div>
        ))}
      </div>
      {several && item.count > shown && <p className="mt-2 text-[12px] text-subtle">and {item.count - shown} more</p>}
    </>
  );
}

/** One thing that happened: who and what in a line, what it's about under it, and why it's here when the line doesn't say. */
function Item({ item, now, onHide }: { item: FeedItem; now: number; onHide: (item: FeedItem) => void }) {
  const { verb, named } = happened(item);
  const Icon = KIND[item.kind];
  const target = item.kind === "followed" ? item.owners[0] : item.repos[0];
  const reason = why(item);
  return (
    <li className="group/item relative flex gap-3.5 border-b border-line py-5">
      <div className="flex w-9 shrink-0 items-start justify-center pt-0.5">
        {item.actors.length === 1 ? (
          <Link href={`/${item.actors[0].name}`} aria-label={item.actors[0].display_name || item.actors[0].name} className="h-9 rounded-full outline-none focus-visible:ring-2 focus-visible:ring-accent/70">
            <Portrait name={item.actors[0].name} size={36} org={item.actors[0].kind === "org"} />
          </Link>
        ) : item.actors.length > 1 ? (
          <span className="pt-1.5">
            <Faces people={item.actors.slice(0, 2)} size={21} />
          </span>
        ) : (
          <span aria-hidden className="grid size-9 place-items-center rounded-full border border-line bg-panel text-muted">
            <Icon className="size-4" strokeWidth={1.5} />
          </span>
        )}
      </div>
      <div className="min-w-0 flex-1">
        <p className="pt-1.5 pr-8 text-[13.5px] leading-relaxed [overflow-wrap:anywhere] text-muted">
          <Who people={item.actors} /> {verb}{" "}
          {named && target && (
            <Link href={`/${"full_name" in target ? target.full_name : target.name}`} className={NAME}>
              {"full_name" in target ? target.full_name : target.display_name || target.name}
            </Link>
          )}
          {item.kind !== "suggested" && <span className="whitespace-nowrap text-subtle"> · {when(item, now)}</span>}
        </p>
        <div className="mt-2.5">
          <About item={item} />
        </div>
        {reason && <p className="mt-2.5 text-[12px] text-subtle">{reason}</p>}
      </div>
      <button
        type="button"
        onClick={() => onHide(item)}
        aria-label="Not interested"
        title="Not interested"
        className="absolute top-5 right-0 grid size-7 place-items-center rounded-md text-subtle opacity-0 outline-none transition-[opacity,background-color,color] duration-150 group-hover/item:opacity-100 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg focus-visible:opacity-100 max-md:opacity-100"
      >
        <X className="size-3.5" />
      </button>
    </li>
  );
}

const Note = ({ children }: { children: string }) => <p className="border-y border-line py-14 text-center text-[13.5px] text-balance text-muted">{children}</p>;

/**
 * A person's feed: what the people they follow did, what's moving in the repos they star, and what
 * they might want next, ranked by the API (docs/code/feed.md). "Not interested" takes an item out
 * at once and tells the API to keep what it's about out.
 */
export function ForYou({ now }: { now: number }) {
  const first = useKnown<Feed>(FEED_PATH, { person: true });
  // The pages read so far. Once there's a second one the list is its own: a new first page would move what's being read.
  const [read, setRead] = useState<Feed | null>(null);
  const [more, setMore] = useState(false);
  const feed = read ?? first.value;
  const change = (to: (f: Feed) => Feed) => {
    setKnown<Feed>(FEED_PATH, to);
    setRead((f) => f && to(f));
  };
  const next = async () => {
    if (!feed?.next || more) return;
    setMore(true);
    try {
      setRead(withPage(feed, await feedAfter(feed.next)));
    } catch (e) {
      // The button stays: another press asks again.
      noticeFailed("Couldn't load more", e);
    } finally {
      setMore(false);
    }
  };
  const hide = (item: FeedItem) => {
    const at = feed?.items.findIndex((i) => i.id === item.id) ?? 0;
    change((f) => ({ ...f, items: f.items.filter((i) => i.id !== item.id) }));
    // A hide that didn't take puts the item back where it was, and says so.
    Promise.all(hides(item).map(hideFromFeed)).catch((e) => {
      change((f) => (f.items.some((i) => i.id === item.id) ? f : { ...f, items: [...f.items.slice(0, at), item, ...f.items.slice(at)] }));
      noticeFailed("Couldn't hide it", e);
    });
  };

  if (!feed) {
    if (!first.error) return <FeedSkeleton label="Loading your feed…" />;
    return <Note>{isNo(first.error) ? "A feed is a person's own. Sign in as yourself to see yours." : "Your feed can't be read right now."}</Note>;
  }
  return (
    <>
      {feed.cold && <p className="mb-5 rounded-xl border border-line bg-panel px-4 py-3 text-[13px] leading-relaxed text-muted">Follow people and star repositories to see what they do here. Until then, these are worth a look.</p>}
      {feed.items.length === 0 ? (
        <Note>Nothing new. It fills as the people you follow land, star and open pull requests.</Note>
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
  );
}

/** Who a person might follow next: nothing when there's nobody, or it can't be said. */
export function SuggestedPeople() {
  const found = useKnown<Suggestions>(SUGGESTIONS_PATH, { person: true }).value;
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
