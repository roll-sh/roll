import type { BotAction, BotRequest, PlatformAsk } from "./bots-api";
import { carriedLines, carriedSaid, fieldLines, pathLines, type SentLine } from "./sent";

/**
 * A bot's work on roll's platform in plain words (docs/code/bots.md §5.14): the one line of a card
 * that asks ("Create Redis cache in project Shop") and a receipt's ("Made Redis rds_1 in Shop"); the
 * setting's are `lib/bot-reach.ts`), and what the call sends, field by field. No route or tool name
 * reaches the surface while there are words for it: the call's machinery stays in a tooltip.
 */

/** What a product's thing is called in a sentence. */
const THING: Record<string, string> = {
  apps: "service",
  postgres: "Postgres",
  redis: "Redis",
  sqlite: "SQLite database",
  mysql: "MySQL database",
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
  code: "repo",
  mcp: "MCP server",
};

/** A workspace resource kind (a receipt's `<kind>:<id>` link) in a sentence. */
const KIND: Record<string, string> = { service: "service", bucket: "bucket", stream: "stream", queue: "queue", tasks: "task queue", search: "search cluster", nosql: "NoSQL database", postgres: "Postgres", redis: "Redis", sqlite: "SQLite database", mysql: "MySQL database", repo: "repo" };

const thing = (product: string) => THING[product] ?? product;

/** The parts of a platform card's line, for the card to set the names apart. */
export interface AskLine {
  /** "Create", "Delete", "Lend"… */
  verb: string;
  /** "Redis", "service"…; empty when the verb is the whole line (an action the card doesn't know). */
  thing: string;
  /** The verb says it all ("Run a Redis command"): what it acts on stands after a dot. */
  apart: boolean;
  /** The name it gives or the id it acts on; null when the call names none. */
  name: string | null;
  /** "to service svc_web", "to production"… after the name. */
  to: string | null;
  /** The project it goes in, for a make. */
  project: string | null;
  /** The environment it acts in ("production"), when the call names one. */
  environment: string | null;
  /** The value it hands on is never shown, to the bot or here. */
  hidden: boolean;
  /** The call itself, for a tooltip: "DELETE /v1/redis/databases/{id}, tool redis_delete_database". */
  call: string | null;
  /** It read something from outside before it asked (the card says so once, and links the details). */
  outside: boolean;
  /** The bot gets what's secret in the call's answer. */
  reveals: boolean;
  /** Deleting, or handing out a credential: Yes is the danger button. */
  danger: boolean;
}

/** Where the person reads an approval's arguments and decides it (`components/access/waiting.tsx`). */
export const approvalHref = (approval: string) => `/dashboard/access/approvals?id=${encodeURIComponent(approval)}`;

/** roll-access's summary ends with the call: "(DELETE /v1/redis/databases/{id}, tool redis_delete_database)". */
const CALL = /\s*\(((GET|POST|PUT|PATCH|DELETE) [^)]*)\)\s*$/;
/** A lend's summary: "lend redis rds_1 to service svc_web (value not shown)…". */
const LEND = /^lend (\S+) (\S+?)(?: \S+)?(?: in \S+)? to service (\S+) \(value not shown\)/;

export function askLine(r: Pick<BotRequest, "title" | "body"> & { platform: PlatformAsk }): AskLine {
  const p = r.platform;
  const summary = (r.body.split("\n")[0] || r.title.replace(/^@\S+ asks to: /, "")).trim();
  const call = CALL.exec(summary);
  const method = call?.[2] ?? null;
  const danger = p.action === "delete" || p.action === "reveal" || /\b(delete|reveal)\b/.test(p.call?.covers ?? "");
  const base = { name: p.resource, apart: false, to: null, project: null, environment: p.environment ?? null, hidden: false, call: call?.[1] ?? null, outside: p.outside === true, reveals: false, danger };
  const lend = LEND.exec(summary);
  if (lend) return { ...base, verb: "Lend", thing: thing(lend[1]), name: lend[2], to: `to service ${lend[3]}`, hidden: true };
  const bot = /^@(\S+) asks to:/.exec(r.title)?.[1];
  const what = thing(p.product);
  const does = p.call?.does;
  if (does && p.creates) return { ...base, verb: does, thing: "", name: p.name ?? null, project: p.project ?? null };
  if (does) return { ...base, verb: does, thing: p.resource ? what : "", apart: true, reveals: p.action === "reveal" };
  switch (p.action) {
    case "write":
      // A make names what it makes and where (the server's `creates`, `name`, `project`); an older
      // server's says only that it's a POST with no resource.
      return p.creates || (method === "POST" && !p.resource) ? { ...base, verb: "Create", thing: what, name: p.name ?? null, project: p.project ?? null } : { ...base, verb: "Change", thing: what };
    case "delete":
      return { ...base, verb: "Delete", thing: what };
    case "deploy":
      // A make that ships at once (a service from a repo goes to production as it's made): what it
      // makes and where, never the gate's placeholder ("new in prj_…").
      return p.creates ? { ...base, verb: "Create and deploy", thing: what, name: p.name ?? null, project: p.project ?? null } : { ...base, verb: "Deploy", thing: what };
    case "reveal":
      return { ...base, verb: bot ? `Give @${bot} the password of` : "Show the password of", thing: what };
    case "admin":
      return { ...base, verb: "Change who can use", thing: what };
    case "read":
    case "scan":
      return { ...base, verb: "Read", thing: what };
    default: {
      // An action this card doesn't word: the server's own line, without its route.
      const words = summary.replace(CALL, "").trim();
      return { ...base, verb: words ? words[0].toUpperCase() + words.slice(1) : "Do this", thing: "", name: null };
    }
  }
}

/** The line as one string ("Lend Redis rds_1 to service svc_web, value not shown"), for a label or a record. */
export function askText(a: AskLine): string {
  return [a.verb, a.apart && a.thing ? `· ${a.thing}` : a.thing || null, a.name, a.to, a.project && `in project ${a.project}`].filter(Boolean).join(" ") + (a.environment ? ` · ${a.environment}` : "") + (a.hidden ? ", value not shown" : "");
}

/** Whether the card shows all the call does. Nobody says yes to less: that takes the approvals page. */
export const showsAll = (p: PlatformAsk): boolean => p.partial === false && !!p.call;

/** The answers a card offers here: a no always, a yes only to what it shows whole. */
export const optionsOf = (r: BotRequest): BotRequest["options"] => (!r.platform || showsAll(r.platform) ? r.options : r.options.filter((o) => o.id === "decline"));

/** Everything a call sends, a line each: what changes what it does, what its path names beside the thing the card names, then its fields. */
export function sentOf(p: PlatformAsk): SentLine[] {
  const c = p.call;
  if (!c) return [];
  const lines: SentLine[] = [...carriedSaid(c.carries).map((value) => ({ name: "", value, said: true })), ...(c.does ? [] : [{ name: "request", value: `${c.method} ${c.path}`, said: false }]), ...pathLines(c, p.resource, p.environment), ...carriedLines(c.carries)];
  if (c.args === null || c.args === undefined) return c.size > 0 ? [...lines, { name: "sends", value: `${c.size} characters, too long to show here`, said: true }] : lines;
  // A new thing's name stands in the card's line already.
  const { name, ...rest } = c.args as { name?: unknown };
  return [...lines, ...fieldLines(p.creates && name !== undefined && name === p.name ? rest : c.args)];
}

/** How an answered card ends, in the chat where it was. */
export function askOutcome(r: BotRequest): string | null {
  if (!r.platform || r.state === "open") return null;
  if (r.state === "expired") return "Nobody answered in time. Nothing changed.";
  if (r.state === "withdrawn") return "It no longer needs this.";
  const by = r.answered_by ? `@${r.answered_by}` : "You";
  return r.answer?.option && r.answer.option !== "decline" ? `${by} said yes` : `${by} said no. Nothing changed.`;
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
