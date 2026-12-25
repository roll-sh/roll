import { ArrowLeft } from "lucide-react";
import { useMemo, useSyncExternalStore } from "react";
import { Link } from "@/components/link";
import { useKnown } from "@/lib/known";
import { useViewer } from "@/lib/viewer";
import type { WorkspaceProject } from "@/lib/workspace-api";

/** The project somebody opened a repository's pages from, for this tab: a reload still knows it. */
const KEY = "roll.repo-from";
type From = { repo: string; id: string; name: string };
let last: string | null | undefined;
const listeners = new Set<() => void>();
const heard = (l: () => void) => {
  listeners.add(l);
  return () => void listeners.delete(l);
};
const stored = () => {
  if (last === undefined)
    try {
      last = sessionStorage.getItem(KEY);
    } catch {
      last = null;
    }
  return last;
};
export function cameFrom(repo: string, project: { id: string; name: string }) {
  last = JSON.stringify({ repo: repo.toLowerCase(), id: project.id, name: project.name } satisfies From);
  try {
    sessionStorage.setItem(KEY, last);
  } catch {
    // Private mode: this page's memory alone.
  }
  listeners.forEach((l) => l());
}
const read = (raw: string | null): From | null => {
  try {
    return raw ? (JSON.parse(raw) as From) : null;
  } catch {
    return null;
  }
};

type Held = Pick<WorkspaceProject, "id" | "name" | "resources">;
/** Which project a repository's pages lead back to: the one they came from while it still has the card, else its home, else any that has it. */
export function backTo(repo: string, from: From | null, projects: readonly Held[] | undefined): { id: string; name: string } | null {
  const mine = from?.repo === repo.toLowerCase() ? from : null;
  if (!projects) return mine;
  const card = (p: Held) => p.resources.find((r) => r.kind === "repo" && r.ref.toLowerCase() === repo.toLowerCase());
  const all = projects.filter(card);
  return all.find((p) => p.id === mine?.id) ?? all.find((p) => card(p)?.home === "here") ?? all[0] ?? null;
}

/**
 * `← shop` for who has the repository as a card in a project of theirs, nothing for anybody else. It's only
 * known once the browser asked, so it comes where it moves nothing: after the crumbs, and where they have no
 * room for it (below lg) as an arrow in place of the slash before them.
 */
export function ProjectBack({ repo }: { repo: string }) {
  const signedIn = useViewer().status === "signed_in";
  const raw = useSyncExternalStore(heard, stored, () => null);
  const projects = useKnown<WorkspaceProject[]>(signedIn ? "/v1/workspace/projects" : null).value;
  const to = useMemo(() => (signedIn ? backTo(repo, read(raw), projects) : null), [signedIn, repo, raw, projects]);
  if (!to) return null;
  return (
    <Link
      href={`/dashboard/projects/${encodeURIComponent(to.id)}?card=${encodeURIComponent(`repo:${repo}`)}`}
      aria-label={`Back to ${to.name}`}
      title={`Back to ${to.name}`}
      className="flex min-h-6 min-w-6 items-center gap-1.5 rounded-md text-[13px] text-muted outline-none transition-colors hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70 max-lg:absolute max-lg:-left-[25px] max-lg:justify-center max-lg:bg-bg lg:ml-2 lg:shrink-[9]"
    >
      <ArrowLeft className="size-3.5 shrink-0" />
      <span className="max-w-40 truncate max-lg:hidden">{to.name}</span>
    </Link>
  );
}
