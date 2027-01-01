/**
 * Names roll.sh keeps for itself. Owners share the top-level namespace with the app's own routes
 * (`roll.sh/<owner>`), so none of these can be a user or organisation name. The Rust side mirrors
 * this list in `code_control::names::RESERVED`; change both together.
 *
 * Everything is lowercase. Entries that can't be valid owner names anyway (`_serverfn`, `icon.svg`)
 * are listed so the two lists also cover every path the app answers at the top level.
 */
export const RESERVED_NAMES = [
  // Routes and files in src/routes and public/ today, and the app's own paths (`app`, where the
  // app lived before `/dashboard`, stays taken).
  "app",
  "dashboard",
  "icon.svg",
  "favicon.ico",
  "_next",
  "_serverfn",
  // roll packages: a package's page (`/packages/<owner>/<name>`) and the registry (`/v2/…`).
  "packages",
  "v2",
  // Kept beside `explore` (below), which is what the page is called.
  "feed",
  "install.sh",
  "install.ps1",
  // What an agent reads to connect itself (`/SKILL.md`).
  "skill.md",
  // Web conventions.
  "api",
  "robots.txt",
  "sitemap.xml",
  "llms.txt",
  "apple-touch-icon.png",
  "manifest.json",
  "manifest.webmanifest",
  ".well-known",
  "opengraph-image",
  "twitter-image",
  "apple-icon",
  "static",
  "assets",
  "public",
  // Product and marketing pages roll.sh has or will have.
  "about",
  "blog",
  "brand",
  "careers",
  "changelog",
  "community",
  "contact",
  "customers",
  "docs",
  "download",
  "enterprise",
  "explore",
  "features",
  "help",
  "jobs",
  "legal",
  "compare",
  "alternatives",
  "tools",
  "pricing",
  "privacy",
  "products",
  "security",
  "status",
  "support",
  "terms",
  "trust",
  // Accounts and auth.
  "account",
  "admin",
  "auth",
  "billing",
  "callback",
  "join",
  "login",
  "logout",
  "new",
  "oauth",
  "settings",
  "signin",
  "signout",
  "signup",
  "sso",
  // Code (GitHub-style paths that must never be an owner).
  "code",
  "git",
  "raw",
  "orgs",
  "organizations",
  "users",
  "repos",
  "search",
  "notifications",
  "marketplace",
  "topics",
  "trending",
  "gist",
  "gists",
  "sponsors",
  // Products and dashboard sections.
  "databases",
  "postgres",
  "redis",
  "sqlite",
  "mysql",
  "queues",
  "tasks",
  "streams",
  "kafka",
  "functions",
  "deployments",
  "edge",
  "logs",
  "observability",
  "previews",
  "agents",
  "share",
  "shares",
  "request",
  "requests",
  // roll itself.
  "roll",
  "rollsh",
  "roll-sh",
  "www",
  "mail",
  "apps",
  "cdn",
  "v1",
  "health",
  "root",
  "system",
] as const;

export type ReservedName = (typeof RESERVED_NAMES)[number];

const reserved = new Set<string>(RESERVED_NAMES);

export function isReservedName(name: string) {
  return reserved.has(name.toLowerCase());
}

/**
 * The reserved names that are roll's own: only an admin takes one (roll's own org, `roll`), and the
 * others then lead to it, so they're owner pages, not the app's. Mirrors `code_control::names::ROLL_OWN`.
 */
export const ROLL_OWN_NAMES = ["roll", "rollsh", "roll-sh"] as const;

/**
 * Reserved when owners could have them already (a new owner can't take one). No route of the app's has
 * them, so they are owners' pages, and the API says whether there is one. A route that takes such a
 * name leaves this list, and its owner needs another name first.
 */
export const TAKEN_LATE_NAMES = ["sqlite", "mysql"] as const;
