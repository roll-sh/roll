import { formatCount } from "@/lib/format-count";
import type { Binding, Queue, XDeath } from "@/lib/queues-api";
import { holdsFailed, works, type Client, type Lately, type Listed, type Login, type Queues } from "./data";

export { dated, day, keptFor, lasted, many, since, when, whenExactly, whyOf } from "../stream/words";
import { formatBytes } from "@/lib/roll-api";
import { keptFor, many, when, type Maker, type Opens } from "../stream/words";

const ages: Record<string, string> = { Y: "year", M: "month", D: "day", h: "hour", m: "minute", s: "second" };
/** What a number in a table comes to, where its name says what it counts: `x-delay: 5000` is 5 seconds. */
export function comesTo(name: string, value: unknown) {
  const key = name.replace(/^x-/, "");
  if (key === "max-age") {
    const [, n, unit] = /^(\d+)([YMDhms])$/.exec(String(value)) ?? [];
    return n && many(Number(n), ages[unit]);
  }
  if (typeof value !== "number" || !(value >= 0)) return;
  if (["message-ttl", "expires", "delay", "consumer-timeout"].includes(key)) return keptFor(value);
  if (key.endsWith("-bytes")) return formatBytes(value);
  if (key === "max-length") return `${value.toLocaleString("en-US")} ${value === 1 ? "message" : "messages"}`;
  if (key === "delivery-limit") return many(value, "try", "tries");
}

export type Standing = {
  /** How it stands, as a sentence without its end. */
  says: string;
  /** Only where somebody has to do something: messages wait, and nobody has taken one for five minutes. */
  bad?: boolean;
  /** More comes in than is taken. */
  grows?: boolean;
};
/** The server's own five minutes, less a step at each end. */
const whole = 285;
/** Fewer than this isn't a queue that grows. */
export const some = 50;
export const readers = (n: number) => many(n, "reader");

/** How a queue stands, from who reads it and what the last five minutes were. */
export function standing(q: Queue & { /** Unix seconds, from a server that knows since when nobody does. */ unread_since?: number | null }, lately?: Lately, now = Date.now()): Standing {
  const n = q.messages_ready;
  if (q.type === "stream") return { says: q.consumers ? readers(q.consumers) : "Nobody reads it right now" };
  if (holdsFailed(q)) return { says: n ? "Couldn't be worked on" : "Nothing failed" };
  if (!n) return { says: q.consumers ? `${readers(q.consumers)}, nothing waits` : "Empty, and nobody reads it" };
  const [first, last] = [lately?.[0], lately?.at(-1)];
  // Just after a start the server knows less than that, and an app that starts again is gone for a moment.
  const known = !!first && !!last && last.t - first.t >= whole && lately!.every((p) => p.ready > 0);
  const still = known && !lately!.some((p) => p.deliver > 0 || p.ack > 0);
  // It was read before: whoever knows its app knows whether that's as it should be.
  if (!q.consumers && works(q) && q.unread_since && now / 1000 - q.unread_since > whole) return { says: `Nobody has read it since ${when(q.unread_since * 1000, now)}`, bad: true };
  if (!q.consumers) return still && works(q) ? { says: "Nobody reads it", bad: true } : { says: "Nobody reads it right now" };
  if (still && n >= 100) return { says: q.consumers === 1 ? "Its reader takes nothing" : `Its ${readers(q.consumers)} take nothing`, bad: true };
  if (first && last && last.t > first.t) {
    const by = (last.ready - first.ready) / (last.t - first.t);
    if (last.ready - first.ready >= Math.max(some, first.ready / 100)) return { says: `Growing, ${readers(q.consumers)} can't keep up`, grows: true };
    if (first.ready - last.ready >= Math.max(some, first.ready / 100)) return { says: `${readers(q.consumers)}, empty in about ${lengthOf(n / -by)}` };
  }
  return { says: n >= some ? `${readers(q.consumers)} at work` : `${readers(q.consumers)}, keeping up` };
}
/** "4 minutes", "3 hours". */
export const lengthOf = (s: number) => (s < 90 ? "a minute" : s < 5400 ? many(Math.round(s / 60), "minute") : s < 129_600 ? many(Math.round(s / 3600), "hour") : many(Math.round(s / 86_400), "day"));

export type Stands = { q: Queue; how: Standing; lately?: Lately };
/** Every queue with how it stands: what needs somebody first, then failed messages, what grows, and the fullest. */
export function ranked({ list, lately }: Queues): Stands[] {
  const rank = ({ q, how }: Stands) => (how.bad ? 4 : holdsFailed(q) && q.messages_ready ? 3 : how.grows ? 2 : works(q) && !q.consumers && q.messages_ready ? 1 : 0);
  // What a stream keeps isn't waiting for anybody.
  const waits = (q: Queue) => (q.type === "stream" ? 0 : q.messages_ready);
  return list.map((q) => ({ q, how: standing(q, lately[q.name]), lately: lately[q.name] })).sort((a, b) => rank(b) - rank(a) || (rank(a) ? waits(b.q) - waits(a.q) : 0) || b.q.rates.publish - a.q.rates.publish || waits(b.q) - waits(a.q) || a.q.name.localeCompare(b.q.name));
}
/** "growing by 180 a minute", from what waited at two moments. Nothing: about the same, or too short a time to say. */
export function headed(from: number, to: number, seconds: number): string | undefined {
  const more = to - from;
  if (seconds < 30 || Math.abs(more) < Math.max(some, from / 100)) return;
  return `${more > 0 ? "growing" : "falling"} by ${formatCount(Math.round((Math.abs(more) / seconds) * 60))} a minute`;
}
/** Where all that waits to be worked on is headed: each queue by its own last minutes. */
export function allHeaded({ list, lately }: Queues): string | undefined {
  let [from, to, seconds] = [0, 0, 0];
  for (const q of list) {
    if (q.type === "stream" || holdsFailed(q)) continue;
    const [first, last] = [lately[q.name]?.[0], lately[q.name]?.at(-1)];
    // One that nobody measured moves nothing, and still waits.
    from += first?.ready ?? q.messages_ready;
    to += last?.ready ?? q.messages_ready;
    if (first && last) seconds = Math.max(seconds, last.t - first.t);
  }
  return headed(from, to, seconds);
}
/** What waits to be worked on, and what failed. */
export const waitingIn = (list: readonly Queue[]) => ({
  waiting: list.reduce((n, q) => n + (q.type === "stream" || holdsFailed(q) ? 0 : q.messages_ready), 0),
  failed: list.reduce((n, q) => n + (holdsFailed(q) ? q.messages_ready : 0), 0),
});

/** The queues whose failed messages come to this one. */
export function failedFrom(queue: string, list: readonly Listed[], bindings: readonly Binding[] = []): string[] {
  const key = (q: Listed) => q.arguments["x-dead-letter-routing-key"] ?? q.failed_key;
  const to = bindings.filter((b) => b.source && b.destination_type === "queue" && b.destination === queue);
  return list
    .filter((q) => {
      const x = q.dead_letter_exchange;
      if (x === null || q.name === queue) return false;
      if (x === "") return key(q) === queue;
      const by = to.filter((b) => b.source === x);
      // One exchange for the failed messages of many queues tells them apart by key.
      return by.length > 0 && (key(q) === undefined || by.some((b) => b.routing_key === key(q) || /[*#]/.test(b.routing_key)));
    })
    .map((q) => q.name);
}
export const listOf = (names: readonly string[], few = 2) => (names.length <= few ? names.join(" and ") : `${names.slice(0, few).join(", ")} and ${formatCount(names.length - few)} more`);
/** "9.7", "0.4", "less than 0.1". */
export const rate = (n: number) => (n > 0 && n < 0.05 ? "under 0.1" : n < 10 ? String(Math.round(n * 10) / 10) : formatCount(Math.round(n)));

/** A message as it's read, as it was sent, or as its bytes. */
export type Form = "read" | "raw" | "base64" | "hex";
export function formOf(body: string, binary: boolean, form: Exclude<Form, "read">) {
  if (form === "raw" || (form === "base64" && binary)) return body;
  const bytes = binary ? Uint8Array.from(atob(body), (c) => c.charCodeAt(0)) : new TextEncoder().encode(body);
  if (form === "base64") return btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(""));
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0"));
  return Array.from({ length: Math.ceil(hex.length / 16) }, (_, i) => hex.slice(i * 16, i * 16 + 16).join(" ")).join("\n");
}
const ends: Record<string, string> = { rejected: "its app refused it", expired: "it waited too long", maxlen: "the queue was full", delivery_limit: "it was tried too often" };
/** Why a message failed, from what the server wrote on it: "Failed in receipt.email: it was tried too often". */
export const triedOf = (d: XDeath) => `Failed in ${d.queue}: ${Object.hasOwn(ends, d.reason) ? ends[d.reason] : d.reason}${d.count > 1 ? `, ${many(d.count, "time")}` : ""}. It was sent ${d.exchange ? `through ${d.exchange}` : "straight there"}${d.routing_keys.length ? ` as ${listOf(d.routing_keys)}` : ""}.`;
/** What an app calls its connection, and else the login it came with. Neither is said to somebody who can't open messages. */
export const nameOfClient = (c: Pick<Client, "connection_name" | "user">) => c.connection_name || c.user || "An app";

/** What a pattern takes, where that's a plain beginning ("stock.…") or one name; else the pattern itself. */
export function takes(pattern: string): string {
  const [, name, end] = /^\^((?:[\w \-:/@]|\\[^\w\s])+)(\.\*\$?|\$)?$/.exec(pattern) ?? [];
  if (!name) return pattern;
  return name.replace(/\\(.)/g, "$1") + (end === "$" ? "" : "…");
}
/** Instead of an address whose login can't be told from the rest of it. */
const leftOut = "(address left out, it may have a login in it)";
/** An address without the login in it, and without the password of its key. With an "@" anywhere but right after a login, it's left out as a whole: a password can hold a "/", "?", "#" or "@" of its own. */
export function bare(address: string) {
  const [, scheme, login, rest] = /^([a-z][\w+.-]*:\/\/)([^]*)@([^@]*)$/i.exec(address) ?? [];
  if (login && /[/?#@\s]/.test(login)) return leftOut;
  const without = scheme ? scheme + rest : address;
  const cut = without.replace(/(?<=[?&])password=[^&]*&?/gi, "");
  return cut === without ? without : cut.replace(/[?&]$/, "");
}
/** What a server says, with no login of an address in it. A password can hold a space or a quote: then it goes on up to the "@". */
export const unsaid = (words: string) => words.replace(/[a-z][\w+.-]*:\/\/(?:(?:(?!:\/\/)[^])*@[^\s"'`<>]*|[^\s"'`<>]+)/gi, bare);
/** The definitions file, with or without the logins for other servers that its shovels and links hold in the clear, and how many of those have one. */
export function definitionsOf<T extends object>(all: T, plain: boolean): { file: T; held: number } {
  let held = 0;
  const cut = (v: unknown): unknown => {
    // Only an address: a queue may well be called "jobs?".
    if (typeof v === "string") {
      if (!v.includes("://")) return v;
      const address = v.trim();
      const without = /^[a-z][\w+.-]*:\/\//i.test(address) ? bare(address) : /@|password=/i.test(v) ? leftOut : address;
      return without === address ? v : without;
    }
    if (Array.isArray(v)) return v.map(cut);
    return v && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, typeof x === "string" && x && /passw|secret|token/i.test(k) ? "(left out)" : cut(x)])) : v;
  };
  const file = Object.fromEntries(
    Object.entries(all).map(([k, v]) => {
      if (!/parameters$/.test(k) || !Array.isArray(v)) return [k, v];
      return [
        k,
        v.map((p: unknown) => {
          const without = cut(p);
          if (JSON.stringify(without) === JSON.stringify(p)) return p;
          held++;
          return plain ? p : without;
        }),
      ];
    }),
  ) as T;
  return { file, held };
}
/** The server wants its `=` too. */
export function isBase64(s: string) {
  const text = s.replace(/\s+/g, "");
  return text.length % 4 === 0 && /^[A-Za-z0-9+/]*={0,2}$/.test(text);
}

/** The logins that are deleted with a host: those that work nowhere else. `ends`: the server does that. An older one leaves them. */
export function loginsGo(ends: boolean, logins?: { list: readonly Pick<Login, "own">[] }) {
  if (!ends) return "";
  if (!logins) return "The logins that only work here are deleted too. ";
  const n = logins.list.filter((l) => l.own).length;
  return n ? `${many(n, "login")} that only ${n === 1 ? "works" : "work"} here ${n === 1 ? "is" : "are"} deleted too. ` : "";
}

/** The logins that came along when the host was given to this project, whose old people may still have them. */
export function cameAlong(list: readonly Login[]) {
  const came = list.filter((l) => l.before);
  if (!came.length) return undefined;
  const one = came.length === 1;
  // One made for an app that's linked there: that link is the other project's, so it's only deleted here.
  const links = came.some((l) => l.link);
  const todo = one ? (links ? "It was made for an app that's linked there. Delete it to keep that app out." : "Give it a new password, or delete it.") : links ? "Give each a new password, or delete it. Those that Secrets made can only be deleted." : "Give each a new password, or delete those you don't need.";
  return { one, todo, says: `${one ? `The login ${came[0].name} is` : `${many(came.length, "login")} are`} from before this host was moved to this project. Whoever has ${one ? "its password" : "their passwords"} still gets in.` };
}

/** What a new password does to whoever has the old one. `ends`: the server ends what was made with it too. */
export function renewSays({ before, elsewhere }: Pick<Login, "before" | "elsewhere">, ends: boolean, disconnect: boolean) {
  return [
    "The old one is refused from then on.",
    before ? "It's from before this host was moved to this project, so apps connected with it are disconnected at once." : disconnect ? "Apps connected with it are disconnected at once." : "Apps that are connected stay until they connect again.",
    ends && "Its keys for the HTTP API end, and what it sends to web addresses stops until it's set up again.",
    elsewhere && "It's also used on other hosts, and is new there too.",
  ]
    .filter(Boolean)
    .join(" ");
}

export type HostAccess = {
  logins: Login[];
  /** Others can use it that aren't this host's alone. */
  more_logins: number;
  /** Keys for the HTTP API. */
  tokens: { id: string; name: string; login: string | null }[];
  webhooks: { name: string; queue: string; to: string | null; login: string | null }[];
};
/** What goes on opening a host once it's protected. Deleting a login ends its keys and what it sends on, too. */
export function hostOpens(a: HostAccess, end: (login: string) => string, maker: Maker): Opens {
  const own = a.logins.filter((l) => !l.link);
  const [links, more] = [a.logins.length - own.length, a.more_logins];
  const ends = (login: string | null) => own.some((l) => l.name === login);
  const sends = (w: { queue: string; to: string | null }) => `${w.queue} to ${w.to ?? "a web address"}`;
  const keys = a.tokens.filter((t) => !ends(t.login)).length;
  const others = a.webhooks.filter((w) => !ends(w.login));
  return {
    goes: own.map((l) => {
      const n = a.tokens.filter((t) => t.login === l.name).length;
      const to = a.webhooks.filter((w) => w.login === l.name);
      return { name: l.name, end: end(l.name), says: [maker(l.made_by, l.made_ms), n > 0 && `has ${many(n, "key")} for the HTTP API`, to.length > 0 && `sends ${listOf(to.map(sends))}`].filter(Boolean).join(", ").replace(/^[a-z]/, (c) => c.toUpperCase()) };
    }),
    also: [
      links > 0 && `${many(links, "login")} that Secrets made for linked apps ${links === 1 ? "goes" : "go"} on opening it.`,
      more > 0 && `${many(more, "login")} of several hosts ${more === 1 ? "goes" : "go"} on opening it. Only the people who run this roll can end ${more === 1 ? "that one" : "those"}.`,
      keys > 0 && `${many(keys, "key")} for the HTTP API of those ${keys === 1 ? "goes" : "go"} on too.`,
      others.length > 0 && `Messages go on from ${listOf(others.map(sends))}.`,
    ].filter((s) => s !== false),
  };
}
