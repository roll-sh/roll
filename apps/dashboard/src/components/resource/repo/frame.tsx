import { useEffect, useMemo, type CSSProperties, type ReactNode } from "react";
import { Check, Ellipsis, ExternalLink, Link2 } from "lucide-react";
import { useLocation, useNavigate, useRouter } from "@tanstack/react-router";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { AppShell } from "@/components/app-shell";
import { Places, type Inside } from "@/components/workspace/side-places";
import { Sidebar } from "@/components/workspace/sidebar";
import type { CiView, Queue, Repo } from "@/lib/code-api";
import { useKnown } from "@/lib/known";
import { offer, useLetters } from "@/lib/opened";
import { callQuiet } from "@/lib/roll-api";
import { cameBack, type InProject } from "@/lib/repo-in-project";
import { leftProject } from "@/lib/repo-in-project-keep";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { cardHref } from "../address";
import { Face } from "../face";
import { placesOf } from "../places";
import { countsOf, rowsOf } from "../side";
import { HeadRow, Said, useCopied } from "../top-row";
import { brokenIn, pathOf } from "./data";
import type { Broken } from "./landings";
import { lookOf } from "./look";
import { placeAt } from "./places";
import { Tools } from "./tools";
import "../resource.css";
import "./repo.css";

/** The project it was opened from doesn't have it any more, or it isn't this person's: its pages are the public ones. */
function useStillThere({ repo, card, id }: InProject) {
  const router = useRouter();
  const { value: projects } = useKnown<WorkspaceProject[]>(id ? "/v1/workspace/projects" : null);
  const gone = !!projects && !projects.some((p) => p.id === id && p.resources.some((r) => r.kind === "repo" && r.ref.toLowerCase() === card.toLowerCase()));
  useEffect(() => {
    if (!gone) return;
    leftProject(repo);
    void router.invalidate();
  }, [gone, repo, router]);
}

/** How its default branch does, from the same answers its card's page reads. */
function useLook(ref: string, repo: Repo | undefined) {
  const at = repo?.head ? pathOf(ref) : null;
  const queued = repo?.land_policy === "queue";
  const broken = useKnown<Broken[]>(at && `${at}/work?label=broken-main`, { every: 60_000, read: () => brokenIn(ref) }).value;
  const queue = useKnown<Queue>(queued && at ? `${at}/queue` : null, { every: 60_000, read: () => callQuiet(`${at}/queue`) }).value;
  const ci = useKnown<CiView>(at && `${at}/ci`, { every: 60_000, read: () => callQuiet(`${at}/ci`) }).value;
  return repo && lookOf({ repo, broken, queue, ci });
}

type Props = {
  from: InProject;
  /** Not there while it's looked up. */
  repo?: Repo;
  /** It's a file or a folder, which has the whole panel. */
  files?: boolean;
  /** Over any of them, as how far its import is. */
  note?: ReactNode;
  children: ReactNode;
};
/**
 * A repository's own pages (its pull requests, a file, a run) for who opened it from a project: in the
 * dashboard, under the same top row and beside the same places as its card's page.
 */
export function RepoInProject({ from, repo, files, note, children }: Props) {
  useStillThere(from);
  const navigate = useNavigate();
  const pathname = useLocation({ select: (l) => l.pathname });
  const full = repo?.full_name ?? from.repo;
  useEffect(() => cameBack(full), [full, pathname]);
  const look = useLook(from.card, repo);
  const queue = repo?.land_policy === "queue";
  const back = from.id ? { name: from.name, href: `/dashboard/projects/${encodeURIComponent(from.id)}` } : { name: "Home", href: "/dashboard" };
  const now = placeAt(pathname.split("/").slice(3).join("/"));
  const { places, groups } = useMemo(() => {
    const go = (href: string) => () => void navigate({ href });
    const counts = countsOf(repo);
    const places = placesOf("repo").filter((p) => !p.some || queue);
    const groups = rowsOf(places, (p) => {
      const href = p.href?.(full) ?? cardHref(from.id, `repo:${from.card}`, p === places[0] ? {} : { place: p.id });
      return { href, here: p.id === now, count: counts[p.id], go: go(href) };
    });
    return { places, groups };
  }, [navigate, queue, full, from, now, repo]);
  const inside: Inside = { label: "Repository", back, groups };

  useLetters();
  useEffect(() => {
    const rows = groups.flat();
    const finder = { id: "finder", name: "Search files and code", also: "go to file find open", letter: "t", run: () => void window.dispatchEvent(new Event("roll:finder")) };
    return offer("page", { name: full, offers: [...rows.map((r, i) => ({ id: "place:" + r.id, name: r.name, also: places[i].also, letter: i < 9 ? String(i + 1) : undefined, here: r.here, run: () => r.go!() })), finder] });
  }, [full, groups, places]);

  const [linked, copyLink] = useCopied();
  return (
    <AppShell crumb={null} ownHeader flush sidebar={<Sidebar inside={<Places {...inside} />} />}>
      <div data-repo-page="inside" className="rp-own flex min-w-0 flex-1 flex-col" style={{ "--kind": "var(--kind-repo)" } as CSSProperties}>
        <header className="rp-top">
          <HeadRow
            back={{ name: back.name, to: `Back to ${back.name}`, go: () => void navigate({ href: back.href }) }}
            face={<Face kind="repo" />}
            called={full.split("/")[1]}
            kind="Repository"
            state={look && <Said tone={look.tone}>{look.says}</Said>}
            long={(look?.says.length ?? 0) > 11}
            label={full}
            places={groups[0]}
          >
            {repo?.head && (
              <div className="rp-main">
                <Tools repo={repo} />
              </div>
            )}
            <Menu>
              <MenuTrigger className="rp-place rp-more" aria-label="More">
                <Ellipsis />
              </MenuTrigger>
              <MenuPopup align="end">
                <MenuItem onClick={() => copyLink(location.href)} closeOnClick={false}>
                  {linked ? <Check /> : <Link2 />}
                  {linked ? "Copied" : "Copy link"}
                </MenuItem>
                <MenuItem onClick={() => void navigate({ href: `/${full}` })}>
                  <ExternalLink />
                  View on roll
                </MenuItem>
              </MenuPopup>
            </Menu>
          </HeadRow>
        </header>
        {note}
        {files ? children : <main className="rp-column">{children}</main>}
      </div>
    </AppShell>
  );
}
