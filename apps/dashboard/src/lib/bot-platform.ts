import type { BotAction, BotRequest, PlatformAsk } from "./bots-api";

/**
 * A bot's work on roll's platform in plain words (docs/code/bots.md §5.14): the one line of a card
 * that asks ("Create Redis cache in project Shop"), a receipt's ("Made Redis rds_1 in Shop"), and
 * (the setting's are `lib/bot-reach.ts`). No route, tool or rule name reaches the surface: the
 * call's machinery stays in a tooltip.
 */

/** What a product's thing is called in a sentence. */
const THING: Record<string, string> = {
  apps: "service",
  postgres: "Postgres",
  redis: "Redis",
  storage: "bucket",
  streams: "stream",
  nosql: "NoSQL database",
  queues: "queue",
  tasks: "task queue",
  search: "search cluster",
  secrets: "secrets",
  workspace: "project",
  previews: "preview",
  observability: "logs",
};

/** A workspace resource kind (a receipt's `<kind>:<id>` link) in a sentence. */
const KIND: Record<string, string> = { service: "service", bucket: "bucket", stream: "stream", queue: "queue", tasks: "task queue", search: "search cluster", nosql: "NoSQL database", postgres: "Postgres", redis: "Redis", repo: "repo" };

const thing = (product: string) => THING[product] ?? product;

/** The parts of a platform card's line, for the card to set the names apart. */
export interface AskLine {
  /** "Create", "Delete", "Lend"… */
  verb: string;
  /** "Redis", "service"… */
  thing: string;
  /** The name it gives or the id it acts on; null when the call names none. */
  name: string | null;
  /** "to service svc_web", "to production"… after the name. */
  to: string | null;
  /** The project it goes in, for a make. */
  project: string | null;
  /** The value it hands on is never shown, to the bot or here. */
  hidden: boolean;
  /** The call itself, for a tooltip: "DELETE /v1/redis/databases/{id}, tool redis_delete_database". */
  call: string | null;
  /** It read something from outside before it asked (the card says so once). */
  outside: boolean;
}

/** roll-access's summary ends with the call: "(DELETE /v1/redis/databases/{id}, tool redis_delete_database)". */
const CALL = /\s*\(((GET|POST|PUT|PATCH|DELETE) [^)]*)\)\s*$/;
/** A lend's summary: "lend redis rds_1 to service svc_web (value not shown)…". */
const LEND = /^lend (\S+) (\S+?)(?: \S+)?(?: in \S+)? to service (\S+) \(value not shown\)/;

export function askLine(r: Pick<BotRequest, "title" | "body"> & { platform: PlatformAsk }): AskLine {
  const p = r.platform;
  const summary = (r.body.split("\n")[0] || r.title.replace(/^@\S+ asks to: /, "")).trim();
  const call = CALL.exec(summary);
  const method = call?.[2] ?? null;
  const base = { name: p.name ?? p.resource, to: null, project: null, hidden: false, call: call?.[1] ?? null, outside: /flow guard asks because/.test(r.body) };
  const lend = LEND.exec(summary);
  if (lend) return { ...base, verb: "Lend", thing: thing(lend[1]), name: lend[2], to: `to service ${lend[3]}`, hidden: true };
  const what = thing(p.product);
  const env = p.environment ? (p.environment === "production" ? "production" : `${p.environment}`) : null;
  switch (p.action) {
    case "write":
      return method === "POST" && !p.resource ? { ...base, verb: "Create", thing: what, project: p.project ?? null } : { ...base, verb: "Change", thing: what, to: env ? `in ${env}` : null };
    case "delete":
      return { ...base, verb: "Delete", thing: what };
    case "deploy":
      return { ...base, verb: "Deploy", thing: what, to: env ? `to ${env}` : null };
    case "reveal":
      return { ...base, verb: "Show the credentials of", thing: what, hidden: false };
    case "admin":
      return { ...base, verb: "Change who can use", thing: what };
    default:
      return { ...base, verb: "Read", thing: what };
  }
}

/** The line as one string ("Lend Redis rds_1 to service svc_web, value not shown"), for a label or a record. */
export function askText(a: AskLine): string {
  return [a.verb, a.thing, a.name, a.to, a.project && `in project ${a.project}`].filter(Boolean).join(" ") + (a.hidden ? ", value not shown" : "");
}

/** How an answered card ends, in the chat where it was. */
export function askOutcome(r: BotRequest): string | null {
  if (!r.platform || r.state === "open") return null;
  if (r.state === "expired") return "Nobody answered in time. Nothing changed.";
  if (r.state === "withdrawn") return "It no longer needs this.";
  const by = r.answered_by ? `@${r.answered_by}` : "You";
  return r.answer?.option === "approve" ? `${by} said yes` : `${by} said no. Nothing changed.`;
}

/** A `resource.created` receipt's parts: "Made redis rds_1 in Shop" with its canvas link. */
export interface MadeLine {
  thing: string;
  id: string;
  project: string | null;
}

const MADE = /^Made (\S+) (\S+)(?: in (.+))?$/;

export function madeLine(a: Pick<BotAction, "kind" | "text" | "link">): MadeLine | null {
  if (a.kind !== "resource.created") return null;
  const m = MADE.exec(a.text);
  if (!m) return null;
  const kind = /[?&]resource=([^:&]+):/.exec(a.link ?? "")?.[1] ?? m[1];
  return { thing: KIND[kind] ?? thing(m[1]), id: m[2], project: m[3] ?? null };
}
