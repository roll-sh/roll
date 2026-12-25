import type { AttackKind, BotKind, EnvironmentPut, FirewallRule, Sso } from "@/lib/apps-api";
import type { Env } from "./data";
import { listed } from "./model";

/** How somebody gets in. */
export type Way = "anyone" | "project" | "named" | "password" | "link" | "apps";
export const WHO: Record<Way, string> = { anyone: "Anyone", project: "People in this project", named: "People you name", password: "Whoever knows a password", link: "Whoever has a link", apps: "Only other apps" };
type Gate = Pick<Env, "sso" | "signed_in" | "password" | "callers" | "link" | "bypass">;
/** Every way that's open, the one that says most first. An older server only says that there's a gate, so without any other it's the link. */
export function waysOf(env: Gate & Pick<Env, "private">): Way[] {
  if (!env.private) return ["anyone"];
  const ways: Way[] = [];
  if (env.sso) ways.push("named");
  if (env.signed_in) ways.push("project");
  if (env.password) ways.push("password");
  if (env.link) ways.push("link");
  return ways.length ? ways : [env.callers?.length ? "apps" : "link"];
}
type Access = NonNullable<EnvironmentPut["access"]>;
/** What nobody has a copy of, so only the server can keep it. */
export type Kept = NonNullable<Access["keep"]>[number];
/** Which of them there are. A server from before `link` doesn't tell, and every change ends them. */
export const keptOf = (env: Gate, without?: Kept): Kept[] => {
  if (env.link === undefined) return [];
  const has: Record<Kept, unknown> = { token: env.link, password: env.password, bypass_sha256: env.bypass };
  return (Object.keys(has) as Kept[]).filter((k) => has[k] && k !== without);
};
/** What it is now, as it's written: whole, as the server drops whatever is left out. */
export const accessOf = (env: Gate, without?: Kept): Access | null => {
  const keep = keptOf(env, without);
  const now: Access = { ...(env.sso && { sso: env.sso }), ...(env.signed_in && { signed_in: true }), ...(env.callers?.length && { callers: env.callers }), ...(keep.length && { keep }) };
  return Object.keys(now).length ? now : null;
};
/** What the page shows until the server answers. */
export const shownOf = (a: Access | null, knows: boolean) => {
  const has = (k: Kept) => !!(a?.[k] || a?.keep?.includes(k));
  return { private: !!a, sso: a?.sso, signed_in: a?.signed_in, password: has("password") || undefined, callers: a?.callers, ...(knows && { link: a ? has("token") : undefined, bypass: a ? has("bypass_sha256") : undefined }) };
};

/** What `?roll_access=` is made of, 32 letters and numbers. */
export function newToken(): string {
  const letters = "abcdefghijklmnopqrstuvwxyz0123456789";
  let out = "";
  // 36 doesn't divide 256: without the bytes past 252 every letter is as likely.
  while (out.length < 32) for (const b of crypto.getRandomValues(new Uint8Array(48))) if (b < 252 && out.length < 32) out += letters[b % 36];
  return out;
}
/** Opens it once, and from then on a cookie does. */
export const linkTo = (url: string, token: string) => `${url.replace(/\/$/, "")}/?roll_access=${token}`;

export const PROVIDERS = [["google", "Google"], ["github", "GitHub"], ["sso", "Their company's sign-in"]] as const satisfies readonly (readonly [Sso["provider"], string])[];
const HOST = "[a-z0-9-]+(\\.[a-z0-9-]+)+";
const MAIL = new RegExp(`^[^\\s@,:*]+@${HOST}$`);
const DOMAIN = new RegExp(`^@${HOST}$`);
const GROUP = new RegExp(`^group:[^@,]+@${HOST}$`);
/** Whether a provider can say it of somebody. */
export const fits = (entry: string, by: Sso["provider"]) => MAIL.test(entry) || DOMAIN.test(entry) || (by === "github" && /^org:[a-z0-9-]+$/.test(entry)) || (by === "sso" && GROUP.test(entry));
/** Who somebody typed, or what's wrong with it. A group's name can have spaces. */
export function peopleIn(text: string, by: Sso["provider"]): string[] | string {
  const all = text.split(/[,\n]+/).map((x) => x.trim().toLowerCase()).filter(Boolean).flatMap((x) => (x.startsWith("group:") ? [x] : x.split(/\s+/)));
  if (!all.length) return "Say who, by their email address";
  const no = all.find((x) => !fits(x, by));
  if (!no) return [...new Set(all)];
  if (no.startsWith("org:")) return "Only GitHub knows who's in an organisation there";
  if (no.startsWith("group:")) return by === "sso" ? "A group is written as group:design@acme.com" : "Only a company's own sign-in knows its groups";
  return `${no} isn't an email address. Everybody at a company is @acme.com`;
}
/** "Everybody at acme.com". */
export function named(entry: string): string {
  const [, group, of] = entry.match(/^group:(.+)@(.+)$/) ?? [];
  if (group) return `${group} at ${of}`;
  if (entry.startsWith("org:")) return `Everybody in ${entry.slice(4)} on GitHub`;
  return entry.startsWith("@") ? `Everybody at ${entry.slice(1)}` : entry;
}

const BOTS: Record<BotKind, string> = { ai: "AI crawlers", search: "search engines", preview: "link previews", tools: "scripts and tools", verified: "crawlers that are who they say", spoofed: "crawlers under a false name" };
const ATTACKS: Record<AttackKind, string> = { scanners: "scanners", traversal: "path tricks", sqli: "SQL injection", xss: "script injection", rce: "attempts to run code" };
const DOES: Record<FirewallRule["action"], string> = { deny: "Turn away", allow: "Let in", challenge: "Check", limit: "Slow down", log: "Only count" };
/** One rule in words: what's done, on which path, to whom. */
export function ruleOf(r: FirewallRule): { does: string; path?: string; whom: string } {
  const field = (kind: string, f?: { name: string; contains?: string }) => (f ? [`with ${kind} ${f.name}${f.contains ? ` holding ${f.contains}` : ""}`] : []);
  const whom = [
    ...(r.bots ?? []).map((b) => BOTS[b]),
    ...(r.attacks ?? []).map((a) => ATTACKS[a]),
    ...(r.ips?.length ? [listed(r.ips.map((ip) => ip.replace(/\/(32|128)$/, "")))] : []),
    ...(r.user_agent ? [`clients that say "${r.user_agent}"`] : []),
    ...(r.methods?.length ? [`${r.methods.join(", ")} requests`] : []),
    ...field("the header", r.header),
    ...field("the cookie", r.cookie),
    ...field("the parameter", r.query),
  ];
  const by = r.key?.match(/^(header|cookie):(.+)$/);
  const past = r.action === "limit" ? [`past ${(r.per_minute ?? 60).toLocaleString("en-US")} a minute${by ? ` for each ${by[1]} ${by[2]}` : ""}`] : [];
  return { does: DOES[r.action], path: r.path, whom: [whom.length ? whom.join(", ") : r.path ? "" : "everybody", ...past].filter(Boolean).join(", ") };
}
/** An address or a network, as the firewall reads one. */
export function network(v: string): boolean {
  const [of, long, more] = v.split("/");
  if (more !== undefined || (long !== undefined && !/^\d{1,3}$/.test(long))) return false;
  const four = /^\d{1,3}(\.\d{1,3}){3}$/.test(of) && of.split(".").every((n) => Number(n) < 256);
  return four ? Number(long ?? 32) <= 32 : /^[\da-f:.]*:[\da-f:.]*$/i.test(of) && Number(long ?? 128) <= 128;
}
/** What's wrong with a rule that's typed. A word nobody knows would be left out, and the rule would turn away more than was meant. */
export function wrongIn(line: string): string | undefined {
  const [does, ...words] = line.split(/\s+/);
  if (!(does in DOES)) return `"${does.slice(0, 40)}" isn't known. A line starts with allow, deny, limit, challenge or log`;
  if (does === "limit" && !/^\d+(:\d+)?$/.test(words.shift() ?? "")) return "A limit says how many a minute, as limit 10 /login";
  const of = words.findIndex((w) => w.startsWith("ua="));
  const no = (of < 0 ? words : words.slice(0, of)).find((w) => !/^(\/|(method|ip|header|cookie|query|key|bots|attacks)=.)/.test(w));
  if (no) return `"${no.slice(0, 40)}" isn't known. It's a path, or one of method=, ip=, header=, cookie=, query=, bots=, attacks= and ua=`;
  if (!words.some((w) => !w.startsWith("key="))) return "Say which path, or whom";
}
/** Who a new rule can be about, without writing it as text. */
export const WHOM = [["", "Everybody"], ["ip", "An address"], ["ai", "AI crawlers"], ["spoofed", "Crawlers under a false name"], ["tools", "Scripts and tools"], ["attacks", "Attacks"]] as const;
