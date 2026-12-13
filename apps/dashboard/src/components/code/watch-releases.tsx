import { Eye, EyeOff } from "lucide-react";
import { useEffect, useState } from "react";
import { noticeFailed } from "@/lib/notice";
import { releasesApi } from "@/lib/releases-api";
import { asSomeone } from "@/lib/repo-data";
import { btn } from "../ui";

/**
 * Watching a repo's releases for the signed-in person (GitHub's Watch → Releases): each one
 * published reaches their inbox. Nothing shows for someone signed out, or until the server says
 * which it is.
 */
export function WatchReleases({ repo }: { repo: string }) {
  const [on, setOn] = useState<boolean | null>(null);
  useEffect(() => {
    if (!asSomeone()) return;
    let live = true;
    releasesApi.watching(repo).then(
      (w) => live && setOn(w.watching),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [repo]);
  if (on === null) return null;
  const flip = async () => {
    const next = !on;
    setOn(next);
    try {
      await releasesApi.setWatching(repo, next);
    } catch (e) {
      setOn(!next);
      noticeFailed(next ? "Couldn't watch its releases" : "Couldn't stop watching its releases", e);
    }
  };
  return (
    <button type="button" aria-pressed={on} onClick={() => void flip()} className={btn} title={on ? "Each new release reaches your inbox" : "Get each new release in your inbox"}>
      {on ? <EyeOff className="size-3.5" strokeWidth={1.5} /> : <Eye className="size-3.5" strokeWidth={1.5} />}
      {on ? "Unwatch releases" : "Watch releases"}
    </button>
  );
}
