/**
 * The git hosts roll code connects to, as the dashboard says them: each host's own words, what a
 * connection needs, and which token to create where (docs/code/hosts.md and docs/code/hosts/).
 * What the server can do with each comes from `GET /v1/code/hosts`; this is only the wording and
 * the form.
 */

import type { HostConnection, HostKind, Origin, Remote } from "./code-api";

/** One way a host takes a credential (its `scheme`), and the fields it asks for. */
export interface Credential {
  /** `scheme` as the API takes it; absent when the host has one way. */
  scheme?: string;
  label: string;
  /** Bitbucket's API token: the Atlassian account's email goes with it. */
  email?: boolean;
  /** Where to create it, from what's typed so far. */
  page: (at: { base: string; workspace: string }) => string;
  /** What to create, in a sentence. */
  create: string;
  /** The scopes or permissions to tick. */
  scopes: string[];
  /** One more thing worth knowing, when there is one. */
  note?: string;
  placeholder: string;
}

export interface Host {
  kind: HostKind;
  /** The name a person knows it by, as the connect list offers it. */
  name: string;
  /** The name inside a sentence ("imported from Gitea"), where it differs. */
  short?: string;
  /** What the connect list says under the name. */
  blurb: string;
  /** Its issues become work items (Bitbucket Cloud and Azure Repos have none roll reads). */
  issues: boolean;
  /** The host's word for a merge request. */
  change: "pull request" | "merge request";
  /** How the host writes a merge request's number: `!12` on GitLab and Azure DevOps. */
  sigil: "#" | "!";
  /** Self-hosted, or one address per organization: the form asks for it. */
  base?: { label: string; placeholder: string; hint: string };
  /** Bitbucket: the workspace a connection lists. */
  workspace?: boolean;
  credentials: Credential[];
}

const trim = (s: string) => s.trim().replace(/\/+$/, "");

export const HOSTS: Record<HostKind, Host> = {
  github: {
    kind: "github",
    issues: true,
    name: "GitHub",
    blurb: "Through roll's GitHub App",
    change: "pull request",
    sigil: "#",
    credentials: [],
  },
  gitlab: {
    kind: "gitlab",
    issues: true,
    name: "GitLab",
    blurb: "gitlab.com or your own GitLab",
    change: "merge request",
    sigil: "!",
    base: { label: "GitLab address", placeholder: "https://gitlab.com", hint: "Leave it for gitlab.com. For your own GitLab, the address you open it at, with its path if it has one." },
    credentials: [
      {
        scheme: "access",
        label: "Access token",
        page: ({ base }) => `${trim(base) || "https://gitlab.com"}/-/user_settings/personal_access_tokens?name=roll&scopes=api`,
        create:
          "A project or group access token (Settings → Access tokens, Maintainer role), or a personal access token on an account made for roll.",
        scopes: ["api"],
        note: "Maintainer lets roll add its webhook; with Developer it can only poll. Allow the role to push to the protected default branch.",
        placeholder: "glpat-…",
      },
      {
        scheme: "oauth",
        label: "OAuth token",
        page: ({ base }) => `${trim(base) || "https://gitlab.com"}/-/user_settings/applications`,
        create: "A token from an OAuth application on the instance.",
        scopes: ["api"],
        placeholder: "OAuth access token",
      },
    ],
  },
  bitbucket: {
    kind: "bitbucket",
    issues: false,
    name: "Bitbucket Cloud",
    blurb: "bitbucket.org, by workspace",
    change: "pull request",
    sigil: "#",
    workspace: true,
    credentials: [
      {
        scheme: "access",
        label: "Access token",
        page: ({ workspace }) => (workspace.trim() ? `https://bitbucket.org/${encodeURIComponent(workspace.trim())}/workspace/settings/access-tokens` : "https://bitbucket.org/account/workspaces/"),
        create: "A repository, project or workspace access token (Settings → Access tokens). It's a bot of its own, so it outlives whoever made it.",
        scopes: ["Repositories: Read, Write", "Pull requests: Read, Write", "Webhooks: Read and write"],
        placeholder: "ATCTT3…",
      },
      {
        scheme: "api",
        label: "API token",
        email: true,
        page: () => "https://id.atlassian.com/manage-profile/security/api-tokens",
        create: "An API token with scopes, for the Bitbucket app (Atlassian account → Security → API tokens). It acts as you.",
        scopes: [
          "read:repository:bitbucket",
          "write:repository:bitbucket",
          "read:pullrequest:bitbucket",
          "write:pullrequest:bitbucket",
          "read:webhook:bitbucket",
          "write:webhook:bitbucket",
          "delete:webhook:bitbucket",
        ],
        note: "A higher scope doesn't include a lower one: tick each.",
        placeholder: "ATATT3…",
      },
    ],
  },
  "bitbucket-dc": {
    kind: "bitbucket-dc",
    // Its issues are Jira's.
    issues: false,
    name: "Bitbucket Data Center",
    blurb: "Your own Bitbucket server",
    change: "pull request",
    sigil: "#",
    base: {
      label: "Server address",
      placeholder: "https://bitbucket.example.com",
      hint: "The address you open it at, with its context path if it has one (https://example.com/bitbucket).",
    },
    credentials: [
      {
        label: "HTTP access token",
        page: ({ base }) => (trim(base) ? `${trim(base)}/plugins/servlet/access-tokens/manage` : "https://confluence.atlassian.com/bitbucketserver/http-access-tokens-939515499.html"),
        create: "An HTTP access token: a project's or a repository's (its settings → HTTP access tokens), or a personal one on an account made for roll.",
        scopes: ["Repository admin"],
        note: "Admin lets roll add its webhook and read branch permissions. Approving as roll needs the personal kind.",
        placeholder: "HTTP access token",
      },
    ],
  },
  gitea: {
    kind: "gitea",
    issues: true,
    // Gitea, Forgejo and Codeberg share one API, and a connection doesn't say which server answers:
    // only Codeberg is named, by its address (`hostLabel`).
    name: "Gitea or Forgejo",
    blurb: "Codeberg, or your own server",
    change: "pull request",
    sigil: "#",
    base: { label: "Server address", placeholder: "https://codeberg.org", hint: "The address you open it at, with its path if it has one." },
    credentials: [
      {
        label: "Access token",
        page: ({ base }) => `${trim(base) || "https://codeberg.org"}/user/settings/applications`,
        create: "An access token (Settings → Applications → Generate new token), made by an account that administers the repositories.",
        scopes: ["write:repository", "write:issue", "read:user"],
        note: "Without read:user everything but the repository list works.",
        placeholder: "Access token",
      },
    ],
  },
  azure: {
    kind: "azure",
    issues: false,
    name: "Azure DevOps",
    blurb: "Azure Repos, by organization",
    change: "pull request",
    sigil: "!",
    base: { label: "Organization URL", placeholder: "https://dev.azure.com/your-organization", hint: "https://dev.azure.com/ and your organization's name." },
    credentials: [
      {
        scheme: "pat",
        label: "Personal access token",
        page: ({ base }) => (trim(base) ? `${trim(base)}/_usersSettings/tokens` : "https://dev.azure.com/"),
        create: "A personal access token scoped to this one organization, with the shortest lifetime you can manage.",
        scopes: ["Code: Read & write", "Code: Status"],
        note: "Whoever makes it needs Edit subscriptions on the project's service hooks for roll to register its hooks.",
        placeholder: "Personal access token",
      },
    ],
  },
  git: {
    kind: "git",
    issues: false,
    name: "Any git remote",
    short: "the git remote",
    blurb: "Any server over HTTPS, by its URL",
    change: "pull request",
    sigil: "#",
    credentials: [],
  },
};

/** The order the connect list offers them: GitHub first (most people have it), a plain remote last. */
export const HOST_ORDER: HostKind[] = ["github", "gitlab", "bitbucket", "bitbucket-dc", "gitea", "azure", "git"];

/** A host's name inside a sentence, for a kind the server may know and this dashboard doesn't yet. */
export const hostName = (kind: string) => (kind in HOSTS ? (HOSTS[kind as HostKind].short ?? HOSTS[kind as HostKind].name) : kind);

const codeberg = (base: string) => hostOf(base).toLowerCase() === "codeberg.org";

/**
 * What a connection's or a remote's host is, as a person calls it: `Codeberg` by its address, the
 * host's name otherwise. The API's kind is `gitea` for Gitea and Forgejo alike: a server roll
 * learned the product of (`product`, from its version routes) is named as it is, and one it didn't
 * stays "Gitea or Forgejo".
 */
export const hostLabel = (h: { kind: HostKind; base_url: string; product?: "gitea" | "forgejo" | null }) => {
  if (h.kind !== "gitea") return hostName(h.kind);
  if (codeberg(h.base_url)) return "Codeberg";
  if (h.product === "forgejo") return "Forgejo";
  if (h.product === "gitea") return "Gitea";
  return hostName(h.kind);
};

/**
 * Where a connected repository is kept, by name: a plain remote by its address (`git.example.com`),
 * a self-hosted Gitea-family server by its address too, after its product when roll learned it
 * (`Forgejo · git.example.com`).
 */
export const remoteHost = (r: { kind: HostKind; base_url: string; product?: "gitea" | "forgejo" | null }) => {
  if (r.kind === "git") return hostOf(r.base_url);
  if (r.kind === "gitea" && !codeberg(r.base_url)) return r.product ? `${hostLabel(r)} · ${hostOf(r.base_url)}` : hostOf(r.base_url);
  return hostLabel(r);
};

/** The host part of a URL (`gitlab.example.com`), or the URL as it is when it doesn't parse. */
export function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

/** Where a connection reaches, in a few words: `acme on bitbucket.org`, `gitlab.com`, `git.example.com`. */
export function connectionWhere(c: Pick<HostConnection, "base_url" | "workspace">): string {
  return c.workspace ? `${c.workspace} on ${hostOf(c.base_url)}` : hostOf(c.base_url);
}

/** A connection as a list names it: its label, else where it reaches. */
export const connectionName = (c: HostConnection) => c.label || `${hostLabel(c)} · ${connectionWhere(c)}`;

/** A plain remote's or host repository's last path segment, as a roll repository's name. */
export function nameFromPath(pathOrUrl: string): string {
  const last = pathOrUrl.trim().replace(/\/+$/, "").split(/[/:]/).pop() ?? "";
  return last.replace(/\.git$/i, "");
}

/** A plain git remote's URL as roll takes it: `https://`, no login inside it. */
export function remoteUrlProblem(url: string): string | null {
  const u = url.trim();
  if (!u) return null;
  let parsed: URL;
  try {
    parsed = new URL(u);
  } catch {
    return "A full URL: https://host/path.git";
  }
  if (parsed.protocol !== "https:") return "roll fetches over HTTPS only.";
  if (parsed.username || parsed.password) return "Put the username and token in their own fields, not in the URL.";
  return null;
}

/** A merge request's number the way its host writes it (`!12` on GitLab and Azure DevOps, `#12` elsewhere). */
export const originText = (o: Origin) => `${o.host in HOSTS ? HOSTS[o.host].sigil : "#"}${o.number}`;

/** How roll hears about a connected repository: the host's webhook, or a look every minute. */
export const hears = (r: Remote) => (r.hook_id ? "webhook" : "polling");
