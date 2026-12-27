import { GitMerge } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { StarButton } from "@/components/repo/star";
import { codeApi, type Owner, type Repo } from "@/lib/code-api";
import { languageColor } from "@/lib/language-colors";
import { mainLanguage } from "@/lib/owner-page";
import { formatCount } from "@/lib/format-count";
import { noticeFailed } from "@/lib/notice";
import { useViewer } from "@/lib/viewer";

/** A choice among a few, in a row of them: a view, a window or a language. */
export const pill = (on: boolean) =>
  `flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2.5 text-[12.5px] outline-none transition-colors duration-150 focus-visible:bg-fg/[0.06] focus-visible:text-fg ${on ? "bg-fg/[0.08] font-medium text-fg" : "text-muted hover:bg-fg/[0.06] hover:text-fg"}`;

const FOLLOW =
  "flex h-7 shrink-0 items-center rounded-lg px-2.5 text-[12.5px] font-medium tracking-[-0.01em] outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/70";

/** Every follow button on the page: one person can be in the feed and beside it. */
const buttons = new Set<(owner: string, on: boolean) => void>();
const showFollow = (owner: string, on: boolean) => buttons.forEach((show) => show(owner, on));

/** Follow or unfollow someone from a list: each of their buttons flips at once and goes back if the API refuses. */
export function FollowToggle({ owner, following }: { owner: string; following: boolean }) {
  const viewer = useViewer();
  const [on, setOn] = useState(following);
  useEffect(() => setOn(following), [following]);
  useEffect(() => {
    const show = (who: string, now: boolean) => who === owner && setOn(now);
    buttons.add(show);
    return () => void buttons.delete(show);
  }, [owner]);
  if (viewer.status === "anonymous") {
    return (
      <Link href="/signin" className={`${FOLLOW} border border-line-2 hover:bg-panel-2`}>
        Follow
      </Link>
    );
  }
  if (viewer.status === "signed_in" && viewer.handle === owner) return null;
  const toggle = async () => {
    const was = on;
    showFollow(owner, !was);
    try {
      await (was ? codeApi.unfollow(owner) : codeApi.follow(owner));
    } catch (e) {
      showFollow(owner, was);
      noticeFailed(was ? "Couldn't unfollow them" : "Couldn't follow them", e);
    }
  };
  return (
    <button
      type="button"
      aria-pressed={on}
      onClick={toggle}
      disabled={viewer.status === "checking"}
      className={`${FOLLOW} ${on ? "border border-line-2 text-muted hover:bg-panel-2 hover:text-fg" : "bg-fg text-bg hover:bg-fg/85"}`}
    >
      {on ? "Following" : "Follow"}
    </button>
  );
}

/** A few people as overlapping portraits, each a link to them. */
export function Faces({ people, size = 22 }: { people: Owner[]; size?: number }) {
  return (
    <span className="flex shrink-0 items-start -space-x-1.5">
      {people.map((p) => (
        <Link key={p.name} href={`/${p.name}`} title={p.display_name || p.name} className="rounded-full ring-2 ring-bg outline-none transition-transform duration-150 hover:z-10 hover:-translate-y-px focus-visible:z-10 focus-visible:ring-accent/70">
          <Portrait name={p.name} size={size} org={p.kind === "org"} />
        </Link>
      ))}
    </span>
  );
}

/** A repo's facts in a line: its language in the language's colour and a month of landings. Its stars are on the star button beside it. */
export function RepoFacts({ repo: r, children }: { repo: Repo; children?: ReactNode }) {
  const lang = mainLanguage(r);
  const month = (r.stats.merges_daily ?? []).reduce((s, n) => s + n, 0);
  return (
    <p className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[12.5px] text-muted">
      {lang && (
        <span className="flex items-center gap-1.5">
          <i aria-hidden className="size-2.5 rounded-full" style={{ background: languageColor(lang) }} />
          {lang}
        </span>
      )}
      {month > 0 && (
        <span className="flex items-center gap-1" title="Landings in the last 30 days">
          <GitMerge className="size-3.5" />
          <span className="font-mono tabular-nums">{formatCount(month)}</span>
        </span>
      )}
      {children}
    </p>
  );
}

/** What an item or a list holds, as one panel of rows. */
export const ROWS = "divide-y divide-line rounded-xl border border-line bg-panel";

/** A repo as a row of a panel: its name, what it is, its facts, and the star. */
export function RepoRow({ repo: r }: { repo: Repo }) {
  return (
    <div className="flex items-start gap-4 px-4 py-3.5">
      <div className="min-w-0 flex-1">
        <h3 className="flex min-w-0 items-center gap-2">
          <Portrait name={r.owner} size={18} org={r.owner_kind === "org"} />
          <Link href={`/${r.full_name}`} className="min-w-0 truncate text-[14.5px] font-semibold tracking-[-0.02em] outline-none hover:underline focus-visible:underline">
            <span className="font-normal text-muted">{r.owner}/</span>
            {r.name}
          </Link>
        </h3>
        {r.description && <p className="mt-1.5 line-clamp-2 text-[13px] leading-relaxed text-pretty text-muted">{r.description}</p>}
        <div className="mt-2.5">
          <RepoFacts repo={r} />
        </div>
      </div>
      <StarButton repo={r} />
    </div>
  );
}

/** A person as a card inside a feed item or a list: who they are, and a way to follow them. */
export function PersonRow({ owner: p, following = false, children }: { owner: Owner; following?: boolean; children?: ReactNode }) {
  return (
    <div className="flex items-center gap-3">
      <Link href={`/${p.name}`} className="shrink-0 rounded-full outline-none focus-visible:ring-2 focus-visible:ring-accent/70">
        <Portrait name={p.name} size={36} org={p.kind === "org"} />
      </Link>
      <div className="min-w-0 flex-1">
        <Link href={`/${p.name}`} className="block truncate text-[13.5px] font-medium tracking-[-0.01em] outline-none hover:underline focus-visible:underline">
          {p.display_name || p.name}
        </Link>
        <p className="truncate text-[12px] text-muted">{children ?? <span className="font-mono">@{p.name}</span>}</p>
      </div>
      {p.kind !== "org" && <FollowToggle owner={p.name} following={following} />}
    </div>
  );
}

/** A side panel's heading. */
export function RailTitle({ children, more }: { children: ReactNode; more?: ReactNode }) {
  return (
    <div className="mb-3 flex items-baseline justify-between gap-3">
      <h2 className="text-[13px] font-semibold tracking-[-0.01em]">{children}</h2>
      {more}
    </div>
  );
}
