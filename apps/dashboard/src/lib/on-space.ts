/**
 * What the pages about everything (the inbox, reviews, agents) show of it in the space they're in
 * (docs/desks.md): a repository is where its owner is, or where a project that holds it is.
 */
import { useContext } from "react";
import { useSession } from "./accounts-session";
import { contextOf, ownerOf, PageOf, projectOn, projectsWith, scopeOfName, showOn, useDesk, useDesks, useSpace, type Desk, type DeskPage, type Of, type Shown } from "./desks";
import { useInboxCount, useUnread } from "./inbox-count";
import { scopedOrg, useOrgs, type OrgsState, type Whose } from "./org-scope";
import { managesOrg } from "./orgs-api";
import type { WorkspaceProject } from "./workspace-api";
import { useWorkspace } from "./workspace-store";

export interface Here {
  desk: Desk;
  /** Nothing is on another space only: there's nothing to leave out, or to say. */
  whole: boolean;
  /** Things of more than one owner can be here, so each says whose it is. */
  mixed: boolean;
  repo: (name: string) => boolean;
  project: (p: Pick<WorkspaceProject, "id" | "owner">) => boolean;
}

export function useHere(): Here {
  const desk = useDesk();
  const { desks } = useDesks();
  const orgs = useOrgs();
  const { projects } = useWorkspace();
  const whole = (desks.length < 2 && desk === desks[0]) || (desk.all.length > orgs.orgs.length && !desk.not.length);
  const project = (p: Pick<WorkspaceProject, "id" | "owner">) => whole || projectOn(desk, p, orgs);
  return {
    desk,
    whole,
    mixed: ownerOf(desk, orgs.orgs) === null,
    project,
    repo: (name) => whole || desk.all.includes(scopeOfName(name.split("/")[0], orgs.orgs)) || projectsWith(name, projects).some(project),
  };
}

/** Whose a repository is, by its owner's name. */
export function useRepoOwner(): (repo: string) => Whose {
  const { orgs } = useOrgs();
  const session = useSession();
  const me = session.status === "signed_in" ? session.user.handle : null;
  return (repo) => {
    const name = repo.split("/")[0];
    const org = orgs.find((o) => o.name.toLowerCase() === name.toLowerCase());
    return org ? { kind: "org", name: org.name, label: org.display_name || org.name } : { kind: name === me ? "me" : "person", name, label: name };
  };
}

/** The unread notifications of the space, and those only other spaces have (`null` until they were read). */
export function useSpaceUnread(): { here: number; elsewhere: number; changes: ReadonlySet<string> } | null {
  const { whole, repo } = useHere();
  const count = useInboxCount();
  const rows = useUnread(!whole);
  if (whole) return { here: count, elsewhere: 0, changes: NONE };
  if (!rows) return null;
  const here = rows.filter((r) => repo(r.repo)).length;
  return { here, elsewhere: Math.max(count, rows.length) - here, changes: new Set(rows.map((r) => r.subject.id)) };
}
const NONE: ReadonlySet<string> = new Set();

/**
 * Whose agents show here: whoever's were picked for the space, else its organisation's, for those who run it (the server
 * shows them to nobody else). Undefined: the person's own. `wait`: it isn't known yet. A Home that shows
 * one owner's counts theirs.
 */
export function useAgentsOwner(): { owner?: string; wait: boolean } {
  const orgs = useOrgs();
  const session = useSession();
  const space = useSpace();
  const at = useContext(PageOf);
  const of = at && (at.page === "agents" || (at.page === "home" && at.of !== "own" && at.of !== "all")) ? at.of : rowsOf(space, "agents", orgs)[0];
  if (of === "personal") return { owner: session.status === "signed_in" ? session.user.handle : undefined, wait: session.status === "loading" };
  const scope = of === "own" || of === "all" ? orgs.scope : of;
  const org = scopedOrg({ orgs: orgs.orgs, scope });
  return { owner: org && managesOrg(org.role) ? org.name : undefined, wait: scope !== "personal" && orgs.status === "loading" };
}

// ── whose each page is ──

type Orgs = Pick<OrgsState, "orgs" | "status">;

/** Whose things a page shows on a desk that nobody picked any for. Null: of several, or single ones. */
export function ownOn(desk: Desk, page: DeskPage, { orgs }: Orgs): Shown | null {
  if (page !== "agents") return desk.all.length === 1 && !desk.projects.length && !desk.bots.length ? desk.all[0] : null;
  const of = contextOf(desk);
  return orgs.some((o) => o.id === of && managesOrg(o.role)) ? of : "personal";
}

/** Whose a page has a row for on a desk, each once: the first is the page's own address. */
export function rowsOf(desk: Desk, page: DeskPage, orgs: Orgs): Of[] {
  const own = ownOn(desk, page, orgs);
  const runs = (of: Of) => page !== "agents" || !of.startsWith("org_") || orgs.status !== "ready" || orgs.orgs.some((o) => o.id === of && managesOrg(o.role));
  const rows = [...new Set((desk.shows?.[page] ?? []).filter(runs).map((of) => (of === own ? "own" : of)))];
  return rows.length ? rows : ["own"];
}

/** Whose a page can show on a desk, by name: an organisation's agents only to who runs it. */
export function pickable(desk: Desk, page: DeskPage, o: Orgs): { of: Of; name: string }[] {
  const own = ownOn(desk, page, o);
  const all: { of: Of; name: string }[] = [
    { of: "personal", name: "Personal" },
    ...o.orgs.filter((x) => page !== "agents" || managesOrg(x.role)).map((x) => ({ of: x.id as Of, name: x.display_name || x.name })),
    ...(page === "agents" ? [] : [{ of: "all" as const, name: "Everything" }]),
  ];
  return own ? all.map((x) => (x.of === own ? { ...x, of: "own" as const } : x)) : [{ of: "own", name: "This space" }, ...all];
}

/** Put somebody's page on a desk, after those that are there, or take it away; the last one stays. What the desk has then. */
export function putRow(desk: Desk, page: DeskPage, orgs: Orgs, of: Of, on: boolean): Of[] {
  const rest = rowsOf(desk, page, orgs).filter((x) => x !== of);
  const rows = on ? [...rest, of] : rest;
  if (rows.length) showOn(desk.id, page, rows);
  return rows.length ? rows : [of];
}

/** Which of them an address asks for (`?of=`); the first where it asks for none that's there. */
export const rowAt = (rows: readonly Of[], asked: unknown): Of => rows.find((of) => of === asked) ?? rows[0];
/** The address of a row of Home or the inbox. */
export const rowHref = (page: "home" | "inbox", rows: readonly Of[], of: Of) => `/dashboard${page === "inbox" ? "/inbox" : ""}${of === rows[0] ? "" : `?of=${of}`}`;
