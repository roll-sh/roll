import type { Finding, Sync, SyncField, SyncKind } from "@/lib/secrets-api";
import { toFix } from "@/lib/secrets-health";
import { agoMs } from "@/lib/time";
import { foundInCert } from "./certs";
import { foundInSource } from "./connections";
import { foundElse } from "./found";
import type { Project, Secret } from "./data";
import { stopped, type Stopped } from "./stopped";
import type { Mark } from "./ways";
import { listed, many, troubles, upper, when, type Trouble } from "./words";

/** One thing a sync's kind asks for. */
export type Ask = {
  id: string;
  label: string;
  placeholder: string;
  hint?: string;
  free: boolean;
  /** Seldom needed: behind "More". */
  more?: boolean;
  /** One of the folder's own secrets, which it signs in with. Never sent there itself. */
  key?: boolean;
  options?: readonly (readonly [string, string])[];
  /** Several of the options at once. */
  many?: boolean;
  start?: string;
};
type Said = Partial<Omit<Ask, "id">>;
/** Two ways to fill it in, of which one is taken: what each of them asks for. */
type Either = { label: string; of: readonly { id: string; name: string; asks: readonly string[]; hint?: string }[] };
type Its = { name: string; mark: Mark; group: Group; also?: string; says?: Record<string, Said>; either?: Either; to: (t: Read) => string | undefined };
type Read = (field: string) => string;

export const groups = ["Hosting", "CI", "Clouds and clusters", "Certificates", "Your own"] as const;
export type Group = (typeof groups)[number];

const token = (hint?: string): Said => ({ label: "Its token", hint });
const several = (...some: (string | false | undefined)[]) => some.filter(Boolean).join(", ");
const account: Said = { label: "Account id" };
const aws: Either = {
  label: "Signs in with",
  of: [
    { id: "role", name: "A role", asks: ["role"], hint: "roll takes it on for each send, so no AWS key is kept here" },
    { id: "key", name: "An access key", asks: ["access_key_id_key", "secret_access_key_key"] },
  ],
};
const awsSays: Record<string, Said> = { role: { label: "AWS role", hint: "Its name in this project" }, access_key_id_key: { label: "Access key id" }, secret_access_key_key: { label: "Secret access key" }, kms_key_id: { label: "KMS key", hint: "Empty for AWS's own" }, replica_regions: { label: "Copied to", hint: "Other regions, with a comma between" } };
const azure: Either = {
  label: "Signs in with",
  of: [
    { id: "none", name: "No secret", asks: [], hint: "Azure trusts this sync by its name. What to run there comes next" },
    { id: "secret", name: "A client secret", asks: ["client_secret_key"] },
  ],
};
const azureSays: Record<string, Said> = { tenant_id: { label: "Tenant" }, client_id: { label: "App registration", hint: "Its client id" }, client_secret_key: { label: "Client secret" } };

/** The kinds in people's words. What the server asks for and isn't here still shows, in its words. */
const all: Record<string, Its> = {
  vercel: {
    name: "Vercel", mark: "vercel", group: "Hosting",
    says: {
      team: { label: "Team", hint: "Only for a project in a team" },
      project: { label: "Project" },
      target: { label: "Into", options: [["production", "Production"], ["preview", "Preview"], ["development", "Development"]], many: true, start: "production" },
      token_key: token(),
      sensitive: { label: "Hidden there too", options: [["credentials", "Passwords and keys"], ["all", "All of them"], ["none", "None"]], start: "credentials" },
    },
    to: (t) => t("project"),
  },
  netlify: {
    name: "Netlify", mark: "netlify", group: "Hosting",
    says: { account: { label: "Account" }, site: { label: "Site id" }, context: { label: "Into", more: false, start: "all", options: [["all", "Everything"], ["production", "Production"], ["deploy-preview", "Deploy previews"], ["branch-deploy", "Branch deploys"], ["dev", "Local development"]] }, token_key: token() },
    to: (t) => t("site"),
  },
  render: { name: "Render", mark: "render", group: "Hosting", says: { service: { label: "Service id" }, token_key: { label: "Its API key" } }, to: (t) => t("service") },
  fly: { name: "Fly.io", mark: "fly", group: "Hosting", says: { token_key: token("A deploy token") }, to: (t) => t("app") },
  railway: {
    name: "Railway", mark: "railway", group: "Hosting",
    says: { service: { label: "Service id", more: false, hint: "Empty for the variables all of its services share" }, token_key: token(), token_kind: { label: "That token is of", options: [["project", "A project"], ["account", "An account"]], start: "project" } },
    to: (t) => t("service") || t("project"),
  },
  heroku: { name: "Heroku", mark: "cloud", group: "Hosting", says: { app: { label: "App" }, token_key: { label: "Its API key" } }, to: (t) => t("app") },
  digitalocean: { name: "DigitalOcean", mark: "digitalocean", group: "Hosting", also: "app platform", says: { component: { label: "Component", hint: "Empty for the whole app" }, token_key: token() }, to: (t) => several(t("app"), t("component")) },
  cloudflare: { name: "Cloudflare Workers", mark: "cloudflare", group: "Hosting", says: { account, script: { label: "Worker" }, token_key: token() }, to: (t) => t("script") },
  "cloudflare-pages": {
    name: "Cloudflare Pages", mark: "cloudflare", group: "Hosting",
    says: { account, project: { label: "Project" }, environment: { label: "Into", options: [["production", "Production"], ["preview", "Preview"]], start: "production" }, token_key: token("Allowed to write Pages") },
    to: (t) => t("project"),
  },
  supabase: { name: "Supabase", mark: "supabase", group: "Hosting", also: "edge functions", says: { project_ref: { label: "Project ref" }, token_key: token("A personal access token") }, to: (t) => t("project_ref") },

  github: {
    name: "GitHub", mark: "github", group: "CI", also: "actions dependabot",
    says: {
      repo: { label: "Repository", hint: "One that's on this project's canvas" },
      environment: { label: "GitHub environment", hint: "Empty for the whole repository", more: true },
      org: { label: "Organization" },
      repos: { label: "Its repositories", hint: "Those of this project, with a comma between" },
      secrets: { label: "For", options: [["actions", "Actions"], ["dependabot", "Dependabot"]], start: "actions" },
    },
    either: { label: "Into", of: [{ id: "repo", name: "A repository", asks: ["repo", "environment"] }, { id: "org", name: "An organization", asks: ["org", "repos"] }] },
    to: (t) => t("repo") || t("org"),
  },
  gitlab: {
    name: "GitLab CI", mark: "gitlab", group: "CI",
    says: { project: { label: "Project" }, environment_scope: { label: "GitLab environment", placeholder: "Every one", more: false }, token_key: token("With the api scope"), base_url: { label: "Your own GitLab" } },
    to: (t) => t("project"),
  },
  "azure-devops": {
    name: "Azure Pipelines", mark: "cloud", group: "CI", also: "devops",
    says: { ...azureSays, token_key: token("Variable Groups: read, create and manage") },
    either: { label: "Signs in with", of: [{ id: "token", name: "A token", asks: ["token_key"] }, { id: "app", name: "An app registration", asks: ["tenant_id", "client_id", "client_secret_key"] }] },
    to: (t) => t("group"),
  },
  circleci: { name: "CircleCI", mark: "circleci", group: "CI", says: { project: { label: "Project" }, token_key: token() }, to: (t) => t("project") },
  bitbucket: { name: "Bitbucket", mark: "bitbucket", group: "CI", also: "pipelines", says: { environment: { label: "Deployment", hint: "Its uuid. Empty for the whole repository" }, token_key: token() }, to: (t) => `${t("workspace")}/${t("repo")}` },

  "aws-ssm": { name: "AWS Parameter Store", mark: "cloud", group: "Clouds and clusters", also: "amazon ssm", says: { ...awsSays, prefix: { label: "Under", hint: "Starts and ends with /" } }, either: aws, to: (t) => t("prefix") },
  "aws-secrets-manager": { name: "AWS Secrets Manager", mark: "cloud", group: "Clouds and clusters", also: "amazon", says: { ...awsSays, secret_name: { label: "Secret", hint: "One secret that holds them all" } }, either: aws, to: (t) => t("secret_name") },
  "google-secret-manager": {
    name: "Google Secret Manager", mark: "google", group: "Clouds and clusters", also: "gcp cloud",
    says: { project: { label: "Project" }, prefix: { label: "Names there start with" }, workload_identity_provider: { label: "Identity provider" }, service_account_email: { label: "Service account" }, service_account_key: { label: "The account's key", hint: "The JSON file" } },
    either: { label: "Signs in with", of: [{ id: "none", name: "No key", asks: ["workload_identity_provider", "service_account_email"], hint: "Google trusts this sync by its name. What to run there comes next" }, { id: "key", name: "A service account's key", asks: ["service_account_key"] }] },
    to: (t) => t("project"),
  },
  "azure-key-vault": { name: "Azure Key Vault", mark: "cloud", group: "Clouds and clusters", says: { ...azureSays, vault: { label: "Vault" } }, either: azure, to: (t) => t("vault") },
  "azure-app-configuration": { name: "Azure App Configuration", mark: "cloud", group: "Clouds and clusters", says: { ...azureSays, store: { label: "Store" }, label: { label: "Label", hint: "Empty for none" }, prefix: { label: "Names there start with" } }, either: azure, to: (t) => several(t("store"), t("label")) },
  "vault-kv": {
    name: "Vault", mark: "vault", group: "Clouds and clusters", also: "hashicorp openbao",
    says: { address: { label: "Address" }, path: { label: "Secret", hint: "One secret that holds them all" }, mount: { label: "Mount" }, namespace: { label: "Namespace", hint: "Only in Vault Enterprise and HCP" }, token_key: token(), role_id: { label: "Role id" }, secret_id_key: { label: "Secret id" }, approle_mount: { label: "AppRole's mount", more: true }, ca_key: { label: "Its certificate authority", hint: "PEM, where its certificate isn't a public one" } },
    either: { label: "Signs in with", of: [{ id: "token", name: "A token", asks: ["token_key"] }, { id: "app", name: "AppRole", asks: ["role_id", "secret_id_key", "approle_mount"] }] },
    to: (t) => `${t("mount") || "secret"}/${t("path")}`,
  },
  kubernetes: {
    name: "Kubernetes", mark: "kubernetes", group: "Clouds and clusters",
    says: { server: { label: "API server" }, token_key: token("Of a service account"), ca_key: { label: "The cluster's CA", hint: "PEM. Most clusters have one of their own", more: false } },
    to: (t) => `${t("namespace")}/${t("secret")}`,
  },
  "terraform-cloud": { name: "Terraform Cloud", mark: "terraform", group: "Clouds and clusters", also: "hcp", says: { workspace_id: { label: "Workspace id" }, category: { label: "As", options: [["env", "Environment variables"], ["terraform", "Terraform variables"]], start: "env" }, token_key: token("A team's or a person's") }, to: (t) => t("workspace_id") },

  "aws-acm": { name: "AWS Certificate Manager", mark: "cloud", group: "Certificates", also: "acm amazon tls", says: awsSays, to: (t) => t("region") },
  "azure-keyvault-cert": { name: "Azure Key Vault", mark: "cloud", group: "Certificates", also: "tls", says: { ...azureSays, vault: { label: "Vault" }, certificate: { label: "Its name there" } }, either: azure, to: (t) => `${t("vault")}/${t("certificate")}` },
  "cloudflare-cert": { name: "Cloudflare", mark: "cloudflare", group: "Certificates", also: "tls zone", says: { zone: { label: "Zone id" }, token_key: token("SSL and Certificates: Edit") }, to: (t) => t("zone") },

  webhook: { name: "Webhook", mark: "webhook", group: "Your own", also: "endpoint url", says: { url: { label: "URL" }, recipient: { label: "Its public key", hint: "X25519, base64url. Values are sealed to it" } }, to: (t) => host(t("url")) },
  notify: { name: "Deploy hook", mark: "webhook", group: "Your own", also: "webhook url", says: { url: { label: "URL", hint: "Hears that something changed, and which names. Never a value" } }, to: (t) => host(t("url")) },
  "search-inference": { name: "Search", mark: "code", group: "Your own", to: (t) => `${t("endpoint")} in ${t("cluster")}` },
};
const host = (url: string) => (/^https?:\/\/([^/]+)/.exec(url)?.[1] ?? url);
const none: Its = { name: "", mark: "code", group: "Your own", to: () => undefined };
const its = (kind: string): Its => all[kind] ?? none;

const reads = (s: Pick<Sync, "target">): Read => (f) => {
  const v = (s.target ?? {})[f];
  return typeof v === "string" ? v : Array.isArray(v) ? v.join(", ") : v == null ? "" : String(v);
};
export const kindName = (kind: string, kinds: readonly SyncKind[] = []) => its(kind).name || kinds.find((k) => k.kind === kind)?.label || kind;
export const markOf = (kind: string) => its(kind).mark;
export const groupOf = (kind: string) => its(kind).group;
/** Where it goes, as somebody there would call it: `acme/storefront`, `shop/production`. */
export const goesTo = (s: Pick<Sync, "kind" | "target">) => its(s.kind).to(reads(s)) || Object.values(s.target ?? {}).find((v): v is string => typeof v === "string") || kindName(s.kind);
export const findKind = (k: SyncKind, query: string) => {
  const text = `${kindName(k.kind, [k])} ${k.label} ${its(k.kind).also ?? ""} ${its(k.kind).group}`.toLowerCase();
  return query.toLowerCase().split(/\s+/).every((q) => text.includes(q));
};

const isKey = (f: SyncField) => f.name.endsWith("_key");
/** What a kind asks for: the server's own fields, in people's words where there are any. */
export function asksOf(k: SyncKind): Ask[] {
  const { says = {}, either } = its(k.kind);
  const inOne = new Set(either?.of.flatMap((o) => o.asks));
  return k.fields.map((f): Ask => ({ id: f.name, label: f.label, placeholder: f.placeholder, free: !f.required && !(inOne.has(f.name) && !says[f.name]?.more), more: !f.required && !inOne.has(f.name), ...(isKey(f) && { key: true }), ...says[f.name] }));
}
export const eitherOf = (kind: string) => its(kind).either;
/** Which of the two a sync was made with. */
export const tookOf = (kind: string, target?: Sync["target"]) => {
  const e = its(kind).either;
  return (target && e?.of.filter((o) => o.asks.some((a) => target[a])).at(-1)?.id) ?? (e?.of.find((o) => !target || !o.asks.length) ?? e?.of[0])?.id;
};
/** What's asked for once one of the two is taken. */
export const askedFor = (k: SyncKind, took?: string) => {
  const e = its(k.kind).either;
  const other = new Set(e?.of.filter((o) => o.id !== took).flatMap((o) => o.asks));
  return asksOf(k).filter((a) => !other.has(a.id));
};
/** The secrets it signs in with. They stay here. */
export const keysOf = (s: Pick<Sync, "target">) => Object.entries(s.target ?? {}).flatMap(([k, v]) => (k.endsWith("_key") && typeof v === "string" && v ? [v] : []));

/** How a name is called there: `render` in syncs.rs. */
export function calledThere({ prefix, template, environment }: Pick<Sync, "prefix" | "template" | "environment">, key: string) {
  const all = { key, prefix, environment, ENVIRONMENT: environment.toUpperCase().replaceAll("-", "_") } as Record<string, string>;
  return (template || "{{prefix}}{{key}}").replace(/\{\{(\w+)\}\}/g, (m, k: string) => all[k] ?? m);
}

/** What changed here after the last send, as far as the list knows: a deleted name isn't in it. */
export function changedSince(s: Sync, secrets: readonly Secret[]): string[] {
  const kept = new Set(keysOf(s));
  return secrets.filter((x) => x.path === s.path && !kept.has(x.key) && (!s.keys || s.keys.includes(x.key)) && (x.cells[s.environment]?.updated_at ?? 0) > (s.last_synced_at ?? 0)).map((x) => x.key);
}

export type Fix = "token" | "trust" | "change" | "mine" | "remake" | "resume" | "wait";
export type Failure = { says: string; fix: Fix; /** The secret it signs in with that's wrong. */ key?: string; /** Names that stayed here, and why. */ left?: { key: string; why: string }[]; /** What the server said, where the sentence leaves some of it out. */ raw?: string };

/** What a failed send means. The platform's own message is never kept, only its status and code. */
export function failure(s: Pick<Sync, "kind" | "target">, error: string, kinds?: readonly SyncKind[]): Failure {
  const name = kindName(s.kind, kinds);
  const [key] = keysOf(s);
  if (error.startsWith("not synced: ")) {
    const left = error.slice(12).split("; ").map((p) => /^([A-Za-z_][\w]*): ([\s\S]*)$/.exec(p)).flatMap((m) => (m ? [{ key: m[1], why: m[2] }] : []));
    const own = left.length === 1 && theirs(left[0].why);
    if (left.length) return { says: own ? `${name} has a ${left[0].key} of its own` : left.length === 1 ? `${left[0].key} wasn't sent` : `${left.length} names weren't sent`, fix: "change", left };
  }
  if (/make the sync again$/.test(error)) return { says: "Whoever set it up may not send them any more", fix: "mine" };
  const unset = /^([A-Za-z_]\w*) isn't set in /.exec(error)?.[1];
  if (unset) return { says: `${unset} isn't set here`, fix: "token", key: unset };
  if (/didn't give roll a token|couldn't assume /.test(error)) return { says: `${cloudOf(s.kind)} doesn't trust roll yet`, fix: "trust", raw: error };
  if (key && /: (?:signing in|the token request): /.test(error)) return { says: `${name} refused ${key}`, fix: "token", key, raw: error };
  const status = Number(/(?:: |answered |\b)([45]\d\d)\b/.exec(error)?.[1]);
  if (status === 401 || status === 403) return { says: key ? `${name} refused ${key}` : `${name} refused it`, fix: key ? "token" : "change", key, raw: error };
  if (status === 404) return { says: `${name} has no ${goesTo(s)}`, fix: "change", raw: error };
  if (status === 429) return { says: `${name} asked to wait`, fix: "wait", raw: error };
  if (status >= 500 || /timed? ?out|unreachable|connect/i.test(error)) return { says: `${name} didn't answer`, fix: "wait", raw: error };
  return { says: `${name} didn't take them`, fix: "change", raw: error };
}
/** A name that was there before roll came is never written over. */
export const theirs = (why: string) => /roll didn't (make|create) it/.test(why);
export const cloudOf = (kind: string) => (kind.startsWith("azure") ? "Azure" : kind.startsWith("google") ? "Google" : kind.startsWith("aws") ? "AWS" : "Your cloud");

/** What Health found about a sync, under the name of where it goes: its `key` is the sync's id. */
export function foundInSync(all: readonly Finding[], kinds?: readonly SyncKind[], s?: Sync): Trouble["sync"] {
  const [f] = all;
  const m = (re: RegExp) => re.exec(f?.detail ?? "");
  const said = (kind: string, says: string) => ({ name: s ? goesTo(s) : kindName(kind, kinds), says: upper(says) });
  if (f?.issue === "sync_stopped") {
    const now = s && stateOf(s, kinds);
    if (now?.says) return said(s!.kind, now.says);
    const d = m(/^(\S+) sync stopped: ([\s\S]*)$/);
    if (!d) return undefined;
    const then = stateOf({ kind: d[1], target: {}, ...(/make the sync again$/.test(d[2]) ? { status: "error", error: d[2] } : { paused_at: 1, paused_why: d[2] }) } as Sync, kinds);
    // Which secret it signs in with isn't in the finding.
    return said(d[1], (then.says ?? "stopped").replace(`${kindName(d[1], kinds)} refused it`, "its sign-in was refused"));
  }
  if (f?.issue === "sync_holds_sensitive") {
    const each = all.map((x) => /^(\S+) is sensitive, but (\S+) sync/.exec(x.detail)).filter((x) => !!x);
    return each[0] ? said(each[0][2], `still has ${listed(each.map((x) => x[1]))}, and only you can delete ${each.length === 1 ? "it" : "them"} there`) : undefined;
  }
  if (f?.issue === "stored_cloud_key") {
    const d = m(/^(\S+) sync signs in with a cloud key stored in roll \(([^)]*)\)/);
    return d ? said(d[1], `it can sign in without ${d[2]}`) : undefined;
  }
  return undefined;
}

/** What Health found, and the syncs that don't get there, which it only knows once roll gave up on them. */
export function toDoNow(heard: readonly Finding[], { syncs, kinds }: { syncs: readonly Sync[]; kinds: readonly SyncKind[] }): { bad: Trouble[]; rest: Trouble[] } {
  const about = (t: Trouble): Trouble => {
    const source = foundInSource(t.first);
    if (source) return { ...t, source };
    const cert = foundInCert(t.first);
    if (cert) return { ...t, cert };
    const other = foundElse(t.first);
    if (other) return { ...t, other };
    const sync = foundInSync(t.all, kinds, syncs.find((s) => s.id === t.key));
    return sync ? { ...t, envs: t.envs.slice(0, 1), sync } : t;
  };
  // Health is asked less often than the list: one that's put right since isn't wrong any more.
  const right = new Set(syncs.filter((s) => stateOf(s, kinds).is !== "bad").map((s) => s.id));
  const found = heard.filter((f) => f.issue !== "sync_stopped" || !right.has(f.key));
  const told = new Set(found.filter((f) => f.issue === "sync_stopped").map((f) => f.key));
  const more = syncs.flatMap((s): Trouble[] => {
    const now = stateOf(s, kinds);
    if (now.is !== "bad" || told.has(s.id)) return [];
    const first: Finding = { issue: "sync_stopped", level: "serious", environment: s.environment, path: s.path, key: s.id, detail: now.says ?? "" };
    return [{ key: s.id, path: s.path, issue: first.issue, envs: [s.environment], first, all: [first], sync: { name: goesTo(s), says: upper(now.says ?? "") } }];
  });
  return { bad: [...troubles(toFix([...found])).map(about), ...more], rest: troubles(found.filter((f) => !f.dismissed && f.level === "warning")).map(about) };
}

export type State = { is: "same" | "sending" | "bad" | "off"; /** In the row, after its name. */ says?: string; trouble?: Failure; why?: Stopped };
/** Whether there is what's here, and what stopped it if not. */
export function stateOf(s: Sync, kinds?: readonly SyncKind[]): State {
  if (s.paused_at) {
    if (!s.paused_why) return { is: "off", says: "is paused" };
    const why = stopped(s.paused_why);
    switch (why.is) {
      case "cut":
        return { is: "bad", says: `was stopped${why.why.length < 60 ? `, ${why.why}` : ""}`, why, trouble: { says: "", fix: "resume" } };
      case "folder":
        return { is: "bad", says: `stopped, ${why.path.slice(1)} was deleted here`, why, trouble: { says: "", fix: "resume" } };
      case "credential":
        return { is: "bad", says: `stopped, somebody else changed ${why.key}`, why, trouble: { says: "", fix: "resume", key: why.key } };
      case "failing": {
        const trouble = failure(s, why.error, kinds);
        return { is: "bad", says: `stopped, ${lower(trouble.says)}`, why, trouble };
      }
      case "restored":
        return { is: "bad", says: why.empty ? "came back without its secret" : "is off since a backup was brought back", why, trouble: { says: "", fix: why.empty ? "remake" : "resume" } };
      default:
        return { is: "bad", says: "stopped", why, trouble: { says: "", fix: "resume" } };
    }
  }
  if (s.queued || s.status === "pending") return { is: "sending" };
  if (s.status === "ok") return { is: "same" };
  const trouble: Failure = s.error ? failure(s, s.error, kinds) : { says: "It didn't work", fix: "change" };
  return { is: "bad", says: lower(trouble.says), trouble };
}
/** A name or a platform keeps its own first letter in a sentence. */
const lower = (s: string) => (/^(It|Whoever)\b/.test(s) ? s.charAt(0).toLowerCase() + s.slice(1) : s);

/** The column of the row: since when both sides are the same, or what the other side still has. */
export function sent(s: Sync, state: State) {
  if (state.is === "sending") return s.last_synced_at ? "Sending" : "Sending the first time";
  if (!s.last_synced_at) return "Never sent";
  return state.is === "same" ? `Same since ${when(s.last_synced_at)}` : state.trouble?.left ? `Sent ${agoMs(s.last_synced_at)}` : `Has values from ${when(s.last_synced_at)}`;
}
export const what = (s: Pick<Sync, "keys">) => (s.keys ? (s.keys.length > 3 ? many(s.keys.length, "name") : listed(s.keys)) : "Everything");
