import { HorizonMark } from "@roll/brand";
import { Star } from "lucide-react";
import { useEffect, useState } from "react";
import { GitHubMark } from "@/components/agents/brand-icons";
import { Link } from "@/components/link";
import { formatCount } from "@/lib/format-count";
import type { OwnStars } from "@/lib/own-stars";
import { loadOwnStars } from "@/lib/own-stars-server";
import { GITHUB, SOURCE } from "./nav";

const UNKNOWN: OwnStars = { roll: null, github: null };
let known: OwnStars | undefined;

/**
 * roll's stars, asked for once the header shows and kept for the next page. Not from the routes'
 * loaders: those are in every page's first load.
 */
export function useOwnStars(): OwnStars {
  const [stars, setStars] = useState(UNKNOWN);
  useEffect(() => {
    if (known) return setStars(known);
    let live = true;
    loadOwnStars()
      .then((s) => {
        known = s;
        if (live) setStars(s);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, []);
  return stars;
}

/** The fewest stars worth showing: a smaller number says nobody uses it. */
const MIN_STARS = 50;

/** How many starred it, beside a star. Nothing while it isn't known, or it's under `MIN_STARS`. */
export function StarCount({ stars }: { stars: number | null }) {
  if (stars === null || stars < MIN_STARS) return null;
  return (
    <span className="inline-flex items-center gap-1 font-mono text-[12px] text-muted tabular-nums">
      <Star aria-hidden className="size-3.5" strokeWidth={1.5} />
      {formatCount(stars)}
      <span className="sr-only"> stars</span>
    </span>
  );
}

const ITEM =
  "flex h-8 shrink-0 items-center gap-2 rounded-lg px-2.5 text-[13px] font-medium tracking-[-0.01em] text-fg outline-none transition-colors duration-150 hover:bg-fg/[0.06] focus-visible:ring-2 focus-visible:ring-accent/70";

/** The header's ways to roll's own code: its page on roll, and GitHub to star it, each with its stars. */
export function SourceLinks({ stars, className = "" }: { stars: OwnStars; className?: string }) {
  return (
    <div className={`flex items-center ${className}`}>
      <Link href={SOURCE} data-nav-item className={ITEM}>
        <HorizonMark size={16} interactive={false} label="" />
        <span>
          View<span className="sr-only"> the code</span> on roll
        </span>
        <StarCount stars={stars.roll} />
      </Link>
      <span aria-hidden className="mx-1 h-4 w-px bg-line-2" />
      <a href={GITHUB} target="_blank" rel="noreferrer" data-nav-item className={ITEM}>
        <GitHubMark className="size-4" />
        <span>
          Star<span className="sr-only"> roll on GitHub</span>
        </span>
        <StarCount stars={stars.github} />
      </a>
    </div>
  );
}
