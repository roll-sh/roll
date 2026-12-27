/**
 * What every connection did, laid out in time (the Connections page): the log's rows as what they
 * came to (made, changed, deleted, only looked at), and where each stands on its connection's lane.
 */
import { aboutAsk } from "./access-about";
import type { Approval, AuditEvent } from "./access-api";
import { called, phraseOf, type Names } from "./access-words";
import type { Logo } from "./logos";
import type { WorkspaceProject } from "./workspace-api";
import type { WorkspaceState } from "./workspace-store";

export type Span = "hour" | "day" | "week";
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
export const SPANS: Record<Span, { ms: number; label: string; says: string; step: number }> = {
  hour: { ms: HOUR, label: "Hour", says: "in the last hour", step: 10 * MINUTE },
  day: { ms: 24 * HOUR, label: "Day", says: "in the last day", step: 3 * HOUR },
  week: { ms: 7 * 24 * HOUR, label: "Week", says: "in the last week", step: 24 * HOUR },
};

/** What a row came to. Only `made`, `changed` and `deleted` are changes; a call that failed changed nothing. */
export type Did = "looked" | "made" | "changed" | "deleted" | "opened" | "asked" | "refused";

const MAKES = /^(make|create|add|start|branch|upload|invite)\b/;

export function didOf(e: AuditEvent): Did {
  if (e.decision === "deny") return "refused";
  if (e.status >= 400) return e.decision.startsWith("ask") ? "asked" : "looked";
  if (e.action === "reveal") return "opened";
  if (e.action === "delete" || e.method === "DELETE") return "deleted";
  if (e.action === null || e.action === "read" || e.action === "scan" || e.method === "GET") return "looked";
  return e.resource?.startsWith("new in ") || MAKES.test(phraseOf(e.method, e.route, e.action, e.product)) ? "made" : "changed";
}

/** Whether a row is a connection's own work: not a change to the connection itself. */
export const isWork = (e: AuditEvent) => e.grant_id !== null && e.source !== "access" && e.source !== "leak";

/** What a row was about, with what draws it. `key` is the same for everything under one resource. */
export interface Touched {
  key: string;
  product: string | null;
  kind?: NonNullable<ReturnType<typeof aboutAsk>>["kind"];
  logo?: Logo;
  project?: WorkspaceProject;
  /** Its card's name; none while it isn't known, or once it's gone. */
  name?: string;
  href?: string;
}

/** The kinds a product's things are drawn as, where no canvas has the thing any more. */
const DRAWN: Record<string, NonNullable<Touched["kind"]>> = { postgres: "postgres", redis: "redis", sqlite: "sqlite", mysql: "mysql", storage: "bucket", streams: "stream", queues: "queue", nosql: "nosql", search: "search", tasks: "tasks", code: "repo", apps: "service", secrets: "secrets", mcp: "mcp_upstream" };

export function touchedBy(e: AuditEvent, known: Pick<WorkspaceState, "status" | "projects" | "inventory">, names: Pick<Names, "thing">): Touched {
  const fresh = !e.resource || e.resource.startsWith("new in ");
  const about = fresh ? null : aboutAsk({ product: e.product, resource: e.resource, method: "GET", route: e.route, action: e.action, environment: null } as Approval, known);
  // A repository's name has a slash of its own; anything else's is a part of it.
  const whole = fresh ? "" : e.product === "code" ? e.resource! : e.resource!.split("/")[0];
  return {
    key: `${e.product}:${whole}`,
    product: e.product,
    kind: about?.kind ?? (e.product ? DRAWN[e.product] : undefined),
    logo: about?.logo,
    project: about?.project,
    name: fresh ? undefined : called(e.product, whole, names).name,
    href: about?.href,
  };
}

/** Some of a lane's rows that stand too close to tell apart, drawn as one. Newest first. */
export interface Bead {
  /** Where it stands, 0 at the window's start and 1 now; a little inside the lane's ends. */
  at: number;
  rows: AuditEvent[];
}
export interface Lane {
  /** Everything it only looked at, counted in as many columns as the lane has. */
  bars: { at: number; count: number; key: string }[];
  beads: Bead[];
}

/**
 * One connection's rows on a lane `width` wide. `keyOf`: what a row was about, for the colour of the
 * column it's in (the one that has most of it). Beads keep `apart` pixels between them, and `edge` to the lane's ends.
 */
export function laneOf(rows: AuditEvent[], from: number, to: number, width: number, keyOf: (e: AuditEvent) => string, { column = 5, apart = 30, edge = 17 } = {}): Lane {
  const columns = Math.max(1, Math.floor(width / column));
  const place = (e: AuditEvent) => Math.min(1, Math.max(0, (e.at - from) / (to - from)));
  const looked = new Map<number, Map<string, number>>();
  const beads: (Bead & { x: number })[] = [];
  for (const e of [...rows].filter((r) => r.at >= from).sort((a, b) => b.at - a.at)) {
    const at = place(e);
    if (didOf(e) === "looked") {
      const i = Math.min(columns - 1, Math.floor(at * columns));
      const of = looked.get(i) ?? new Map<string, number>();
      of.set(keyOf(e), (of.get(keyOf(e)) ?? 0) + 1);
      looked.set(i, of);
      continue;
    }
    const x = Math.min(width - edge, Math.max(edge, at * width));
    const last = beads.at(-1);
    if (last && last.x - x < apart) last.rows.push(e);
    else beads.push({ at: x / width, x, rows: [e] });
  }
  const bars = [...looked].map(([i, of]) => {
    const most = [...of].sort((a, b) => b[1] - a[1])[0][0];
    return { at: (i + 0.5) / columns, count: [...of.values()].reduce((a, b) => a + b, 0), key: most };
  });
  return { bars: bars.sort((a, b) => a.at - b.at), beads: beads.map(({ at, rows }) => ({ at, rows })) };
}

/** Where the lanes' lines stand: round moments of the viewer's own clock, none so near now that its label runs into it. */
export function linesOf(span: Span, to: number): number[] {
  const { ms, step } = SPANS[span];
  const zone = new Date(to).getTimezoneOffset() * MINUTE;
  const out: number[] = [];
  for (let t = Math.ceil((to - ms - zone) / step) * step + zone; t < to - step * 0.45; t += step) out.push(t);
  return out;
}

export const plural = (n: number, one: string) => `${n.toLocaleString("en-US")} ${one}${n === 1 ? "" : "s"}`;

/** What all of them did, for the top of the page: "14 changes in the last day", and what that's made of. */
export function sumOf(rows: AuditEvent[], span: Span): { title: string; parts: string[] } {
  const by = new Map<Did, number>();
  for (const e of rows) by.set(didOf(e), (by.get(didOf(e)) ?? 0) + 1);
  const n = (d: Did) => by.get(d) ?? 0;
  const changes = n("made") + n("changed") + n("deleted");
  const parts = [
    n("made") && `${n("made")} made`,
    n("changed") && `${n("changed")} changed`,
    n("deleted") && `${n("deleted")} deleted`,
    n("opened") && `${plural(n("opened"), "secret")} opened`,
    n("refused") && `${n("refused")} refused`,
    n("looked") && plural(n("looked"), "look"),
  ].filter((p): p is string => !!p);
  return { title: `${changes ? plural(changes, "change") : "No changes"} ${SPANS[span].says}`, parts };
}
