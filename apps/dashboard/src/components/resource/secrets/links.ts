import { SECRET_KEY, type LinkField, type LinkMode } from "@/lib/secrets-api";
import type { Values } from "./signs";

/** Whose login a value is, in the order they're offered: one of the secret's own, a new one for each reader, or the one that's there. Nothing where there's nothing to choose. */
export function logins(fields: readonly LinkField[]): LinkMode[] {
  const issued = fields.filter((f) => !f.modes.includes("live"));
  const made = (["managed", "dynamic"] as const).filter((m) => issued.some((f) => f.modes.includes(m)));
  return made.length ? [...made, ...(issued.some((i) => fields.some((f) => f.modes.includes("live") && f.suggest === i.suggest)) ? (["live"] as const) : [])] : [];
}
/** What it gives with that login. The login that's there isn't offered beside one of its own. */
export function gives(fields: readonly LinkField[], login?: LinkMode): LinkField[] {
  if (!login) return [...fields];
  if (login === "live") return fields.filter((f) => f.modes.includes("live"));
  return fields.filter((f) => f.modes.includes(login) || (f.modes.includes("live") && !fields.some((i) => !i.modes.includes("live") && i.suggest === f.suggest)));
}
export const modeOf = (f: LinkField, login?: LinkMode): LinkMode => (login && f.modes.includes(login) ? login : f.modes[0]);

/** What else a link of its sort has to know. */
export type Also = {
  id: string;
  label: string;
  placeholder?: string;
  hint?: string;
  lines?: boolean;
  /** One of these, instead of typing; the first is what it starts as. */
  options?: readonly (readonly [string, string])[];
  /** What the server gives when it isn't said, so it isn't: the same link said another way would be a new login. */
  unsaid?: string;
  wrong?: (v: string) => string | undefined;
};
const list = (typed: string) => typed.split(/[\s,]+/).filter(Boolean);
const NAME = /^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$/;
const lasts = ([15, 60, 480, 1440, 10080] as const).map((m) => [String(m), m < 60 ? "15 minutes" : m < 1440 ? (m === 60 ? "1 hour" : "8 hours") : m === 1440 ? "1 day" : "7 days"] as const);
/** What a login roll makes there may do; the first is what it starts as, and what the server gives when it isn't said. */
const rights: Record<string, readonly (readonly [string, string])[]> = {
  postgres: [["write", "Read and change"], ["read", "Only read"]],
  // The server gives `write`. More than reading is for an admin of the bucket to give, so it's asked for.
  bucket: [["read", "Read files"], ["write", "Read, add and delete files"]],
  queue: [["configure", "Send, take and make queues"], ["write", "Send and take"], ["read", "Only take"]],
  search: [["data", "Read and change"], ["read", "Only read"]],
};

/** `contents:read, pull_requests:write` as GitHub has it. */
function permissions(typed: string): Record<string, string> | undefined {
  const out: Record<string, string> = {};
  for (const part of typed.split(",").map((p) => p.trim()).filter(Boolean)) {
    const [, what, level] = /^([a-z_]{1,64})\s*:\s*(read|write|admin)$/.exec(part) ?? [];
    if (!what) return undefined;
    out[what] = level;
  }
  return out;
}
function rules(typed: string): object[] | undefined {
  try {
    const v: unknown = JSON.parse(typed);
    return Array.isArray(v) && v.length > 0 && v.every((r) => r && typeof r === "object" && !Array.isArray(r)) ? v : undefined;
  } catch {
    return undefined;
  }
}

export function alsoAsks(kind: string, login: LinkMode | undefined, fields: readonly string[], v: Values): Also[] {
  const out: Also[] = [];
  const each = login === "dynamic";
  if (rights[kind] && login && login !== "live") out.push({ id: "permission", label: "It may", options: rights[kind], unsaid: kind === "bucket" ? "write" : rights[kind][0][0] });
  if (kind === "mongodb_atlas") {
    const must = fields.includes("connection_string");
    out.push({ id: "cluster", label: "Cluster", placeholder: "Cluster0", hint: must ? undefined : "Empty for every cluster", wrong: (x) => (!x ? (must ? "Which one the address is for" : undefined) : /^[A-Za-z0-9][A-Za-z0-9-]{0,63}$/.test(x) ? undefined : "Letters, digits and -") });
  }
  if (each && (kind === "snowflake" || kind === "mongodb_atlas")) out.push({ id: "roles", label: "Its roles", placeholder: kind === "snowflake" ? "ANALYST" : "readWrite@shop", hint: "Empty for all the account may give" });
  if (kind === "github_app") {
    out.push({ id: "repositories", label: "Only for", placeholder: "storefront", hint: "Repositories, with a comma between. Empty for all it's installed on", wrong: (x) => (list(x).every((r) => /^[A-Za-z0-9._-]{1,100}$/.test(r)) ? undefined : "The names alone, without the owner") });
    out.push({ id: "permissions", label: "It may", placeholder: "contents:read", hint: "Empty for all the app may do", wrong: (x) => (permissions(x) ? undefined : "Like contents:read, issues:write") });
  }
  if (kind === "kubernetes") {
    out.push({ id: "namespace", label: "Namespace", placeholder: "ci", wrong: (x) => (NAME.test(x) ? undefined : x ? "Small letters, digits and -" : "Say which one") });
    out.push({ id: "account", label: "Logs in as", options: [["existing", "An account that's there"], ["generated", "One made for each reader"]] });
    if (v.account === "generated") {
      out.push({ id: "role_rules", label: "What it may do", lines: true, placeholder: '[{"apiGroups": [""], "resources": ["pods"], "verbs": ["get"]}]', wrong: (x) => (rules(x) ? undefined : "Kubernetes rules, as JSON") });
      out.push({ id: "cluster_wide", label: "Where", options: [["", "In its namespace"], ["yes", "In the whole cluster"]] });
    } else out.push({ id: "service_account", label: "Account", placeholder: "deployer", wrong: (x) => (x.length <= 253 && x.split(".").every((p) => NAME.test(p)) ? undefined : x ? "Small letters, digits, - and ." : "Say which one") });
    out.push({ id: "audiences", label: "Audiences", placeholder: "https://example.com", hint: "Empty for the cluster itself", wrong: (x) => (list(x).length <= 10 ? undefined : "10 at most") });
  }
  if (kind === "saas") out.push({ id: "rotate_days", label: "A new one", options: [["30", "Every 30 days"], ["7", "Every 7 days"], ["90", "Every 90 days"], ["", "When somebody asks"]] });
  // GitHub ends its tokens after an hour, and a cluster's last a day.
  if (each) out.push({ id: "ttl_minutes", label: "Each works for", options: lasts.filter(([m]) => +m <= (kind === "github_app" ? 60 : kind === "kubernetes" ? 1440 : 10080)).sort((a, b) => Number(b[0] === "60") - Number(a[0] === "60")) });
  return out;
}
/** What it starts as: the first of the options. */
export const saidOf = (also: readonly Also[], v: Values): Values => Object.fromEntries(also.map((a) => [a.id, (v[a.id] ?? a.options?.[0][0] ?? "").trim()]));
/** The link's `options`, nothing that wasn't said. */
export function optionsOf(also: readonly Also[], v: Values): Record<string, unknown> | undefined {
  const said = saidOf(also, v);
  const out: Record<string, unknown> = {};
  for (const { id, unsaid } of also) {
    const x = said[id];
    if (!x || id === "account" || x === unsaid) continue;
    out[id] = id === "ttl_minutes" || id === "rotate_days" ? +x : id === "cluster_wide" ? true : id === "permissions" ? permissions(x) : id === "role_rules" ? rules(x) : ["roles", "repositories", "audiences"].includes(id) ? list(x) : x;
  }
  return Object.keys(out).length ? out : undefined;
}

export const keyWrong = (key: string, others: readonly string[]) => (!SECRET_KEY.test(key) ? "Letters, digits and _, and no digit first" : others.includes(key) ? "Two of them have this name" : undefined);
/** The first of `VERCEL_TOKEN`, `VERCEL_TOKEN_2`… that nothing here has. */
export function freeName(name: string, taken: readonly string[]) {
  let free = name;
  for (let n = 2; taken.includes(free); n++) free = `${name}_${n}`;
  return free;
}
