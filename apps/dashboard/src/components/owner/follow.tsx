import { noticeFailed } from "@/lib/notice";
import { useSigninHref } from "@/lib/signin-href";
import { Users } from "lucide-react";
import { Connecting } from "@/components/loading";
import { useEffect, useState } from "react";
import { ACTION_GO, ACTION_QUIET } from "@/components/header-actions";
import { HoverCard } from "@/components/hover";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { codeApi, type Owner, type OwnerProfile } from "@/lib/code-api";
import type { Viewer } from "@/lib/viewer";

/** The browser's own client, quiet: a page's extra reads never open a sign-in prompt. */
export const quiet = () => import("@/lib/repo-data").then((m) => m.viewerCode());

/** Who someone is, for the card over their picture or name. */
export function PersonCard({ owner: p }: { owner: Owner }) {
  return (
    <>
      <div className="flex items-center gap-3">
        <Portrait name={p.name} size={44} org={p.kind === "org"} />
        <span className="min-w-0">
          <span className="block truncate font-semibold tracking-[-0.02em]">{p.display_name || p.name}</span>
          <span className="block truncate font-mono text-[12px] text-muted">@{p.name}</span>
        </span>
      </div>
      {p.bio && <p className="mt-2.5 text-muted">{p.bio}</p>}
    </>
  );
}

/** People, read when the card opens: who follows them, who they follow, who starred a repo. */
export function People({ load, count }: { load: () => Promise<{ items: Owner[] }>; count: number }) {
  const [items, setItems] = useState<Owner[] | null>();
  useEffect(() => {
    let live = true;
    load().then(
      (r) => live && setItems(r.items),
      () => live && setItems(null),
    );
    return () => {
      live = false;
    };
  }, []);
  if (items === undefined)
    return <Connecting shape="lines" rows={3} label="Loading people…" />;
  if (items === null) return <p className="text-muted">This list can't be read right now.</p>;
  return (
    <>
      <ul className="-mx-1.5 -my-1 max-h-64 overflow-y-auto overscroll-contain">
        {items.map((p) => (
          <li key={p.name}>
            <Link href={`/${p.name}`} className="flex items-center gap-2.5 rounded-md px-1.5 py-1.5 outline-none transition-colors duration-150 hover:bg-fg/[0.06] focus-visible:bg-fg/[0.06]">
              <Portrait name={p.name} size={26} org={p.kind === "org"} />
              <span className="truncate font-medium">{p.display_name || p.name}</span>
              <span className="ml-auto shrink-0 font-mono text-[12px] text-subtle">@{p.name}</span>
            </Link>
          </li>
        ))}
      </ul>
      {count > items.length && <p className="mt-3 border-t border-line pt-2.5 text-[12.5px] text-muted">and {(count - items.length).toLocaleString("en-US")} more</p>}
    </>
  );
}

export function Count({ n, word, load }: { n: number; word: string; load: () => Promise<{ items: Owner[] }> }) {
  const text = (
    <>
      <span className="font-semibold text-fg tabular-nums">{n.toLocaleString("en-US")}</span> {word}
    </>
  );
  if (n === 0) return <span>{text}</span>;
  return (
    <HoverCard tap width={280} card={() => <People load={load} count={n} />} className="outline-none transition-colors duration-150 hover:text-fg focus-visible:text-fg focus-visible:underline">
      {text}
    </HoverCard>
  );
}


/** Whether the viewer follows an owner and how many do: it shows at once, and goes back if the API says no. */
export function useFollow(owner: string, profile: OwnerProfile | null) {
  const [follow, setFollow] = useState({ on: false, count: 0 });
  useEffect(() => setFollow({ on: profile?.viewer_follows ?? false, count: profile?.followers ?? 0 }), [profile]);
  const toggle = async () => {
    const was = follow;
    setFollow({ on: !was.on, count: Math.max(0, was.count + (was.on ? -1 : 1)) });
    try {
      await (was.on ? codeApi.unfollow(owner) : codeApi.follow(owner));
    } catch (e) {
      setFollow(was);
      noticeFailed(was.on ? `Couldn't unfollow ${owner}` : `Couldn't follow ${owner}`, e);
    }
  };
  return { ...follow, toggle };
}

/**
 * Follow, or Following (which says Unfollow under the pointer). Someone signed out is sent to
 * sign in; `ready` false (no profile to follow on, or the viewer isn't known yet) keeps it still.
 */
export function FollowButton({ follow, viewer, ready, className = "" }: { follow: ReturnType<typeof useFollow>; viewer: Viewer; ready: boolean; className?: string }) {
  const signin = useSigninHref();
  if (viewer.status === "anonymous") {
    return (
      <Link href={signin} className={`${ACTION_GO} ${className}`}>
        Follow
      </Link>
    );
  }
  if (follow.on) {
    return (
      <button type="button" onClick={follow.toggle} aria-pressed className={`${ACTION_QUIET} group ${className}`}>
        <span className="group-hover:hidden group-focus-visible:hidden">Following</span>
        <span className="hidden group-hover:inline group-focus-visible:inline">Unfollow</span>
      </button>
    );
  }
  return (
    <button type="button" onClick={follow.toggle} aria-pressed={false} disabled={viewer.status === "checking" || !ready} className={`${ACTION_GO} ${className}`}>
      Follow
    </button>
  );
}

/** `82 followers · 12 following`, each opening its list. Without `following` (an organisation), followers alone. */
export function FollowCounts({ owner, followers, following }: { owner: string; followers: number; following?: number }) {
  return (
    <span className="flex flex-wrap items-center gap-x-1.5 text-[13px] text-muted">
      <Users className="size-[15px] shrink-0" strokeWidth={1.5} />
      <Count n={followers} word={followers === 1 ? "follower" : "followers"} load={() => quiet().then((c) => c.followers(owner))} />
      {following !== undefined && (
        <>
          <span aria-hidden>·</span>
          <Count n={following} word="following" load={() => quiet().then((c) => c.following(owner))} />
        </>
      )}
    </span>
  );
}
