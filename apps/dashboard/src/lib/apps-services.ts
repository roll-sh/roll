/**
 * The part of the apps client every page carries: the services and their usage that the projects
 * sidebar, Home and the canvas list (`workspace-resources.ts`), the link a staged card makes on
 * Deploy (`workspace-store.ts`), and the labels their cards show. A bundle keeps a module whole,
 * so this is its own file: `apps-api.ts`, the rest of the client, loads with the apps pages. It
 * re-exports all of this, and `appsApi` holds these calls too.
 */

import type { DeployStatus, InstanceState, Link, LinkKind, ProjectUsage, Service, SshInfo, Source, Tone, Usage } from "./apps-api";
import { call, callPage } from "./roll-api";

export const PRODUCTION = "production";

export const enc = encodeURIComponent;
export const svc = (id: string) => `/v1/apps/services/${enc(id)}`;
export const env = (id: string, e: string) => `${svc(id)}/environments/${enc(e)}`;

/** Services read in one answer (`GET /v1/apps/services?limit=`). */
const SERVICES_PAGE = 200;

export function qs(q: Record<string, string | number | boolean | undefined>) {
  const p = Object.entries(q).filter(([, v]) => v !== undefined && v !== false);
  return p.length ? `?${p.map(([k, v]) => `${k}=${enc(v === true ? "1" : String(v))}`).join("&")}` : "";
}

export const servicesApi = {
  /** Every service (a project's, or all of them), read a page at a time: no one answer holds
   *  them all. The next page starts where roll says (`X-Roll-Next-After`), never where this
   *  one's rows end (a scoped token's pages hold only the services it reads). */
  services: async (project?: string) => {
    const all: Service[] = [];
    for (let after: string | undefined; ; ) {
      const { page, next } = await callPage<Service[]>(`/v1/apps/services${qs({ project, limit: SERVICES_PAGE, after })}`);
      all.push(...page);
      // A roll from before it said where the next page starts ends on a short page.
      const follows = next ?? (page.length === SERVICES_PAGE ? page[page.length - 1].id : undefined);
      if (!follows || follows === after) return all;
      after = follows;
    }
  },
  /** `target`: a bucket's id. `access`: a bucket's, where the service says it takes one (`link_access`); left out, a new link reads and one that's there keeps what it has. */
  link: (id: string, kind: LinkKind, ref: string, prefix?: string, target?: string, access?: "read" | "write") =>
    call<Link>("PUT", `${svc(id)}/links/${kind}/${enc(ref)}`, { ...(prefix && { prefix }), ...(target && { target }), ...(access && { access }) }),
  usage: (id: string, e: string, days = 30) => call<Usage>("GET", `${env(id, e)}/usage${qs({ days })}`),
  /** A project's month by service and environment (its previews and deleted services as rows of their own). */
  projectUsage: (project: string) => call<ProjectUsage>("GET", `/v1/apps/projects/${enc(project)}/usage`),
};

const DEPLOY: Record<DeployStatus, { label: string; tone: Tone }> = {
  queued: { label: "Queued", tone: "busy" },
  building: { label: "Building", tone: "busy" },
  deploying: { label: "Deploying", tone: "busy" },
  active: { label: "Active", tone: "ok" },
  inactive: { label: "Inactive", tone: "muted" },
  failed: { label: "Failed", tone: "error" },
  canceled: { label: "Canceled", tone: "muted" },
  superseded: { label: "Superseded", tone: "muted" },
  removed: { label: "Removed", tone: "muted" },
  ready: { label: "Ready, no traffic", tone: "muted" },
};

export const deployStatus = (s: DeployStatus) => DEPLOY[s];

const INSTANCE: Record<InstanceState, string> = {
  none: "Not deployed",
  stopped: "Asleep",
  suspended: "Asleep",
  waking: "Waking",
  running: "Running",
  crashed: "Crashed",
  deploying: "Deploying…",
};

/** A cron service between two runs waits for its schedule, it isn't asleep: `cron` is its environment then. */
export const instanceStateLabel = (s: InstanceState, cron?: { ephemeral?: boolean; scheduled?: false } | false | null) =>
  cron && (s === "stopped" || s === "suspended") ? (cron.ephemeral || cron.scheduled === false ? "Schedule off" : "Scheduled") : INSTANCE[s];

/** The canvas's state for an instance state: busy ones are `starting` (the accent), asleep is `idle`. */
export function instanceTone(s: InstanceState): "online" | "starting" | "idle" | "failed" {
  switch (s) {
    case "running":
      return "online";
    case "waking":
    case "deploying":
      return "starting";
    case "crashed":
      return "failed";
    case "stopped":
    case "suspended":
    case "none":
      return "idle";
  }
}

/** The environment a service's card and page show first: production, else the oldest. */
export const mainEnvironment = (s: Pick<Service, "environments">) =>
  s.environments.find((e) => e.name === PRODUCTION) ?? s.environments[0] ?? null;

export const hostOf = (url: string | null | undefined) => {
  if (!url) return "";
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
};

export function sourceLabel(s: Source) {
  switch (s.kind) {
    case "repo":
      return s.root ? `${s.repo} · ${s.root}` : s.repo;
    case "image":
      // A pinned one by its tag: the digest is sixty letters nobody reads.
      return s.image.replace(/(:[^/@]+)@sha256:\w+$/, "$1").replace(/(@sha256:\w{8})\w+$/, "$1…");
    case "upload":
      return "roll up";
    case "git":
      return s.root ? `${s.url} · ${s.root}` : s.url;
  }
}

/** roll's SSH listener as the account page shows it (`GET /v1/apps/ssh`): `appsApi.sshInfo` too. */
export const sshInfo = () => call<SshInfo>("GET", "/v1/apps/ssh");
