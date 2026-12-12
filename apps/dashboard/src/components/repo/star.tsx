import { noticeFailed } from "@/lib/notice";
import { useSigninHref } from "@/lib/signin-href";
import { Star } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { HoverCard } from "@/components/hover";
import { People, quiet } from "@/components/owner/follow";
import { codeApi, type Repo } from "@/lib/code-api";
import { useViewer } from "@/lib/viewer";

const BUTTON =
  "flex h-7 shrink-0 items-center gap-1.5 rounded-lg border border-line-2 px-2.5 text-[12.5px] font-medium tracking-[-0.01em] outline-none transition-colors duration-150 hover:bg-panel-2 focus-visible:ring-2 focus-visible:ring-accent/70";

/** A star, filled in its yellow once given. */
export function StarMark({ on, className = "size-3.5" }: { on: boolean; className?: string }) {
  return <Star className={className} style={on ? { color: "var(--star)", fill: "var(--star)" } : undefined} />;
}

/**
 * Star a repo, and how many have. It shows at once and goes back if the API says no; someone
 * signed out is sent to sign in. The count is the split button's other half (GitHub's): who
 * starred it, read when it opens, as a profile's followers are. Nothing for a repo whose answer
 * carries no stars (an older API).
 */
export function StarButton({ repo }: { repo: Repo }) {
  const viewer = useViewer();
  const signin = useSigninHref();
  const [star, setStar] = useState({ on: repo.viewer_starred ?? false, count: repo.stars_count ?? 0 });
  // The page is read again as the viewer once the browser knows them: that answer says whether they starred it.
  useEffect(() => setStar({ on: repo.viewer_starred ?? false, count: repo.stars_count ?? 0 }), [repo.viewer_starred, repo.stars_count]);
  if (repo.stars_count === undefined) return null;
  const inside = (
    <>
      <StarMark on={star.on} />
      {/* In a narrow repo bar (a teammate panel beside the page) the mark and the count say it. */}
      <span className="@max-[60rem]/bar:sr-only">{star.on ? "Starred" : "Star"}</span>
    </>
  );
  const split = star.count > 0;
  const count = split && (
    <HoverCard tap width={280} card={() => <People load={() => quiet().then((c) => c.stargazers(repo.full_name))} count={star.count} />} className={`${BUTTON} rounded-l-none border-l-0 font-mono text-[11.5px] font-normal text-muted tabular-nums hover:text-fg`}>
      <span aria-hidden>{star.count.toLocaleString("en-US")}</span>
      <span className="sr-only">{`${star.count.toLocaleString("en-US")} ${star.count === 1 ? "person" : "people"} starred it`}</span>
    </HoverCard>
  );
  const half = split ? `${BUTTON} rounded-r-none` : BUTTON;
  if (viewer.status === "anonymous") {
    return (
      <span className="flex shrink-0">
        <Link href={signin} className={half}>
          {inside}
        </Link>
        {count}
      </span>
    );
  }
  const toggle = async () => {
    const was = star;
    setStar({ on: !was.on, count: Math.max(0, was.count + (was.on ? -1 : 1)) });
    try {
      await (was.on ? codeApi.unstar(repo.full_name) : codeApi.star(repo.full_name));
    } catch (e) {
      setStar(was);
      noticeFailed(was.on ? `Couldn't unstar ${repo.full_name}` : `Couldn't star ${repo.full_name}`, e);
    }
  };
  return (
    <span className="flex shrink-0">
      <button type="button" aria-pressed={star.on} onClick={toggle} disabled={viewer.status === "checking"} className={half}>
        {inside}
      </button>
      {count}
    </span>
  );
}
