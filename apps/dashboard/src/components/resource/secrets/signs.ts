import type { Identity, NewIdentity } from "@/lib/secrets-api";
import { AZURE, AZURE_AUDIENCE, GITHUB, GITLAB } from "@/lib/secrets-ci";

/** Something that signs in as itself: what's asked to let it in, and which of those let in already are of its sort. */
export type Sign = {
  /** "Which repository", over the form. */
  asks: string;
  fields: readonly Field[];
  /** What it's called unless somebody names it. */
  name: (v: Values) => string;
  /** Who it takes, for `POST …/identities`. */
  who: (v: Values, api: string) => Who;
  mine: (i: Identity) => boolean;
};
export type Values = Readonly<Record<string, string>>;
type Who = { kind: "aws"; arn: string } | { kind: "machine" } | { issuer: string; audience: string; subject: string; claims?: Record<string, string>; jwks?: string };
export type Field = {
  id: string;
  label: string;
  placeholder?: string;
  hint?: string;
  start?: string;
  /** May stay empty. */
  free?: boolean;
  /** One of those hardly anybody changes. */
  more?: boolean;
  lines?: boolean;
  /** What's wrong with what was typed. */
  wrong?: (v: string) => string | undefined;
};

const must = (ok: RegExp, say: string) => (v: string) => (ok.test(v) ? undefined : say);
const audience: Field = { id: "audience", label: "Audience", hint: "What its token has to be made for. Empty for this roll", free: true, more: true };
const https = must(/^https:\/\/[^\s*]+$/, "Starts with https://");
const jwks: Field = {
  id: "jwks",
  label: "Its public keys",
  hint: "Only for a cluster roll can't reach: kubectl get --raw /openid/v1/jwks",
  placeholder: '{"keys": […]}',
  free: true,
  more: true,
  lines: true,
  wrong: (v) => {
    try {
      if ((JSON.parse(v) as { keys?: unknown[] }).keys?.length) return undefined;
    } catch {
      // Said below.
    }
    return "Has to be JSON with a list of keys";
  },
};
const aud = (v: Values, api: string) => v.audience || api;
const keys = (v: Values) => (v.jwks ? { jwks: v.jwks } : {});
/** An issuer is the same with and without a slash at its end. */
const bare = (url: string) => url.replace(/\/+$/, "");
const GOOGLE = "https://accounts.google.com";
const ENTRA = "https://sts.windows.net/";
const STS = /^https:\/\/[^/]+\.tokens\.sts\.global\.api\.aws/;
const POD = "system:serviceaccount:";
const known = (i: Identity) => i.issuer === GITHUB || i.issuer === GITLAB || i.issuer.startsWith(AZURE) || bare(i.issuer) === GOOGLE || i.issuer.startsWith(ENTRA) || STS.test(i.issuer) || i.subject.startsWith(POD);

const role = /^arn:aws(-cn|-us-gov)?:(iam::\d{12}:(role|user)\/([\w+=,.@-]+\/)*[\w+=,.@-]+|sts::\d{12}:assumed-role\/[\w+=,.@-]+\/[\w+=,.@-]*\*?)$/;
const guid = must(/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i, "Looks like 00000000-0000-0000-0000-000000000000");
const branch = (say: string): Field => ({ id: "branch", label: "Branch", start: "main", hint: say, free: true, wrong: must(/^[^\s]+$/, "A branch has no spaces") });

const pods = (namespace: string, account: string): Sign => ({
  asks: "Which cluster",
  fields: [
    { id: "issuer", label: "Issuer", placeholder: "https://oidc.eks.eu-west-1.amazonaws.com/id/…", hint: "kubectl get --raw /.well-known/openid-configuration says it as issuer" },
    { id: "namespace", label: "Namespace", start: namespace, wrong: must(/^[a-z0-9]([-a-z0-9]*[a-z0-9])?$/, "Small letters, digits and -") },
    { id: "account", label: "Service account", start: account, wrong: must(/^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$/, "Small letters, digits, . and -") },
    jwks,
    audience,
  ],
  name: (v) => `${v.namespace}/${v.account}`,
  who: (v, api) => ({ issuer: v.issuer, audience: aud(v, api), subject: `${POD}${v.namespace}:${v.account}`, ...keys(v) }),
  mine: (i) => i.subject.startsWith(POD),
});

const all = {
  github: {
    asks: "Which repository",
    fields: [
      { id: "repo", label: "Repository", placeholder: "acme/shop", wrong: must(/^[\w.-]+\/[\w.-]+$/, "One repository, as owner/name") },
      branch("Empty for every branch"),
      { id: "owner", label: "The owner's number", hint: "So nobody else can take the name later. api.github.com/users/… says it as id", placeholder: "583231", free: true, more: true, wrong: must(/^\d+$/, "Digits only") },
      audience,
    ],
    name: (v) => v.repo + (v.branch ? ` on ${v.branch}` : ""),
    who: (v, api) => ({ issuer: GITHUB, audience: aud(v, api), subject: `repo:${v.repo}:*`, claims: { ...(v.branch && { ref: `refs/heads/${v.branch}` }), ...(v.owner && { repository_owner_id: v.owner }) } }),
    mine: (i) => i.issuer === GITHUB,
  },
  gitlab: {
    asks: "Which project",
    fields: [{ id: "repo", label: "Project", placeholder: "acme/shop", wrong: must(/^[\w.-]+(\/[\w.-]+)+$/, "Its path, as group/name") }, branch("Empty for every branch"), { id: "issuer", label: "GitLab's address", start: GITLAB, more: true, wrong: https }, audience],
    name: (v) => v.repo + (v.branch ? ` on ${v.branch}` : ""),
    who: (v, api) => ({ issuer: bare(v.issuer), audience: aud(v, api), subject: `project_path:${v.repo}:*`, claims: { ...(v.branch && { ref: v.branch }) } }),
    mine: (i) => i.issuer === GITLAB || i.subject.startsWith("project_path:"),
  },
  azure: {
    asks: "Which pipeline",
    fields: [
      { id: "org", label: "Organization's id", placeholder: "00000000-0000-0000-0000-000000000000", hint: "$(System.CollectionId) in a pipeline", wrong: guid },
      { id: "pipeline", label: "Pipeline", placeholder: "acme/shop/deploy", wrong: must(/^[^/*\s][^/*]*\/[^/*]+\/[^/*]+$/, "One pipeline, as organization/project/pipeline") },
    ],
    name: (v) => v.pipeline,
    who: (v) => ({ issuer: AZURE + v.org.toLowerCase(), audience: AZURE_AUDIENCE, subject: `p://${v.pipeline}` }),
    mine: (i) => i.issuer.startsWith(AZURE),
  },
  operator: pods("roll-system", "roll-secrets-operator"),
  pod: pods("default", "web"),
  aws: {
    asks: "Which role",
    fields: [{ id: "arn", label: "Role or user", placeholder: "arn:aws:iam::123456789012:role/web", hint: "End a session's name with * for several", wrong: must(role, "The ARN of one role, user or assumed role") }],
    name: (v) => v.arn.split("/").slice(1).join("/") || v.arn,
    who: (v) => ({ kind: "aws", arn: v.arn }),
    mine: (i) => i.kind === "aws",
  },
  lambda: {
    asks: "Which function",
    fields: [
      { id: "issuer", label: "Your account's issuer", placeholder: "https://….tokens.sts.global.api.aws", hint: "The second command above says it", wrong: must(STS, "Looks like https://….tokens.sts.global.api.aws") },
      { id: "arn", label: "The function's role", placeholder: "arn:aws:iam::123456789012:role/orders", wrong: must(/^arn:aws(-cn|-us-gov)?:iam::\d{12}:role\/[\w+=,.@/-]+$/, "The role's ARN") },
      audience,
    ],
    name: (v) => v.arn.split("/").slice(1).join("/"),
    who: (v, api) => ({ issuer: bare(v.issuer), audience: aud(v, api), subject: v.arn }),
    mine: (i) => STS.test(i.issuer),
  },
  google: {
    asks: "Which service account",
    fields: [{ id: "subject", label: "Its number", placeholder: "104…1", wrong: must(/^\d+$/, "Digits only, as the command above says it") }, audience],
    name: (v) => `Google ${v.subject}`,
    who: (v, api) => ({ issuer: GOOGLE, audience: aud(v, api), subject: v.subject }),
    mine: (i) => bare(i.issuer) === GOOGLE,
  },
  entra: {
    asks: "Which machine",
    fields: [
      { id: "tenant", label: "Tenant's id", placeholder: "00000000-0000-0000-0000-000000000000", wrong: guid },
      { id: "object", label: "The managed identity's object id", placeholder: "00000000-0000-0000-0000-000000000000", wrong: guid },
      { id: "audience", label: "The application's ID URI", start: "api://roll-secrets", hint: "Of an application you registered in Entra ID" },
    ],
    name: (v) => `Azure ${v.object.slice(0, 8)}`,
    who: (v) => ({ issuer: `${ENTRA}${v.tenant}/`, audience: v.audience, subject: v.object }),
    mine: (i) => i.issuer.startsWith(ENTRA),
  },
  machine: {
    asks: "What to call these servers",
    fields: [{ id: "called", label: "Name", placeholder: "racks" }],
    name: (v) => v.called,
    who: () => ({ kind: "machine" }),
    mine: (i) => i.kind === "machine",
  },
  oidc: {
    asks: "Whose token to take",
    fields: [
      { id: "issuer", label: "Issuer", placeholder: "https://…", hint: "The token's iss" },
      { id: "subject", label: "Subject", placeholder: "org/…/project/…/*", hint: "The token's sub. * stands for anything", wrong: (v) => (v === "*" ? "Has to name something, not only *" : undefined) },
      { id: "claims", label: "Claims", placeholder: "environment=production", hint: "One a line. Each has to match", free: true, more: true, lines: true, wrong: (v) => (v.split("\n").every((l) => !l.trim() || /^[^=]+=.+$/.test(l.trim())) ? undefined : "One a line, as name=value") },
      jwks,
      audience,
    ],
    name: (v) => v.subject,
    who: (v, api) => ({ issuer: v.issuer, audience: aud(v, api), subject: v.subject, claims: Object.fromEntries((v.claims ?? "").split("\n").map((l) => l.trim()).filter(Boolean).map((l) => [l.slice(0, l.indexOf("=")), l.slice(l.indexOf("=") + 1)])), ...keys(v) }),
    mine: (i) => i.kind === "oidc" && !known(i),
  },
} satisfies Record<string, Sign>;
export type SignId = keyof typeof all;
export const signs: Record<SignId, Sign> = all;

export const starts = (s: Sign): Values => Object.fromEntries(s.fields.map((f) => [f.id, f.start ?? ""]));
/** What's wrong with a field. Nothing about one that's empty: it's only not done yet. */
export const wrongOf = (f: Field, v: string) => (v ? f.wrong?.(v) : undefined);
export function done(s: Sign, v: Values) {
  // Keys given by hand are for an issuer roll never asks, so it needn't be on the web.
  const issuer = v.issuer && !v.jwks && !v.issuer.startsWith("https://");
  return !issuer && s.fields.every((f) => (v[f.id]?.trim() ? !wrongOf(f, v[f.id].trim()) : f.free));
}
export function madeOf(s: Sign, v: Values, api: string): Who {
  return s.who(Object.fromEntries(Object.entries(v).map(([k, x]) => [k, x.trim()])), api);
}
export type Scope = Pick<NewIdentity, "environments" | "paths" | "actions" | "ttl_minutes" | "allowed_ips">;

/** One that's let in, in a few words: "acme/shop on main". */
export function summary(i: Pick<Identity, "kind" | "issuer" | "subject" | "claims" | "arn">): string {
  if (i.kind === "machine") return "Servers with a key of their own";
  if (i.kind === "aws") return i.arn ?? i.subject;
  const ref = i.claims.ref?.replace(/^refs\/heads\//, "");
  const what = i.subject.replace(/^(repo|project_path):([^:]+):\*$/, "$2").replace(/^p:\/\//, "");
  if (what.startsWith(POD)) return what.slice(POD.length).replace(":", "/");
  return what + (ref ? ` on ${ref}` : "");
}
const order = Object.keys(signs) as SignId[];
/** Which of the ways in it took. */
export const signOf = (i: Identity): SignId => order.find((k) => signs[k].mine(i)) ?? "oidc";
