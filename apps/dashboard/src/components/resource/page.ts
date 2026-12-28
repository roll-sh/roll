import type { ComponentType } from "react";
import type { LucideIcon } from "lucide-react";
import { canDo, type ProjectCan, type ResourceKind, type Role, type WorkspaceProject } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";
import { cardAsks } from "@/lib/first-asks";
import { askAhead } from "@/lib/roll-api";
import { manages } from "@/lib/workspace-members";
import type { Asked } from "./address";

/** What a card is of: a resource, or the project's secrets. */
export type CardKind = ResourceKind | "secrets";
/** What the canvas knows of a card, which is all its page has in its first frame. */
export type PageCard = Omit<ResourceView, "kind"> & { kind: CardKind; key: string; /** This month so far in USD; null where it isn't metered, undefined until it's known. */ spent?: number | null };

/** One of a page's places. A kind lists its own in `<kind>/places.ts`, which is always loaded: the sidebar, the top row and ⌘K read it. */
export type Place = {
  /** As the address has it. The first is the overview, which it leaves out. */
  id: string;
  name: string;
  icon: LucideIcon;
  /** Among the rest: the sidebar's second group, and under "…" where the sidebar is away. The frame writes its name over it (`named.tsx`). */
  more?: boolean;
  /** How wide it is, its padding (`--pad`) included, when it stands in the middle: its name starts where it does. */
  column?: number;
  /** Still writes its own name, always or over an opened `item`, so the frame doesn't. */
  titled?: true | "item";
  /** Only some of the kind have it, so the frame waits with it until this one is known. */
  some?: boolean;
  /** Other words ⌘K finds it by. */
  also?: string;
  /** The right it takes. Without it the frame leaves the place out everywhere, and its address says whose it is. */
  needs?: Right;
  /** A page of its own that it leads to, by the card's `ref`, as a repository's code. Back returns to the opened card. */
  href?: (ref: string) => string;
};
/** Something a page does, said once for "…", ⌘K and its key. */
export type Action = {
  id: string;
  name: string;
  icon?: LucideIcon;
  /** One letter, while nobody types. `a` and `g` are taken. */
  letter?: string;
  also?: string;
  danger?: boolean;
  /** Only ⌘K and its key: the page already has a button for it. */
  shown?: boolean;
  /** The right it takes. Without it the frame leaves the action out everywhere. */
  needs?: Right;
  run: () => void;
};

type Rights = {
  /** Change it: its settings, a branch, a deploy. */
  change: boolean;
  /** Its keys, its people, taking it away. */
  manage: boolean;
  /** Open what's stored in it: rows, values, messages, files. */
  contents: boolean;
};
export type Right = keyof Rights;
/** One of a card's environments, as its page knows it. */
export type Environment = { name: string };
/**
 * What this person may do here, as rolld says it (`useProjectCan`). It decides again when something is done;
 * this only leaves out what it would refuse. On its own it's what holds in every environment.
 */
export type Can = Rights & {
  /** The same in one environment: the one that's really open, never the one the address asks for. */
  in: (environment: Environment | undefined) => Can;
  /** In one environment at least: for a button that asks for the environment after. */
  anywhere: Rights;
  /** What they may not, and can ask for: a role for a while. */
  ask: Rights;
};
export const ACTIONS = { change: "write", manage: "admin", contents: "reveal" } as const;
const rights = (has: (right: Right) => boolean): Rights => ({ change: has("change"), manage: has("manage"), contents: has("contents") });
/**
 * Never a yes on a guess: until rolld has said, and for somebody else, only an admin's role counts, which
 * holds everywhere. A repository's is a yes: roll code decides, and its page asks that itself.
 */
export function canOf(kind: CardKind, role: Role | undefined, said?: ProjectCan, key = ""): Can {
  const card = said?.resources[key];
  const one = (right: Right, environment?: string) => (kind === "repo" ? "yes" : card ? canDo(said, key, environment, ACTIONS[right]) : manages(role) ? "yes" : "no");
  const at = (environment?: string): Can => ({
    ...rights((r) => one(r, environment) === "yes"),
    in: (e) => at(e?.name),
    anywhere: rights((r) => [undefined, ...Object.keys(card?.environments ?? {})].some((e) => one(r, e) === "yes")),
    ask: rights((r) => one(r, environment) === "ask"),
  });
  return at();
}

/** Where they may open what's stored in it, and where rolld says they may not: "" is everywhere it doesn't say otherwise. */
export function opensIn(can: Can, said: ProjectCan | undefined, key: string): ReadonlyMap<string, boolean> {
  const own = Object.keys(said?.resources[key]?.environments ?? {});
  return new Map(["", ...own].map((e) => [e, e ? can.in({ name: e }).contents : can.contents]));
}

export type PageProps = { card: PageCard; project: WorkspaceProject; can: Can };
/** What `<kind>/page.tsx` exports by default. */
export type KindPage = {
  Page: ComponentType<PageProps>;
  /**
   * Asks ahead (`ahead`, lib/known.ts) for what the overview shows, when somebody points at the card or
   * nothing else happens. Never what wakes it, opens what's stored in it, or is written in an audit log.
   * `asked` is there when an address opens it: what that names is needed now.
   */
  before?: (ref: string, asked?: Asked) => void;
};

type Load = () => Promise<{ default: KindPage }>;
/** The page each kind opens. A kind that isn't here still opens its side sheet. */
const loads: Partial<Record<CardKind, Load>> = {
  bucket: () => import("./bucket/page"),
  ci: () => import("./ci/page"),
  mcp_upstream: () => import("./mcp_upstream/page"),
  mysql: () => import("./mysql/page"),
  nosql: () => import("./nosql/page"),
  postgres: () => import("./postgres/page"),
  queue: () => import("./queue/page"),
  redis: () => import("./redis/page"),
  repo: () => import("./repo/page"),
  search: () => import("./search/page"),
  service: () => import("./service/page"),
  sqlite: () => import("./sqlite/page"),
  secrets: () => import("./secrets/page"),
  stream: () => import("./stream/page"),
  tasks: () => import("./tasks/page"),
};
/** Pages that do everything the sheet and the old page did. The rest open only while they're being made. */
const ready: CardKind[] = ["postgres", "redis", "sqlite", "mysql", "mcp_upstream", "stream", "queue", "search", "nosql", "bucket", "service", "repo", "ci", "tasks", "secrets"];
export const opensPage = (kind: CardKind) => !!loads[kind] && (import.meta.env.DEV || ready.includes(kind));

const code = new Map<CardKind, KindPage>();
export const pageOf = (kind: CardKind) => code.get(kind);
export async function loadPage(kind: CardKind) {
  if (!code.has(kind)) code.set(kind, (await loads[kind]!()).default);
  return code.get(kind)!;
}
/** For a page that's opened now: what it reads first is asked for beside its code, not after. */
export function comes(kind: CardKind, ref: string) {
  if (!code.has(kind)) askAhead(...cardAsks(kind, ref));
  return loadPage(kind);
}
/** Somebody follows a link to it, or points at one (a route's `loader`). */
export const linked = (kind: CardKind, ref: string) => Promise.all([comes(kind, ref), import("./pages")]);
