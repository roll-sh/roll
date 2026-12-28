import { useCallback, useEffect, useState } from "react";
import { codeApi, type ActionsOnRoll, type CiUsage, type OwnerGithub, type OwnerRepoActions, type RepoActions } from "@/lib/code-api";
import { scopedOrg, useOrgs } from "@/lib/org-scope";
import { useViewer } from "@/lib/viewer";

const POLL_MS = 15_000;
const text = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Whose GitHub this is about: the org the sidebar stands in, or the viewer. Undefined until that's known. */
export function useCiOwner(): string | null | undefined {
  const orgs = useOrgs();
  const viewer = useViewer();
  if (orgs.scope !== "personal") return orgs.status === "loading" ? undefined : (scopedOrg(orgs)?.name ?? null);
  if (viewer.status === "checking" || (viewer.status === "signed_in" && !viewer.handle && !viewer.info)) return undefined;
  return viewer.status === "signed_in" ? viewer.handle : null;
}

export interface Ci {
  github: OwnerGithub | null;
  list: OwnerRepoActions | null;
  /** What runs now and what this month used; null for those who don't manage the owner. */
  now: ActionsOnRoll | null;
  usage: CiUsage | null;
  error: string | null;
  reload: () => void;
  put: (r: RepoActions) => void;
}

/** What the page shows, read again when it's looked at (back from GitHub) and while something is on its way. */
export function useCi(owner: string, q: string): Ci {
  const [github, setGithub] = useState<OwnerGithub | null>(null);
  const [list, setList] = useState<OwnerRepoActions | null>(null);
  const [now, setNow] = useState<ActionsOnRoll | null>(null);
  const [usage, setUsage] = useState<CiUsage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [n, setN] = useState(0);
  const reload = useCallback(() => setN((n) => n + 1), []);
  const live = !!list?.repos.some((r) => r.pull || (r.on && r.here > 0));

  useEffect(() => {
    let alive = true;
    codeApi.ownerGithub(owner).then(
      (g) => alive && (setGithub(g), setError(null)),
      (e: unknown) => alive && setError(text(e)),
    );
    // Only those who manage the owner may read these: for everyone else the page does without.
    codeApi.ciActions(owner).then((a) => alive && setNow(a), () => {});
    codeApi.ownerCiUsage(owner).then((u) => alive && setUsage(u), () => {});
    return () => {
      alive = false;
    };
  }, [owner, n]);

  const connected = !!github?.connections.length;
  useEffect(() => {
    if (!connected) return setList(null);
    let alive = true;
    const t = setTimeout(
      () =>
        codeApi.ciRepos(owner, q.trim() || undefined).then(
          (l) => alive && (setList(l), setError(null)),
          (e: unknown) => alive && setError(text(e)),
        ),
      q ? 250 : 0,
    );
    return () => {
      alive = false;
      clearTimeout(t);
    };
  }, [owner, q, n, connected]);

  useEffect(() => {
    window.addEventListener("focus", reload);
    const t = live ? setInterval(() => document.visibilityState === "visible" && reload(), POLL_MS) : undefined;
    return () => {
      window.removeEventListener("focus", reload);
      clearInterval(t);
    };
  }, [live, reload]);

  const put = useCallback((r: RepoActions) => setList((l) => l && { ...l, repos: l.repos.map((x) => (x.repo === r.repo ? r : x)) }), []);
  return { github, list, now, usage, error, reload, put };
}
