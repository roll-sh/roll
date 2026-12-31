import { appLogo } from "@/lib/app-logo";
import type { ImportFile, Plan } from "@/lib/apps-api";
import { skipped } from "@/lib/bundle";
import type { GithubRepo, Repo } from "@/lib/code-api";
import type { Logo } from "@/lib/logos";
import { KNOWN_SERVERS, type KnownServer } from "@/lib/mcp-catalogue";
import { mcpLogo } from "@/lib/mcp-logo";
import type { RepoPick } from "@/lib/project-repos";
import { TEMPLATES, type Template } from "@/lib/templates";
import { ago } from "@/lib/time";
import type { ResourceKind } from "@/lib/workspace-api";
import { CREATABLE, KIND_LABEL, resourceKey, type Like, type ResourceView } from "@/lib/workspace-resources";
import type { CardKind } from "../../resource/page";
import { read, type Given } from "../../resource/pasted";
import { few } from "../settings/words";

/** What the field looks through, when that isn't everything. `code`: what an app is made from; `repo`: a repository's own card. */
export type Scope = "code" | "repo" | "mcp" | "more";
export type Files = readonly { path: string; file: File }[];
/** Where an app's code is. */
export type Code = { from: "repo"; repo: string } | { from: "git"; url: string; branch?: string; root?: string } | { from: "image"; image: string } | { from: "folder"; name: string; files: Files };
export type Does =
  | { type: "make"; kind: ResourceKind; name?: string; like?: Like }
  | { type: "function" }
  | { type: "secret" }
  /** It needs an answer first: which repository, which server. The field asks it in place. */
  | { type: "look"; scope: Scope }
  /** The computer's own window for choosing a folder, or a file. */
  | { type: "folder" | "choose" }
  | { type: "deploy"; code: Code; variables?: Record<string, string> }
  /** One on GitHub that roll hasn't got yet: `app` is deployed next, `card` is all that was asked for. */
  | { type: "bring"; installation: number; repo: GithubRepo; to: "app" | "card" }
  | { type: "source"; pick: RepoPick }
  /** Its card is here already. */
  | { type: "show"; repo: Repo }
  /** The sheet for what isn't one line: other hosts, a repository of the starters'. */
  | { type: "sheet"; sheet: "repo" | "starter" | "ci" }
  | { type: "server"; server?: KnownServer; url?: string }
  | { type: "file"; file: ImportFile }
  | { type: "place"; view: ResourceView }
  | { type: "join"; key: string }
  | { type: "set"; env?: string; service?: string };
/** Anything the field can add. */
export type Item = {
  id: string;
  kind: CardKind;
  logo?: Logo;
  icon?: "file" | "folder";
  title: string;
  sub?: string;
  /** On the right while it isn't the one picked. */
  hint?: string;
  /** The heading it stands under, where a list has several. */
  under?: string;
  /** What finds it, besides its name. */
  words?: string;
  /** What Enter does. */
  act: string;
  /** Only guessed from a word, so it's never the one picked until somebody picks it. */
  guess?: boolean;
  does: Does;
};

/** A name roll takes, from what somebody typed or what a repository is called. */
export const slug = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+/, "")
    .slice(0, 32)
    .replace(/-+$/, "");
export const lastOf = (path: string) => path.replace(/\/+$/, "").split("/").pop()!.replace(/\.git$/, "");
/** The first name of these that nothing has yet. */
export function unique(name: string, taken: ReadonlySet<string>) {
  let now = name || "app";
  for (let i = 2; taken.has(now); i++) now = `${(name || "app").slice(0, 29).replace(/-+$/, "")}-${i}`;
  return now;
}

/** In the order they're reached for. */
export type Tile = ResourceKind | "secrets" | "function";
export const TILES: readonly Tile[] = ["service", "postgres", "redis", "sqlite", "mysql", "bucket", "queue", "stream", "search", "nosql", "tasks", "secrets", "function", "repo", "ci", "mcp_upstream"];
const said: Record<Tile, [title: string, sub: string, words: string]> = {
  service: ["App", "Your code, on a URL", "app"],
  postgres: ["Postgres", "Database", "postgresql database sql pg db relational"],
  redis: ["Redis", "Cache", "valkey cache database db key value"],
  sqlite: ["SQLite", "Small databases", "sqlite libsql turso d1 database sql db file edge"],
  mysql: ["MySQL", "Database", "mysql mariadb planetscale database sql db relational"],
  bucket: ["Bucket", "File storage", "s3 storage files uploads objects"],
  queue: ["Queue", "Messages, RabbitMQ compatible", "rabbitmq amqp messages jobs"],
  stream: ["Stream", "Events, Kafka compatible", "kafka events topics"],
  search: ["Search", "Elasticsearch compatible", "elasticsearch opensearch elastic"],
  nosql: ["NoSQL", "Cassandra compatible", "cassandra scylla scylladb cql database db"],
  tasks: ["Tasks", "Background jobs and schedules", "jobs background cron schedule scheduled workflow queue"],
  secrets: ["Secrets", "Keys and settings", "env environment variables config keys tokens passwords"],
  function: ["Function", "One file, edited here", "serverless lambda edge code service"],
  repo: ["Repository", "From GitHub, another host or new", "git github gitlab bitbucket code source import"],
  ci: ["CI", "Your GitHub Actions on roll", "github actions ci tests test builds runners workflow"],
  mcp_upstream: ["MCP server", "Tools for your agents", "agents tools model context protocol"],
};
/** `asks`: they may not open the secrets themselves. */
export function tileItem(tile: Tile, asks: boolean): Item {
  const ask = asks && tile === "secrets";
  const [title, sub, words] = said[tile];
  const scope = tile === "service" ? "code" : tile === "repo" ? "repo" : tile === "mcp_upstream" ? "mcp" : undefined;
  return {
    id: "new:" + tile,
    kind: tile === "function" ? "service" : tile,
    logo: tile === "function" ? "node" : undefined,
    title,
    sub: ask ? "An admin can let you in" : sub,
    words,
    act: ask ? "Ask" : scope ? "Choose" : tile === "ci" ? "Set up" : tile === "secrets" ? "Add" : "Create",
    does: scope ? { type: "look", scope } : tile === "ci" ? { type: "sheet", sheet: "ci" } : tile === "secrets" ? { type: "secret" } : tile === "function" ? { type: "function" } : { type: "make", kind: tile as ResourceKind },
  };
}

const languages: Record<string, Logo> = { TypeScript: "node", JavaScript: "node", Go: "go", Python: "python", Rust: "rust", Astro: "astro" };
export function repoItem(r: Repo, now = Date.now() / 1000): Item {
  const most = Object.entries(r.languages ?? {}).sort((a, b) => b[1] - a[1])[0]?.[0];
  return { id: "repo:" + r.full_name.toLowerCase(), kind: "repo", logo: most ? languages[most] : undefined, title: r.full_name, hint: ago(r.updated_at, now), words: most, act: "Deploy", does: { type: "deploy", code: { from: "repo", repo: r.full_name } } };
}
/** The same for a card of its own; `here`: it has one. */
export const cardItem = (repo: Repo, here = false): Item => ({ ...repoItem(repo), id: "source:" + repo.full_name.toLowerCase(), ...(here ? { sub: "Already here", act: "Show", does: { type: "show", repo } } : { act: "Add", does: { type: "source", pick: { type: "existing", repo } } }) });
export const linkCard = ({ url, host, path }: { url: string; host: string; path: string }): Item => ({ id: "source:" + url, kind: "repo", logo: host === "github.com" ? "github" : undefined, title: path, sub: host, act: "Add", does: { type: "source", pick: { type: "git", url } } });
export const githubItem = (repo: GithubRepo, installation: number, to: "app" | "card" = "app"): Item => ({
  id: (to === "card" ? "source:" : "repo:") + repo.full_name.toLowerCase(),
  kind: "repo",
  logo: "github",
  title: repo.full_name,
  sub: "On GitHub",
  act: to === "card" ? "Add" : "Import",
  does: { type: "bring", installation, repo, to },
});
export const looseItem = (v: ResourceView): Item => ({ id: "loose:" + resourceKey(v), kind: v.kind, logo: v.logo, title: v.name, sub: KIND_LABEL[v.kind], hint: "In no project", words: KIND_LABEL[v.kind], act: "Add", does: { type: "place", view: v } });
/** What's here already, in the order an app reaches for it: a database first, and a branch after the one it was made from. */
export const byFit = (all: readonly ResourceView[]) => {
  const at = (v: ResourceView) => TILES.indexOf(v.kind as Tile);
  return [...all].sort((a, b) => at(a) - at(b) || Number(!!a.parent) - Number(!!b.parent));
};
export const joinItem = (v: ResourceView): Item => ({ id: "here:" + resourceKey(v), kind: v.kind, logo: v.logo, title: v.name, sub: KIND_LABEL[v.kind], words: `${KIND_LABEL[v.kind]} ${said[v.kind as Tile]?.[2] ?? "app"}`, act: "Connect", does: { type: "join", key: resourceKey(v) } });
export const templateItem = (t: Template): Item => ({
  id: "template:" + t.id,
  kind: "service",
  logo: appLogo({ source: { kind: "image", image: t.id === "mongodb" ? "mongo" : t.id === "mattermost" ? "mattermost-team-edition" : t.id } }),
  title: t.name,
  sub: t.blurb,
  words: t.blurb + " template" + (t.database ? " database" : ""),
  act: "Deploy",
  does: { type: "file", file: { roll_toml: t.rollToml } },
});
/** What people call an app of their own, roll's word for one too. */
const appWords = ["app", "apps", "application", "service", "services", "website", "site", "web", "webapp", "page", "backend", "frontend", "api", "server", "code", "deploy", "deployment", "hosting", "host", "container", "worker", "bot", "project"];
const saysApp = (word: string) => appWords.some((w) => (word.length < 3 ? w === word : w.startsWith(word)));
export const ownCode: readonly Item[] = [
  { id: "own:code", kind: "repo", title: "Your own code", sub: "A repository, or a link to one", act: "Choose", does: { type: "look", scope: "code" } },
  { id: "own:folder", kind: "service", icon: "folder", title: "A folder", sub: "From this computer", words: "directory upload local", act: "Choose", does: { type: "folder" } },
];
/** What stands under the kinds as well, for whoever types it. */
export const aFile: Item = { id: "own:file", kind: "service", icon: "file", title: "Compose or .env file", sub: "From this computer", words: "env dotenv docker docker-compose yml yaml", act: "Choose", does: { type: "choose" } };
export const starter: Item = { id: "starter", kind: "repo", title: "A new app from a starter", sub: "Makes its repository too", words: "starter template new hono express fastapi", act: "Choose", does: { type: "sheet", sheet: "starter" } };
/** The way to those that are ready to run, from where an app's code is asked for. */
export const templatesItem = (ready: readonly Template[]): Item => ({ id: "own:templates", kind: "service", logo: templateItem(ready[0]).logo, title: "Something ready to run", sub: few(ready.map((t) => t.name), 2), act: "Choose", does: { type: "look", scope: "more" } });
const serverItem = (s: KnownServer): Item => ({ id: "server:" + s.id, kind: "mcp_upstream", logo: mcpLogo(s.url), title: s.name, sub: s.about, words: "mcp server", act: s.client === "auto" ? "Add" : "Set up", does: { type: "server", server: s } });

/** Any other: its form asks for the address, and for a key or a sign-in where it wants one. */
const ownServer: Item = { id: "server:own", kind: "mcp_upstream", title: "Another MCP server", sub: "Your own, or any other by its address", act: "Set up", does: { type: "server" } };

/** Which MCP server: one roll knows, or any by its address. */
export function servers(typed: string): Item[] {
  const words = typed.trim().toLowerCase();
  const url = serverUrl(typed);
  const there = KNOWN_SERVERS.filter((s) => (url ? new URL(s.url).host === new URL(url).host : (s.name + " " + s.about).toLowerCase().includes(words))).map(serverItem);
  if (!url) return [...there, ownServer];
  return there.length ? there : [{ id: "server:" + url, kind: "mcp_upstream", logo: mcpLogo(url), title: url.replace(/^https:\/\//, ""), sub: "MCP server", act: "Set up", does: { type: "server", url } }];
}
/** The name one goes by where its address is all there is: `mcp.acme.com` is acme. */
export const serverName = (url: string) => slug(new URL(url).hostname.split(".").find((w) => !/^(mcp|www|api)$/.test(w)) ?? "server");
function serverUrl(typed: string) {
  const m = /^(?:https:\/\/)?((?:[\w-]+\.)+[a-z]{2,}(?::\d{1,5})?(?:\/[\w.~%@/-]*)?)$/i.exec(clean(typed));
  // No port is above 65535.
  return m && URL.canParse("https://" + m[1]) ? "https://" + m[1] : null;
}

/** A name and a password in a link are nobody's to see, however they're written. An `@` behind the host is the address's own, and stays. */
export const clean = (text: string) => text.trim().replace(/^([a-z][\w+.-]*:\/\/)(?:[^/?#\s:]*:(?!\d+[?#](?![^/\s]*@[^/?#@\s]+\/))[^/\s]*?|[^/?#\s]+?)@(?=[^/?#@\s]+([/?#\s]|$))/i, (all, scheme) => (/^ssh:/i.test(all) ? all : scheme));
/** A repository's address, whichever way it was written down: its https one, and the branch and folder a browser's has. */
export function gitLink(text: string): { url: string; host: string; path: string; branch?: string; root?: string } | null {
  const plain = clean(text)
    .replace(/^\$\s*/, "")
    .replace(/^(git clone|gh repo clone)\s+/, "")
    .replace(/^(?:ssh:\/\/)?git@([^:/]+)[:/]/, "https://$1/");
  const m = /^(?:https?:\/\/)?((?:[\w-]+\.)+[a-z]{2,})\/([\w.-]+(?:\/[\w.-]+?)+?)(\.git)?(?:\/(?:-\/)?(?:tree|src|blob)\/([\w.-]+)(?:\/([\w./-]+?))?)?\/?$/i.exec(plain);
  if (!m) return null;
  const [, at, path, git, branch, root] = m;
  const host = at.toLowerCase().replace(/^www\./, "");
  if (!git && !/^(github|gitlab|bitbucket|codeberg|gitea|git)\./.test(host)) return null;
  return { url: `https://${host}/${path}`, host, path, branch, root };
}
const version = /^[a-z0-9._-]+:(v?\d[\w.-]*|latest|stable|alpine|slim|edge|lts|main|nightly)$/;
const image = /^[a-z0-9][a-z0-9_.-]*(:\d+)?(\/[a-z0-9_.-]+)*(:[\w.-]+|@sha256:[a-f0-9]+)?$/;
const registries: Record<string, string> = { "ghcr.io": "GitHub", "gcr.io": "Google", "quay.io": "Quay", "public.ecr.aws": "Amazon" };
export function imageItem(ref: string, variables?: Record<string, string>): Item {
  const host = /^[^/]+\.[^/]+\//.test(ref) ? ref.split("/")[0] : "";
  const [by, name] = ref.slice(host ? host.length + 1 : 0).split("/");
  return { id: "image:" + ref, kind: "service", logo: appLogo({ source: { kind: "image", image: ref } }), title: ref, sub: `Image from ${host ? (registries[host] ?? host) : "Docker Hub"}${name ? ", by " + by : host ? "" : ", by Docker"}`, act: "Deploy", does: { type: "deploy", code: { from: "image", image: ref }, variables } };
}
/** Nobody has looked whether there is one: a word by itself can only be one of Docker's own. */
const guessed = (word: string): Item => ({ ...imageItem(word), guess: true, ...(!word.includes("/") && { sub: "Image from Docker Hub, if Docker has one by this name" }) });
/** roll runs these itself: nobody means a container to look after by `postgres:17`. */
const ours = /^(postgres|redis|valkey)(:|$)/;
/** `docker run …`, as a README has it: the image, and what `-e` sets. */
function dockerRun(text: string): Item | null {
  const words = text.match(/"[^"]*"|'[^']*'|[^\s"']+(?:"[^"]*"|'[^']*')*/g) ?? [];
  const takes = /^(-[pvwumh]|--(name|publish|volume|network|user|restart|platform|env-file|memory|hostname|workdir))$/;
  const variables: Record<string, string> = {};
  const set = (pair = "") => {
    const m = /^["']?([A-Za-z_]\w*)=([\s\S]*)$/.exec(pair);
    if (m) variables[m[1]] = m[2].replace(/^["']|["']$/g, "");
  };
  for (let i = 2; i < words.length; i++) {
    if (/^(-e|--env)$/.test(words[i])) set(words[++i]);
    else if (/^(-e|--env)=/.test(words[i])) set(words[i].replace(/^(-e|--env)=/, ""));
    else if (takes.test(words[i])) i++;
    else if (!words[i].startsWith("-") && words[i] !== "\\") return image.test(words[i]) ? imageItem(words[i], Object.keys(variables).length ? variables : undefined) : null;
  }
  return null;
}
/** A link, a command or an image that says by itself what to add. `strict`: it was pasted, so what could be a password isn't taken for an image. */
export function sayable(typed: string, strict = false): Item | null {
  const text = clean(typed).replace(/^\$\s*/, "").replace(/^docker pull\s+/, "");
  if (/^docker run\s/.test(text)) return dockerRun(text);
  const link = gitLink(text);
  if (link) {
    const { url, host, path, branch, root } = link;
    return { id: "git:" + url + (root ?? ""), kind: "repo", logo: host === "github.com" ? "github" : undefined, title: path + (root ? "/" + root : ""), sub: host, act: "Deploy", does: { type: "deploy", code: { from: "git", url, branch, root } } };
  }
  if (!text || /\s/.test(text)) return null;
  // `https://mcp.acme.com`, `https://acme.com/mcp`: a server that says what it is.
  if (/^(https:\/\/)?(mcp\.[\w-]+\.|(?:[\w-]+\.)+[a-z]{2,}\/(?:.*\/)?(mcp|sse)\/?$)/i.test(text)) return serverUrl(text) ? servers(text)[0] : null;
  if (/^https?:/i.test(text) || ownerName.test(text) || ours.test(text)) return null;
  return image.test(text) && (strict ? text.includes("/") || version.test(text) : /[/:]/.test(text)) ? imageItem(text) : null;
}
/** `acme/billing` could be a repository or an image: both are offered, the repository first. */
export const ownerName = /^[a-z0-9][\w-]*\/[\w.-]+$/i;

/** What was pasted, chosen or dropped, and isn't one word: a file, a folder, variables. Its values are in this page's memory only, and on no screen. */
export type Held = { name: string; item?: Item; given?: readonly Given[]; /** Lines that can't be read, a sentence each. */ wrong?: readonly string[] };
const configs = /^(render\.ya?ml|fly\.toml|railway\.(json|toml)|app\.json|roll\.toml|(docker-)?compose[\w.-]*\.ya?ml)$/i;
/** A connection string goes by the name everybody's code reads it under. */
const uris: readonly [RegExp, string][] = [
  [/^(postgres(ql)?|mysql|libsql):/, "DATABASE_URL"],
  [/^rediss?:/, "REDIS_URL"],
  [/^amqps?:/, "AMQP_URL"],
  [/^mongodb(\+srv)?:/, "MONGODB_URL"],
];
export function readHeld(text: string, name: string, fileOf: (text: string, name: string) => ImportFile): Held | null {
  const toml = /^\s*\[(apps|databases)[.\]]/m.test(text);
  if (configs.test(name) || toml || /^services:\s*$/m.test(text)) {
    const called = name || (toml ? "roll.toml" : "compose.yaml");
    return { name: called, item: { id: "file:" + called, kind: "service", icon: "file", title: called, act: "Deploy", does: { type: "file", file: fileOf(text, called) } } };
  }
  const uri = /^\S+:\/\/\S+$/.test(text.trim()) && uris.find(([is]) => is.test(text.trim()));
  if (uri) return { name: "Connection string", given: [{ key: uri[1], value: text.trim(), comment: "" }] };
  const { given, wrong } = read(text);
  return given.length > wrong.length ? { name: name || ".env", given, wrong } : null;
}
/** What pasting puts in the field: the text, when it's plainly something to add, else a chip that doesn't show it. */
export function pasted(text: string, fileOf: (text: string, name: string) => ImportFile, known: (words: string) => boolean): { text: string } | { held: Held } {
  const item = sayable(text, true);
  if (item?.does.type === "deploy" && item.does.variables) return { held: { name: "docker run", item, given: Object.entries(item.does.variables).map(([key, value]) => ({ key, value, comment: "" })) } };
  if (item) return { text: clean(text) };
  const held = readHeld(text, "", fileOf);
  if (held) return { held };
  const words = text.trim();
  if (ownerName.test(words) || (words.length <= 40 && !words.includes("\n") && known(words))) return { text: words };
  return { held: { name: "Pasted text" } };
}
export const folderHeld = (name: string, files: Files): Held => {
  const kept = files.filter((f) => !skipped(f.path));
  return { name, item: { id: "folder:" + name, kind: "service", icon: "folder", title: name, sub: `${kept.length.toLocaleString("en")} ${kept.length === 1 ? "file" : "files"}`, act: "Deploy", does: { type: "deploy", code: { from: "folder", name, files: kept } } } };
};

const stacks: Record<string, string> = { next: "Next.js", astro: "Astro", nuxt: "Nuxt", vite: "Vite", remix: "Remix", "@remix-run/node": "Remix", "@sveltejs/kit": "SvelteKit", sveltekit: "SvelteKit", "@nestjs/core": "NestJS", nestjs: "NestJS", express: "Express", fastify: "Fastify", hono: "Hono", django: "Django", flask: "Flask", fastapi: "FastAPI", rails: "Rails", laravel: "Laravel", axum: "Axum", hugo: "Hugo", jekyll: "Jekyll", mkdocs: "MkDocs", zola: "Zola", spring: "Spring" };
const providers: Record<Plan["provider"], string> = { dockerfile: "Dockerfile", deno: "Deno", node: "Node.js", python: "Python", go: "Go", rust: "Rust", ruby: "Ruby", php: "PHP", java: "Java", dotnet: ".NET", elixir: "Elixir", scala: "Scala", clojure: "Clojure", gleam: "Gleam", swift: "Swift", dart: "Dart", shell: "Shell script", static: "Static site", functions: "Functions", buildpacks: "Buildpacks" };
/** What an app is made with, as its makers write it. */
export const stackOf = (plan: Pick<Plan, "provider" | "framework">) => (plan.framework ? (stacks[plan.framework] ?? plan.framework.replace(/^@/, "").replace(/^./, (c) => c.toUpperCase())) : providers[plan.provider]);

/** What code turns into here: an app, only its repository's card, or nothing. */
export type Takes = "app" | "card" | undefined;
export type Things = { tiles: readonly Tile[]; /** They may not open the secrets themselves. */ asks: boolean; takes: Takes; /** An app can be made from code here. */ own?: boolean; code: readonly Item[]; templates: boolean; /** The templates that run here: all of them, unless it says. */ ready?: readonly Template[]; /** A starter makes a repository too. */ starters: boolean; servers: boolean; loose: readonly ResourceView[]; here: readonly ResourceView[]; /** The Postgres versions there are. */ versions?: readonly unknown[] };
const score = (item: Item, text: string) => {
  const title = item.title.toLowerCase();
  if (title.startsWith(text) || title.split("/").pop()!.startsWith(text)) return 3;
  const words = `${item.words ?? ""} ${title}`.toLowerCase().split(/[\s/,-]+/);
  return words.some((w) => w.startsWith(text)) ? 2 : title.includes(text) ? 1 : 0;
};
const versionIn = (words: string, versions: readonly unknown[] = []): Like | undefined => {
  const said = Number(/^v?(\d+)\b/.exec(words)?.[1]);
  return versions.includes(said) ? { pg_version: said } : undefined;
};
/** What the typed words find: the kinds first, then code, then what's ready to run. `service` and what else people call one leads to their own code. `postgres orders` is a Postgres called that, `postgres 17` one of that version, and `cassandra` a NoSQL that works like it. */
export function find(typed: string, { tiles, asks, takes, own, code, templates, ready = TEMPLATES, starters, servers: agents, loose, here, versions }: Things): Item[] {
  const text = typed.trim().toLowerCase();
  if (!text) return [];
  const [, first = "", called = ""] = /^(\S+)\s+(.+)$/.exec(text) ?? [];
  const like = (kind: ResourceKind): Like | undefined => (kind === "postgres" ? versionIn(called, versions) : kind === "nosql" && /^(scylla|cass)/.test(first || text) ? { dialect: (first || text)[0] === "s" ? "scylla" : "cassandra" } : undefined);
  // An app is found as their own code, by all that people call one.
  const kinds = tiles.filter((t) => t !== "service").map((t) => tileItem(t, asks)).map((k): Item => (k.does.type === "make" ? { ...k, does: { ...k.does, like: like(k.does.kind) } } : k));
  const named = called
    ? kinds.flatMap((k): Item[] => {
        if (k.does.type !== "make" || score(k, first) < 2) return [];
        const name = slug(k.does.kind === "postgres" && k.does.like ? called.replace(/^v?\d+/, "") : called);
        return name ? [{ ...k, id: k.id + ":" + name, sub: "called " + name, does: { ...k.does, name } }] : k.does.like ? [k] : [];
      }).slice(0, 2)
    : [];
  const bare = text.replace(/:[\w.-]*$/, "");
  // A repository in no project is offered once, to deploy.
  const rest = loose.filter((v) => v.kind !== "repo" || !code.some((c) => c.title === v.ref));
  const all = [...here.map(joinItem), ...kinds, ...(own ? [ownCode[1], aFile] : []), ...rest.map(looseItem), ...code, ...(templates ? ready.map(templateItem) : []), ...(templates && starters ? [starter] : []), ...(agents ? KNOWN_SERVERS.map((s) => ({ ...serverItem(s), sub: "MCP server" })) : [])];
  const found = all
    // What's here already comes before another one like it.
    .map((item) => ({ item, score: score(item, bare) + (item.does.type === "join" ? 2 : 0) }))
    .filter((x) => x.score > (x.item.does.type === "join" ? 2 : 0))
    .sort((a, b) => b.score - a.score)
    .map((x) => x.item);
  if (takes && ownerName.test(text)) {
    const mine = found.filter((i) => /^(repo|source):/.test(i.id));
    const link = "https://github.com/" + clean(typed);
    const there = mine.some((i) => i.title.toLowerCase() === text) ? [] : [{ ...(takes === "app" ? sayable(link)! : linkCard(gitLink(link)!)), sub: "On GitHub" }];
    return [...mine, ...there, ...(takes === "app" ? [guessed(text)] : [])].slice(0, 7);
  }
  if (own && saysApp(first || text)) {
    // A bucket called app-logs isn't what's meant by "app".
    const theirs = found.filter((i) => ["join", "bring"].includes(i.does.type) || i.id.startsWith("repo:") || (i.does.type === "place" && (i.kind === "service" || i.kind === "repo" || i.title.toLowerCase() === text)));
    const later = [...kinds.filter((k) => k.does.type === "function"), ...(templates && starters ? [starter] : [])];
    const rest = found.filter((i) => i.id !== "new:repo" && ![...theirs, ...ownCode, ...later].some((o) => o.id === i.id));
    return [...theirs.slice(0, 3), ...ownCode, ...later, ...rest].slice(0, 7);
  }
  if (named.length || found.length) return [...named, ...found].slice(0, 7);
  return /^[a-z0-9][a-z0-9._-]+$/.test(text) && templates ? [guessed(text)] : [];
}

/** Not released: where one is off nothing says that it's coming (docs/databases/switching-on.md). */
const UNRELEASED: ReadonlySet<Tile> = new Set<Tile>(["sqlite", "mysql"]);

/** Of what's asked for by name and this rolld doesn't run, what it's called. */
export function absent(typed: string, off: ReadonlySet<ResourceKind> = new Set()): string | undefined {
  const [word] = typed.trim().toLowerCase().split(/[\s:]/);
  if (word.length < 3) return;
  const tile = TILES.find((t) => t !== "service" && off.has(t as ResourceKind) && !UNRELEASED.has(t) && score(tileItem(t, false), word) >= 2);
  return tile ? said[tile][0] : off.has("service") && (appWords.includes(word) || /^(functions?|templates?|docker|images?)$/.test(word)) ? "apps" : undefined;
}

/** The kinds whose product is only open to roll's own admins for now, as the tiles call them. */
export const closedTo = (refused: ReadonlySet<ResourceKind> = new Set()) => CREATABLE.filter((k) => refused.has(k) && !UNRELEASED.has(k)).map((k) => (k === "service" ? "apps" : said[k][0]));

/** Said of what people look for here and can't have. */
export const notYet = (names: readonly string[]) => (names.length ? `${few(names, names.length).replace(/^./, (c) => c.toUpperCase())} ${names.length > 1 || names[0] === "apps" ? "aren't" : "isn't"} available here yet.` : undefined);

/** What there is besides: what's been made and is on no canvas, and what's ready to run. */
export const more = ({ loose, templates, ready = TEMPLATES, starters }: Pick<Things, "loose" | "templates" | "ready" | "starters">): Item[] => [...(templates ? [...ready.map(templateItem), ...(starters ? [starter] : [])].map((i) => ({ ...i, under: "Ready to run" })) : []), ...loose.map((v) => ({ ...looseItem(v), hint: undefined, under: "In no project" }))];

/** Which repository, for a card of its own: one that's on roll, one of GitHub's, a link to one anywhere, or a new one by that name. */
export function sources(typed: string, { repos, github, owner, project, named }: { repos: readonly Repo[]; github: readonly { repo: GithubRepo; installation: number }[]; owner: string; project: ReadonlySet<string>; named: string }): Item[] {
  const link = gitLink(typed);
  if (link) return [linkCard(link)];
  const words = typed.trim().toLowerCase();
  const here = repos.filter((r) => !project.has(r.full_name) && r.full_name.toLowerCase().includes(words)).map((repo) => cardItem(repo));
  const there = github.filter(({ repo }) => !(repo.connected_repo && (project.has(repo.connected_repo) || repos.some((r) => r.full_name === repo.connected_repo))) && repo.full_name.toLowerCase().includes(words)).map(({ repo, installation }) => githubItem(repo, installation, "card"));
  const name = slug(lastOf(words)) || slug(named) || "app";
  const fresh: Item[] = owner && !repos.some((r) => r.full_name === `${owner}/${name}`) ? [{ id: "source:new", kind: "repo", title: `${owner}/${name}`, sub: "New and empty", act: "Create", does: { type: "source", pick: { type: "new", name, visibility: "private" } } }] : owner ? [] : [{ id: "source:new", kind: "repo", title: name, sub: "New and empty", act: "Choose", does: { type: "sheet", sheet: "repo" } }];
  const hosts: Item = { id: "source:hosts", kind: "repo", title: "GitLab, Bitbucket and others", sub: "Connect one, or use a login", act: "Choose", does: { type: "sheet", sheet: "repo" } };
  const found = [...here, ...there].slice(0, words ? 6 : 5);
  return words ? [...found, ...fresh, hosts] : [...fresh, ...found, hosts];
}
