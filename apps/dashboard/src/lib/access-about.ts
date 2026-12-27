/**
 * What a waiting request is about, for everywhere one is shown (the approvals page, the top bar's list, Connections' block, Home, a
 * browser's notice): what the thing is and where, who uses it, and what a delete takes with it. Said from what the workspace knows of its
 * cards, and nothing where it doesn't.
 */
import { searchOf } from "@/components/resource/address";
import { opensPage } from "@/components/resource/page";
import type { Approval } from "./access-api";
import { approvalWhere, RISKY } from "./access-approvals";
import { asking, isId, KIND, phraseOf, type Names } from "./access-words";
import type { Logo } from "./logos";
import { formatBytes } from "./roll-api";
import { pathLines, seen, type SentLine } from "./sent";
import type { ResourceKind, WorkspaceProject } from "./workspace-api";
import { KIND_PRODUCT, type ResourceView } from "./workspace-resources";
import type { WorkspaceState } from "./workspace-store";

export interface About {
  /** The mark its card has; `project` where it is one. */
  kind?: ResourceKind | "secrets";
  logo?: Logo;
  project?: WorkspaceProject;
  /** "a Redis database in shop". */
  is: string;
  /** The apps linked to it. */
  users: { name: string; href: string }[];
  /** What goes when it's deleted, as a sentence. */
  loses?: string;
  /** Its page. */
  href?: string;
}

type Known = Pick<WorkspaceState, "status" | "projects" | "inventory" | "coming">;

const KIND_OF = Object.fromEntries(Object.entries(KIND_PRODUCT).map(([kind, product]) => [product, kind])) as Partial<Record<string, ResourceKind>>;
const list = new Intl.ListFormat("en-US");
const capital = (t: string) => t.charAt(0).toUpperCase() + t.slice(1);
const projectAt = (id: string) => `/dashboard/projects/${encodeURIComponent(id)}`;
const cardAt = (project: string, kind: string, ref: string) => `${projectAt(project)}?card=${kind}:${encodeURIComponent(ref)}`;

/** The projects something is in: the one it belongs to, else each whose canvas has it. */
function homesOf(v: ResourceView, projects: WorkspaceProject[]): WorkspaceProject[] {
  const has = (p: WorkspaceProject, home?: "here") => p.resources.some((r) => r.kind === v.kind && r.ref === v.ref && (!home || r.home === home));
  const home = projects.filter((p) => p.id === v.project || has(p, "here"));
  return home.length ? home : projects.filter((p) => has(p));
}

/** What goes with a thing that's deleted whole. A database's backups and history are its own, so they never stay behind. */
function losesOf(v: ResourceView): string | undefined {
  const size = v.bytes ? formatBytes(v.bytes) : null;
  switch (v.kind) {
    case "postgres":
    case "redis":
    case "nosql":
      return `${size ? `Its ${size}` : "Everything in it"} and its history go with it.`;
    case "bucket":
      return size ? `Its ${size} of files go with it, and no trash keeps them.` : undefined;
    // Kept for some days, as a search is.
    case "sqlite":
    case "mysql":
      return "What connects to it can't any more.";
    // Kept for some days (the daemon's setting) to be restored: its documents aren't lost at once.
    case "search":
      return "It stops answering at once.";
    case "queue":
    case "stream":
      return `${size ? `Its ${size} go` : "Everything in it goes"} with it.`;
    case "service":
      return "It stops, and its address, logs and variables go with it.";
    default:
      return undefined;
  }
}

/** A project's secrets: their page over its canvas, or the page they have of their own. */
const secretsAt = (project: string) => `${projectAt(project)}${opensPage("secrets") ? searchOf({ card: "secrets" }) : "/secrets"}`;

/** What a request is about; null where its own sentence says all of it. */
export function aboutAsk(a: Approval, { status, projects, inventory, coming }: Known): About | null {
  if (!a.resource || a.resource.startsWith("new in ") || a.method === "ELEVATE" || a.method === "CLIENT") return null;
  const place = [a.environment && capital(a.environment), approvalWhere({ ...a, environment: null })].filter(Boolean).join(", ");
  const at = (is: string) => [is, place].filter(Boolean).join(", ");
  if (a.product === "workspace" || a.product === "secrets") {
    const project = projects.find((p) => p.id === a.resource);
    const secrets = a.product === "secrets";
    if (!project) return secrets && place ? { kind: "secrets", is: place, users: [] } : null;
    return { ...(secrets ? { kind: "secrets" } : { project }), is: at(secrets ? `the secrets of ${project.name}` : "a project"), users: [], href: secrets ? secretsAt(project.id) : projectAt(project.id) };
  }
  const kind = KIND_OF[a.product];
  if (!kind) return place ? { is: place, users: [] } : null;
  const view = (ref: string) => inventory.get(`${kind}:${ref}`);
  // `sc_catalog/products`: an index of it.
  const v = view(a.resource) ?? view(a.resource.split("/")[0]);
  const what = KIND[a.product];
  // Its name isn't known: the id is all there is to tell it by, once it's sure that no canvas has it.
  if (!v && coming?.has(kind)) return { kind, is: at(`${what}, roll is still reading which one`), users: [] };
  if (!v) return status === "ready" ? { kind, is: at(`${what}${isId(a.resource) ? `, ${a.resource},` : ""} in no project you see`), users: [] } : null;
  const parent = v.parent ? view(v.parent) : undefined;
  const homes = homesOf(v, projects);
  const inside = homes.length ? homes : parent ? homesOf(parent, projects) : [];
  const where = inside.length ? ` in ${list.format(inside.map((p) => p.name))}` : "";
  const users = [...inventory.values()].filter((s) => s.uses?.includes(`${kind}:${v.ref}`));
  const whole = v.ref === a.resource && a.method === "DELETE" && phraseOf(a.method, a.route, a.action, a.product) === "delete {x}";
  return {
    kind,
    logo: v.logo,
    is: at(parent ? `a branch of ${parent.name}, ${what}${where}` : `${what}${where}`),
    users: users.map((s) => ({ name: s.name, href: s.project ? cardAt(s.project, "service", s.ref) : (s.href ?? "") })),
    ...(whole && { loses: losesOf(v) }),
    href: inside.length ? cardAt(inside[0].id, kind, v.ref) : v.href,
  };
}

/** Which thing a request is about and where, as far as neither its sentence nor the line under it (`about`) says: "wants to delete a project" doesn't say which one. */
export function untold(a: Approval, about: About | null, names: Names): SentLine[] {
  if (a.method === "CLIENT") return [];
  // Its name counts only where the sentence names it: the line under it names the project, which can be called the same.
  const says = asking(a, names).flatMap((p) => (typeof p === "string" ? [] : [p.name])).join(" ");
  const named = (x: string | undefined) => !!x && says.includes(x);
  const r = a.resource && !a.resource.startsWith("new in ") ? a.resource : null;
  const cut = r?.indexOf("/") ?? -1;
  // A project's role or its secrets are about the project itself.
  const project = r && (a.method === "ELEVATE" || (a.product === "secrets" && about?.href)) ? names.project(r) : undefined;
  // `sc_catalog/products`: both of them.
  const which = !r || named(r) || (isId(r) && about?.is.includes(r)) || !!project || named(names.thing(a.product, r)) || (cut > 0 && named(names.thing(a.product, r.slice(0, cut))) && named(r.slice(cut + 1)));
  const where = about || a.method === "ELEVATE" ? "" : approvalWhere(a);
  return [...(which ? [] : [{ name: "which one", value: seen(r!), said: false }]), ...(where ? [{ name: "where", value: seen(where), said: false }] : [])];
}

/** Whether a request says more than its line does: a body, a query, a header that changes it, a second name in its path, or more that one yes covers. It's read on its page before a yes. */
export const says = (a: Approval): boolean => (a.args !== null && a.args !== undefined) || !!a.query || !!a.carries?.length || !!a.also || !!a.also_more?.length || pathLines(a, a.resource, a.environment).length > 0;

/**
 * A token's waiting requests a person may approve together, among those they can see: two or
 * more, none risky, none in production and none that says more than its line does (`says`:
 * those are read one by one, on their page).
 */
export function approvableTogether(shown: Approval[]): { grant_id: string; grant_name: string; ids: string[] }[] {
  const by = new Map<string, { grant_id: string; grant_name: string; ids: string[] }>();
  for (const a of shown) {
    if (RISKY.includes(a.action) || a.environment === "production" || says(a)) continue;
    const g = by.get(a.grant_id) ?? { grant_id: a.grant_id, grant_name: a.grant_name, ids: [] };
    g.ids.push(a.id);
    by.set(a.grant_id, g);
  }
  return [...by.values()].filter((g) => g.ids.length > 1);
}

/** "uses it": what comes after its apps' names. */
export const useIt = (users: readonly unknown[]) => (users.length === 1 ? "uses it" : "use it");

/** The names a request's sentence needs, of what's on a canvas. */
export function namesIn({ projects, inventory }: Pick<Known, "projects" | "inventory">): Pick<Names, "thing" | "project"> {
  const called = new Map(projects.map((p) => [p.id, p.name]));
  const things = new Map([...(inventory?.values() ?? [])].map((v) => [`${KIND_PRODUCT[v.kind]}:${v.ref}`, v.name]));
  return { project: (id) => called.get(id), thing: (product, id) => things.get(`${product}:${id}`) ?? called.get(id) };
}

/** A request in one line, where there's only one: "Claude Code wants to delete cache · a Redis database in shop · api uses it". */
export function askLine(a: Approval, known: Known): string {
  const names: Names = { ...namesIn(known), person: () => undefined, approval: () => undefined };
  const about = aboutAsk(a, known);
  const users = about?.loses && about.users.length ? `${list.format(about.users.map((u) => u.name))} ${useIt(about.users)}` : "";
  const says = asking(a, names).map((p) => (typeof p === "string" ? p : p.name)).join("");
  return [`${a.grant_name} ${says}`, about?.is, users].filter(Boolean).join(" · ");
}
