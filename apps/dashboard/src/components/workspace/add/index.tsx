import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import { costSaid } from "@/lib/app-cost";
import { CI_RAN, type CiRan } from "@/lib/ci-ran";
import { useTemplates } from "@/lib/use-templates";
import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import { appsApi, type Service } from "@/lib/apps-api";
import { mainEnvironment } from "@/lib/apps-services";
import { useOnFree } from "@/lib/billing-summary";
import type { GithubRepo, Repo } from "@/lib/code-api";
import { LINKABLE, useAccessKnown, type FileAccess } from "@/lib/linkable";
import { gatewayApi, type Upstream } from "@/lib/mcp-gateway-api";
import { noticeFailed } from "@/lib/notice";
import { addRepo } from "@/lib/project-repos";
import { generateValue } from "@/lib/secrets-generate";
import { looksSecret } from "@/lib/secret-names";
import { momentMs } from "@/lib/time";
import { placedIn } from "@/lib/resource-key";
import { secretsApi, type Environment, type Op } from "@/lib/secrets-api";
import { secretsChanged } from "@/lib/workspace-secrets-card";
import type { ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL, resourceKey, suggestName, type Like, type ResourceView } from "@/lib/workspace-resources";
import { workspace, type Staged, type WorkspaceState } from "@/lib/workspace-store";
import type { UpstreamStart } from "../../access/mcp-upstream-admin";
import type { ServicePreset } from "../../apps/new-service";
import { applyImport, fileOf, readImport, without, type ImportRead } from "../../apps/import-run";
import type { May } from "../may";
import { useWrite } from "../../resource/secrets/write";
import type { Note } from "../canvas";
import { useGithub, useGithubTrip, type Hub } from "../github-import";
import { useRepoOwner } from "../repo-picker";
import { trouble, type Trouble } from "../trouble";
import { Joined } from "../team/joined";
import { useChoices } from "./choices";
import { useQuote, useRead, useRepos, type Read } from "./code";
import { placeStyle, type Early } from "./coming";
import { Field, type Ask, type Join } from "./field";
import { absent, aFile, byFit, cardItem, clean, closedTo, find, folderHeld, githubItem, gitLink, joinItem, linkCard, more, notYet, ownCode, pasted, readHeld, repoItem, sayable, serverName, servers, sources, starter, templatesItem, tileItem, TILES, unique, type Files, type Held, type Item, type Scope, type Takes, type Things } from "./items";
import { bring, deploy, deployFunction, type Links } from "./run";

export type Spot = { x: number; y: number };
export type Adding = { place: "middle" | "spot" | "inline"; /** Where on the page. */ screen?: Spot; /** Where on the canvas. */ at?: Spot; /** The card it's for. */ from?: string; scope?: Scope; /** Their code was asked for, with what New project made beside it. */ code?: boolean; /** What was pasted on the canvas, or dropped on it (a folder by its name). */ pasted?: string; dropped?: { name: string; files: Files } };
/** What the page does with what's added. */
export type Lands = {
  /** A store, made at once: its card says how that goes. */
  make: (kind: ResourceKind, name: string, at: Spot, link?: Staged["link"], like?: Like) => void;
  app: (made: Service, at: Spot, links?: Links) => void;
  repo: (made: Repo) => void;
  server: (made: Upstream, at: Spot) => void;
  place: (view: ResourceView, at: Spot) => void;
  join: (app: string, to: string, access?: FileAccess) => void;
  secret?: () => void;
  /** They may not open the secrets here: who lets them. */
  askSecret?: () => void;
  /** Says it at a card. What it answers takes it away again, if it's still there. */
  note: (note: Note) => void | (() => void);
  sheet: (sheet: { app?: ServicePreset } | { repo: true } | { ci: true } | { server: UpstreamStart }, at: Spot) => void;
};

/** What went wrong. A refusal says who could do it, not which role can't. */
function why(e: unknown, project: string): Trouble {
  const { code, body } = (e ?? {}) as { code?: string; body?: { code?: string } };
  const refusal = code ?? body?.code;
  if (refusal === "forbidden") return { says: `Ask an admin of ${project} to add this.` };
  if (refusal === "operator_only") return { says: "Only this roll's own admins can add this." };
  return trouble(e, "roll couldn't add it just now. Try again in a moment.");
}
/** What a joined store sets, so nobody is asked for it. */
const sets: Partial<Record<ResourceKind, readonly string[]>> = { postgres: ["DATABASE_URL", "PGHOST", "PGPORT", "PGUSER", "PGPASSWORD", "PGDATABASE"], redis: ["REDIS_URL"], sqlite: ["DATABASE_URL", "DATABASE_AUTH_TOKEN"], mysql: ["DATABASE_URL"] };

/** Reads GitHub once it's known whose. */
function Listens({ owner, q, tell }: { owner: string; q: string; tell: (hub: Hub, again: () => void) => void }) {
  const { hub, reload } = useGithub(owner, q);
  useEffect(() => tell(hub, reload), [hub, reload, tell]);
  return null;
}
/** Why GitHub's repositories aren't in the list, as the server says it. What isn't about GitHub, like a request that never arrived, tells nobody anything. */
const aboutHub = (problem: string) => /^GitHub\b/.test(problem);
const missesHub = (hub: Hub & { at: "failed" }) =>
  hub.refusedSince
    ? `GitHub hasn't accepted roll's sign-in since ${momentMs(hub.refusedSince * 1000)}, so its repositories aren't here. Connect again if it stays like this.`
    : `${aboutHub(hub.problem) ? hub.problem.split(";")[0].replace(/\.$/, "") : "roll couldn't read GitHub just now"}. Its repositories aren't in this list.`;

/** Everything there is to add to a project, in one field: what's typed, pasted or dropped says what it is. */
export function Add({ adding, ws, project, may, services: listed, envs, spot, lands, early, close }: { adding: Adding; ws: WorkspaceState; project: WorkspaceProject; may: May; /** Null while they aren't read. */ services: readonly Service[] | null | undefined; envs: readonly Environment[]; /** Where the next card goes. */ spot: () => Spot; lands: Lands; /** What was typed before this was here. */ early?: RefObject<Early>; close: () => void }) {
  const services = listed ?? noApps;
  /** An app can be let only read a bucket's files here. */
  const known = useAccessKnown(listed);
  /** What it may do with them, asked each time and never more than was picked. */
  const [access, setAccess] = useState<FileAccess>();
  const [text, setText] = useState("");
  const [still] = useState(() => !!early?.current.shown);
  const [held, setHeld] = useState<Held>();
  const [scope, setScope] = useState(adding.scope);
  const [picked, setPicked] = useState<string>();
  const [turned, setTurned] = useState<ReadonlySet<string>>(new Set());
  /** Which one of several the code gets of a kind it uses, by kind; `none` is an answer too. */
  const [chosen, setChosen] = useState<Readonly<Record<string, string>>>({});
  const [folders, setFolders] = useState<readonly string[]>();
  const [asking, setAsking] = useState(false);
  const [answers, setAnswers] = useState<Readonly<Record<string, string>>>({});
  const [busy, setBusy] = useState<{ id: string; step: string }>();
  const [wrong, setWrong] = useState<{ id: string } & Trouble>();
  const [imported, setImported] = useState<{ id: string; read: ImportRead }>();
  /** What was picked for a new one of a kind, whatever it ends up being called. */
  const [liked, setLiked] = useState<Partial<Record<ResourceKind, Like>>>({});
  /** What came from GitHub while this is open, by its name there. */
  const [brought, setBrought] = useState<ReadonlyMap<string, Repo>>(new Map());
  const [hub, setHub] = useState<Hub>({ at: "loading" });
  /** Asks GitHub once more. What it said before stays until it answers. */
  const askHub = useRef<() => void>(undefined);
  const [askingHub, setAskingHub] = useState(false);
  const hear = useCallback((is: Hub, again: () => void) => {
    askHub.current = again;
    setHub(is);
    setAskingHub(false);
  }, []);
  const reads = useRef(new Map<string, Read>());
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => void (alive.current = false);
  }, []);

  const { makes } = may;
  // Without an app here only this has asked the server.
  const lends = (key: string) => may.lends(key) || (known && may.on(key, "reveal"));
  /** Asked for a moment ago and still being made: as good as here. */
  const coming = useMemo(() => (ws.staged[project.id] ?? []).filter((s) => s.phase !== "failed"), [ws.staged, project.id]);
  const apps = ws.kinds.has("service") && makes("service");
  const repositories = ws.kinds.has("repo") && makes("repo");
  const ready = useTemplates();
  const takes: Takes = apps ? "app" : repositories ? "card" : undefined;
  // An MCP server is no kind to make like the rest: it's offered wherever its product is on.
  const agents = !ws.off?.has("mcp_upstream") && !ws.refused?.has("mcp_upstream") && makes("mcp_upstream");
  /** Its machines are there, and whoever arranges the canvas may put a repository's card on it. */
  const ci = useKnown<CiRan>(CI_RAN, { read: () => callQuiet<CiRan>(CI_RAN) }).value?.available && may.arranges;
  /** The names a new one can't have: an app's are the project's own, a store's are everybody's. */
  const taken = (kind: ResourceKind) => new Set(kind === "service" ? services.map((s) => s.name) : [...[...ws.inventory.values()].filter((v) => v.kind === kind).map((v) => v.name), ...(ws.staged[project.id] ?? []).filter((s) => s.kind === kind).map((s) => s.name)]);
  const choices = useChoices((kind) => ws.kinds.has(kind) && makes(kind));
  const from = project.resources.map((r) => ws.inventory.get(resourceKey(r))).find((v) => v && resourceKey(v) === adding.from);
  const at = useRepoOwner(project.owner, ws.kinds.has("repo"));
  const repos = useRepos(ws.kinds.has("repo"));
  const typed = text.trim();
  // Asked for by name and not offered: this roll doesn't run it, or this person may not make it.
  const [unrun, barred] = [absent(typed, new Set([...(ws.off ?? []), ...(ws.refused ?? [])])), absent(typed, new Set([...ws.kinds].filter((k) => !makes(k))))];
  const unmade = unrun ? notYet([unrun]) : barred && `Only an admin of ${project.name} can add ${barred}.`;
  // A secret typed by hand is offered like a pasted one, and no more shown than that.
  const looked = held ?? (typed && !scope ? (readHeld(typed, "", fileOf) ?? undefined) : undefined);
  /** A folder or a Compose file makes an app, and none can be made. */
  const unable = !apps && !!looked?.item;
  const file = looked && unable ? { ...looked, item: undefined } : looked;
  const hidden = !held && (!!file?.given || /:\/\/[^\s/@]*:/.test(typed));
  const trip = useGithubTrip(at.owner, `/dashboard/projects/${project.id}?add=${scope === "repo" ? "repo" : "service"}`, undefined, hub);
  const tripped = trip.problem ? trouble(trip.problem, "roll couldn't get to GitHub just now. Try again in a moment.") : undefined;

  const views = useMemo(() => project.resources.flatMap((r) => ws.inventory.get(resourceKey(r)) ?? []).filter((v) => v.state !== "missing" && v.state !== "off"), [project.resources, ws.inventory]);
  const github = useMemo(() => (hub.at === "listed" ? hub.accounts.flatMap((a) => a.repos.filter((r) => !r.readOnly).map((repo: GithubRepo) => ({ repo, installation: a.id }))) : []), [hub]);
  const things = useMemo((): Things & { recent: Item[] } => {
    const used = new Set(services.flatMap((s) => (s.source.kind === "repo" ? [s.source.repo] : [])));
    const here = new Set(project.resources.flatMap((r) => (r.kind === "repo" ? [r.ref] : [])));
    const code = [
      ...(repos ?? []).map((r) => (apps ? repoItem(r) : cardItem(r, here.has(r.full_name)))),
      ...github.filter(({ repo }) => !(repo.connected_repo && repos?.some((r) => r.full_name === repo.connected_repo))).map(({ repo, installation }) => {
        const has = brought.get(repo.full_name);
        if (!apps) return githubItem(repo, installation, "card");
        return has ? { ...repoItem(has), id: "repo:" + repo.full_name.toLowerCase() } : githubItem(repo, installation);
      }),
    ];
    /** Nothing is in them yet, so there's nothing to deploy. */
    const empty = new Set(repos?.flatMap((r) => (r.head === null ? [r.full_name] : [])));
    const kindOf = from?.kind;
    const linked = new Set(services.find((s) => s.id === from?.ref)?.links?.map((l) => `${l.kind}:${l.ref}`));
    const placed = placedIn(ws.projects);
    const repoName = (i: Item) => (i.does.type === "deploy" && i.does.code.from === "repo" ? i.does.code.repo : "");
    return {
      tiles: TILES.filter((t) => {
        // For an app and its repository too: it tests them.
        if (t === "ci") return !!ci && (!kindOf || kindOf === "service" || kindOf === "repo");
        if (kindOf === "repo") return false;
        if (kindOf === "service") return t !== "secrets" && t !== "function" && t !== "service" && ws.kinds.has(t) && may.joins(t) && !!LINKABLE[t];
        if (t === "function" || t === "service") return apps;
        if (kindOf) return false;
        return t === "secrets" ? !!(lands.secret ?? lands.askSecret) : t === "mcp_upstream" ? agents : ws.kinds.has(t) && makes(t);
      }),
      asks: !lands.secret,
      takes,
      own: apps && kindOf !== "service" && kindOf !== "repo",
      code: takes && kindOf !== "service" && kindOf !== "repo" ? code : [],
      recent: takes ? code.filter((i) => i.does.type !== "show" && !used.has(repoName(i)) && !empty.has(repoName(i))).sort((a, b) => Number(here.has(repoName(b))) - Number(here.has(repoName(a)))).slice(0, 4).map((i) => ({ ...i, under: "Repositories" })) : [],
      templates: apps && !from,
      ready,
      starters: repositories,
      servers: !from && agents,
      loose: from || !may.arranges ? [] : [...ws.inventory.values()].filter((v) => !placed.has(resourceKey(v)) && v.state !== "missing"),
      versions: choices.postgres?.of.map((o) => o.value),
      here: !from || kindOf === "repo" ? [] : kindOf === "service" ? byFit([...views.filter((v) => v.kind !== "service" && LINKABLE[v.kind] && !linked.has(resourceKey(v)) && may.lends(resourceKey(v))), ...coming.filter((s) => LINKABLE[s.kind] && !s.link && may.joins(s.kind)).map((s): ResourceView => ({ kind: s.kind, ref: s.id, name: s.name, sub: "", state: "starting", stateLabel: "Creating", meta: "", stats: [], facts: [] }))]) : views.filter((v) => v.kind === "service" && may.on(resourceKey(v), "write") && !services.find((s) => s.id === v.ref)?.links?.some((l) => `${l.kind}:${l.ref}` === adding.from)),
    };
  }, [repos, github, brought, services, project.resources, ws.projects, ws.inventory, ws.kinds, agents, views, from?.kind, from?.ref, adding.from, apps, ready, repositories, takes, lands.secret, lands.askSecret, may, choices.postgres, coming, ci]);

  /** A link or an image, as it's typed. A repository roll has already, or GitHub lets it have, is that one. */
  const link = useMemo((): Item | null => {
    const item = typed && (!scope || scope === "code") && !file ? sayable(typed) : null;
    if (item?.does.type !== "deploy") return item;
    if (item.does.code.from !== "git") return apps ? item : null;
    if (!takes || (apps && (item.does.code.branch || item.does.code.root))) return apps ? item : null;
    const { url } = item.does.code;
    const same = (u?: string | null) => !!u && gitLink(u)?.url.toLowerCase() === url.toLowerCase();
    const mine = repos?.find((r) => same(r.remote?.web_url) || same(r.remote?.clone_url) || r.web_url.toLowerCase() === url.toLowerCase());
    const theirs = things.code.find((i) => i.does.type === "bring" && same(`https://github.com/${i.title}`));
    if (apps) return mine ? repoItem(mine) : (theirs ?? item);
    return (mine && things.code.find((i) => i.title === mine.full_name)) ?? theirs ?? linkCard(gitLink(typed)!);
  }, [typed, scope, file, repos, things.code, apps, takes]);
  const [sealed, setSealed] = useState<ReadonlyMap<string, ReadonlySet<string>>>();
  // Names only: what a pasted .env would find there.
  const pastes = !!file?.given && !file.item && !!lands.secret;
  const already = () => secretsApi(project.id).grid("/").then((g) => new Map(envs.map((e) => [e.slug, new Set(g.rows.filter((r) => r.cells[e.slug]).map((r) => r.key))])));
  useEffect(() => {
    if (!pastes || sealed) return;
    let live = true;
    already().then((now) => live && setSealed(now), () => {});
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `already` is these
  }, [pastes, sealed, envs, project.id]);

  const items = useMemo((): Item[] => {
    if (file) {
      if (file.item) return [file.item];
      const names = file.given?.map((g) => g.key) ?? [];
      if (!names.length) return [];
      const into = lands.secret
        ? envs.filter((e) => may.on("secrets", "write", e.slug)).map((e): Item => {
            const there = names.filter((n) => sealed?.get(e.slug)?.has(n)).length;
            const left = names.length - there;
            return { id: "set:" + e.slug, kind: "secrets", title: e.name, under: "Secrets, for every app", sub: there ? (left ? `${there} there already, kept` : "All there already") : undefined, act: left ? `Set ${left}` : "Open", does: { type: "set", env: e.slug } };
          })
        : [];
      return [...into, ...services.filter((s) => mainEnvironment(s) && may.on("service:" + s.id, "write", mainEnvironment(s)!.name)).map((s): Item => ({ id: "set:" + s.id, kind: "service", logo: ws.inventory.get("service:" + s.id)?.logo, title: s.name, under: "Only for one app", sub: "In " + mainEnvironment(s)!.name, act: `Set ${names.length}`, does: { type: "set", service: s.id } }))];
    }
    if (scope === "repo") return sources(typed, { repos: repos ?? [], github, owner: at.first ? "" : at.owner, project: new Set(project.resources.flatMap((r) => (r.kind === "repo" ? [r.ref] : []))), named: project.name });
    if (scope === "mcp") return servers(typed);
    if (scope === "more") return more(things).filter((i) => (i.title + " " + i.sub).toLowerCase().includes(typed.toLowerCase()));
    if (link) return [link];
    if (scope === "code") return [...things.code.filter((i) => i.title.toLowerCase().includes(typed.toLowerCase())).slice(0, 8), ...(typed ? [] : [...ownCode.slice(1), ...(from ? [] : [aFile, ...(repositories ? [starter] : []), ...(ready.length ? [templatesItem(ready)] : [])])])];
    // One that will be made says what it will be called, so the name can be typed after it.
    if (typed) {
      const found = find(typed, things);
      // One of roll's own that they can't have isn't an image that happens to be called so.
      if (unmade && found.every((i) => i.guess)) return [];
      return found.map((i) => (i.does.type === "make" && !i.does.name && choices[i.does.kind] ? { ...i, sub: "called " + suggestName(i.does.kind, project.name, taken(i.does.kind)) } : i));
    }
    if (from?.kind === "repo") return [{ ...(repos?.find((r) => r.full_name === from.ref) ? repoItem(repos.find((r) => r.full_name === from.ref)!) : { id: "repo:" + from.ref, kind: "repo" as const, title: from.ref, act: "Deploy" }), hint: undefined, does: { type: "deploy", code: { from: "repo", repo: from.ref } } }];
    return from?.kind === "service" ? [] : things.recent;
  }, [file, scope, typed, link, things, repos, github, at.first, at.owner, project, from, apps, envs, sealed, services, ws.inventory, lands.secret, may, choices, repositories, ready, unmade]);
  const here = useMemo(() => (from && !typed && !file ? things.here.map(joinItem) : []), [from, typed, file, things.here]);
  const tiles = useMemo(() => (file || typed || scope ? [] : things.tiles.map((t) => tileItem(t, things.asks))), [file, typed, scope, things.tiles, things.asks]);

  // ── what's picked, looked into before it's made ──
  // Its + joins it to what's here. With nothing here that fits, the kinds come first: something new for it.
  const app = from?.kind === "service";
  const lead = app && !here.length;
  const shown = [...(lead ? tiles : []), ...here, ...items, ...(lead ? [] : tiles)];
  // Asked for their code, Enter is the first of it, or the way to it: never one more of what's just been made.
  const theirs = !!adding.code && !typed && !file && !scope;
  const item = shown.find((i) => i.id === picked) ?? (theirs ? items[0] : shown.find((i) => !i.guess));
  /** What New project made a moment ago: this lies over its cards. */
  const made = !theirs ? [] : [...coming.map((s) => ({ kind: s.kind, name: s.name, still: true })), ...project.resources.filter((r) => Date.now() - r.added_at < 600_000).flatMap((r) => ws.inventory.get(resourceKey(r)) ?? []).map((v) => ({ kind: v.kind, name: v.name, still: false }))];
  const code = item?.does.type === "deploy" ? item.does.code : undefined;
  const first = useRead(code, undefined, reads.current);
  // Nothing to run at its top, but in its folders: the first of them, until somebody says which.
  const inside = folders ?? (first?.wrong && first.folders?.length ? [first.folders[0].root] : []);
  const other = useRead(inside.length ? code : undefined, inside[0], reads.current);
  const read = inside.length ? other : first;
  const quote = useQuote(!!code);
  const free = useOnFree(project);
  const kind = item?.does.type === "make" && typed ? item.does.kind : undefined;
  const like: Like = item?.does.type === "make" ? { ...item.does.like, ...liked[item.does.kind] } : {};
  const pick = (id: string | undefined) => {
    if (id === item?.id) return;
    setPicked(id);
    setTurned(new Set());
    setChosen({});
    setFolders(undefined);
    setAsking(false);
    setWrong(undefined);
    setAccess(undefined);
  };
  /** What the code uses, with what the project has of it: its one, a choice of several, or a new one. */
  const joins: Join[] = useMemo(() => {
    if (!code) return [];
    const given: Join[] = from && from.kind !== "service" && from.kind !== "repo" ? [{ id: resourceKey(from), kind: from.kind, ref: from.ref, name: from.name, on: true }] : [];
    const more = (read?.plan?.uses ?? []).flatMap((kind): Join[] => {
      if (given.some((g) => g.kind === kind)) return [];
      const here = project.resources.filter((r) => r.kind === kind);
      const have = [
        ...here.filter((r) => lends(resourceKey(r))).map((r) => ({ id: resourceKey(r), ref: r.ref, name: ws.inventory.get(resourceKey(r))?.name ?? KIND_LABEL[kind] })),
        ...coming.filter((s) => s.kind === kind).map((s) => ({ id: s.id, coming: s, name: s.name })),
      ];
      if (have.length) return have.map((h) => ({ ...h, kind, on: have.length === 1, oneOf: have.length > 1 || undefined }));
      // Somebody else has to connect the one here: it's named, and a second one isn't what the app was written for.
      if (here.length) return [];
      return ws.kinds.has(kind) && makes(kind) ? [{ id: "new:" + kind, kind, name: "a new " + KIND_LABEL[kind], on: true }] : [];
    });
    return [...given, ...more].map((j) => ({ ...j, on: j.oneOf ? chosen[j.kind] === j.id : j.on !== turned.has(j.id) }));
  }, [code, from, read?.plan, project.resources, ws.inventory, ws.kinds, turned, chosen, may, makes, coming]);
  const joined = joins.filter((j) => j.on);
  /** What it uses that this person can't connect. */
  const apart = (read?.plan?.uses ?? []).flatMap((kind) => {
    const here = project.resources.filter((r) => r.kind === kind);
    return joins.some((j) => j.kind === kind) ? [] : here.map((r) => ws.inventory.get(resourceKey(r))?.name ?? KIND_LABEL[kind]);
  });
  /** The bucket it joins to an app: one that's here, or one that's made (null). */
  const bucketOf = (does: Item["does"] | undefined) => (does?.type === "join" ? (does.key.startsWith("bucket:") ? does.key : from?.kind === "bucket" ? resourceKey(from) : undefined) : does?.type === "make" && does.kind === "bucket" && from?.kind === "service" ? null : undefined);
  const mayGive = (bucket: string | null) => may.on(bucket ?? "project", "admin");
  const bucket = (() => {
    const its = bucketOf(item?.does);
    if (its !== undefined || item?.does.type === "join" || item?.does.type === "make") return its;
    const joins = joined.find((j) => j.kind === "bucket");
    return joins && (joins.ref ? joins.id : null);
  })();
  /** Of what was asked, what this person may give. */
  const gives = known && bucket !== undefined && mayGive(bucket);
  // One made for the app is empty: an app that only read it could do nothing with it.
  const files: FileAccess | undefined = known ? (gives ? (access ?? (bucket === null ? "write" : "read")) : "read") : undefined;
  /** Nobody is given somebody's data without being asked whose. */
  const unsaid = joins.some((j) => j.oneOf && !chosen[j.kind]);
  const given = item?.does.type === "deploy" ? (item.does.variables ?? {}) : {};
  const asks: Ask[] = useMemo(() => {
    if (imported && imported.id === item?.id) return Object.entries(imported.read.imp.apps).flatMap(([app, a]) => (imported.read.have.services.has(app) ? [] : (a.ask ?? []).map((q) => ({ id: `${app}/${q.name}`, name: q.name, say: q.ask, was: q.default ?? "", needed: true }))));
    const known = new Set([...Object.keys(given), ...joined.flatMap((j) => sets[j.kind] ?? [])]);
    return (read?.plan?.variables ?? []).filter((n) => !known.has(n)).map((name) => ({ id: name, name, was: "" }));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `given` is the item's
  }, [imported, item, read?.plan, joined.map((j) => j.id).join()]);

  // ── making it ──
  const { write } = useWrite(project.id, { envs, changed: secretsChanged } as unknown as Parameters<typeof useWrite>[1]);
  const step = (id: string) => (now: string) => alive.current && setBusy({ id, step: now });
  /** Does it, and closes once it stands. What went wrong is said where it was asked, or at the foot of the page when that's closed by now. */
  async function run(of: Item, work: (step: (now: string) => void) => Promise<boolean | void>) {
    if (busy) return;
    pick(of.id);
    setBusy({ id: of.id, step: "" });
    setWrong(undefined);
    try {
      const stay = await work(step(of.id));
      if (alive.current && stay !== true) close();
    } catch (e) {
      if (alive.current) setWrong({ id: of.id, ...why(e, project.name) });
      else noticeFailed(`Couldn't add ${of.title}`, e);
    }
    if (alive.current) setBusy(undefined);
  }
  function go(of: Item | undefined) {
    if (!of || busy) return;
    const { does } = of;
    // What it is stands there before it runs: an app is read first, and Enter or another click deploys it.
    if (does.type === "deploy" && of.id !== item?.id) return pick(of.id);
    // So does what an app may do with a bucket's files, for who has a choice there. On a tile there's no room for it: it goes on as a row.
    const its = known ? bucketOf(does) : undefined, tile = tiles.includes(of);
    if (its !== undefined && mayGive(its) && (tile || of.id !== item?.id)) {
      if (tile) setText(of.title.toLowerCase() + " ");
      return pick(of.id);
    }
    switch (does.type) {
      case "look":
        return look(does.scope);
      case "make": {
        const name = does.name ? unique(does.name, taken(does.kind)) : suggestName(does.kind, project.name, taken(does.kind));
        const asked = { ...does.like, ...liked[does.kind] };
        lands.make(does.kind, name, spot(), from?.kind === "service" ? { service: from.ref, kind: LINKABLE[does.kind]!, ...(its !== undefined && { access: of.id === item?.id ? files : "read" }) } : undefined, Object.keys(asked).length ? asked : undefined);
        return close();
      }
      case "secret":
        close();
        return (lands.secret ?? lands.askSecret)?.();
      case "place":
        lands.place(does.view, spot());
        return close();
      case "join": {
        const later = coming.find((s) => resourceKey({ kind: s.kind, ref: s.id }) === does.key);
        const access = its === undefined ? undefined : of.id === item?.id ? files : "read";
        close();
        // It's joined as soon as it's made.
        if (later) return workspace.updateStaged(project.id, later.id, { link: { service: from!.ref, kind: LINKABLE[later.kind]!, ...(access && { access }) } });
        return from?.kind === "service" ? lands.join(adding.from!, does.key, access) : lands.join(does.key, adding.from!, access);
      }
      case "sheet":
        return lands.sheet(does.sheet === "repo" ? { repo: true } : does.sheet === "ci" ? { ci: true } : { app: { way: "starter" } }, spot());
      case "server": {
        const { server, url } = does;
        // A vendor that takes no app of roll's own wants one registered there first; an address says nothing about how to sign in.
        if (!server || server.client !== "auto") return lands.sheet({ server: server ? { known: server.id } : url ? { url, name: serverName(url) } : {} }, spot());
        const where = spot();
        return void run(of, async () => lands.server(await gatewayApi.register({ name: server.id, url: server.url, auth: server.auth, project: project.id }), where));
      }
      case "function": {
        const where = spot();
        const kind = from && from.kind !== "service" ? LINKABLE[from.kind] : undefined;
        const links = kind ? [{ kind, ref: from!.ref, ...(kind === "bucket" && files && { access: "read" as const }) }] : [];
        return void run(of, async () => lands.app(await deployFunction(project, where, taken("service"), links), where, links));
      }
      case "bring": {
        if (does.to === "card") {
          const where = spot();
          return void run(of, async () => lands.repo(await addRepo(project.id, { type: "github", installation: does.installation, repo: does.repo }, at.owner, where)));
        }
        return void run(of, async (step) => {
          const made = await bring(does, at.owner, step);
          if (alive.current) setBrought((was) => new Map(was).set(does.repo.full_name, made));
          return true;
        });
      }
      case "source": {
        const where = spot();
        return void run(of, async () => lands.repo(await addRepo(project.id, does.pick, at.owner, where)));
      }
      case "show":
        lands.repo(does.repo);
        return close();
      case "deploy": {
        if ((does.code.from !== "image" && !read?.plan) || unsaid) return;
        const where = spot();
        const filled = Object.fromEntries(asks.flatMap((a) => (answers[a.id] ? [[a.name, answers[a.id]]] : [])));
        return void run(of, async (step) => {
          const name = (s: Service) => resourceKey({ kind: "service", ref: s.id });
          let last: Service | undefined;
          const send = await deploy(
            project,
            does.code,
            where,
            taken,
            { links: joined.flatMap((j) => (j.ref ? [{ kind: j.kind, ref: j.ref }] : [])), coming: joined.flatMap((j) => j.coming ?? []), fresh: joined.flatMap((j) => (j.ref || j.coming ? [] : [j.kind])), variables: { ...given, ...filled }, folders: inside, plan: read?.plan, files },
            step,
            (s, at, links) => lands.app((last = s), at, links),
          );
          const sent = does.code.from === "folder" && last ? lands.note({ key: name(last), text: "Uploading" }) : undefined;
          // Its card is there: the rest goes on without this.
          void send().catch((e) => noticeFailed(`Couldn't upload ${of.title}`, e)).finally(() => sent?.());
        });
      }
      case "file": {
        const now = imported?.id === of.id ? imported.read : undefined;
        const where = spot();
        const mine = of.id === item?.id ? asks : [];
        const open = mine.filter((a) => a.needed && !(answers[a.id] ?? a.was).trim());
        if (now && (stops(now) || open.length)) return setAsking(true);
        return void run(of, async (step) => {
          step("Reading it");
          const read = now ?? (await readImport(project, does.file));
          const ask = Object.entries(read.imp.apps).some(([app, a]) => !read.have.services.has(app) && a.ask?.length);
          if (!now && (stops(read) || ask)) {
            if (alive.current) {
              setImported({ id: of.id, read });
              setAsking(true);
            }
            return true;
          }
          const said: Record<string, Record<string, string>> = {};
          for (const a of mine) (said[a.id.split("/")[0]] ??= {})[a.name] = answers[a.id] ?? a.was;
          const made: Service[] = [];
          try {
            await applyImport({ project, read, spot: where, answers: said, step, made });
          } finally {
            if (made[0]) lands.app(made[0], where);
          }
        });
      }
      case "set": {
        const all = file?.given ?? [];
        if (does.env) {
          const env = envs.find((e) => e.slug === does.env)!;
          return void run(of, async () => {
            // What's there is kept, so nothing is written before that's known.
            const there = (sealed ?? (await already())).get(env.slug);
            const ops = all.filter((g) => !there?.has(g.key)).map((g): Op => ({ op: "set", key: g.key, value: g.value, ...(g.comment && { comment: g.comment }), ...(g.sensitive && { tags: ["sensitive"] }) }));
            if (!ops.length) return lands.secret?.();
            const what = ops.length === 1 ? ops[0].key : `${ops.length} secrets`;
            return !(await write([{ env: env.slug, path: "/", ops }], { done: `Saved ${what} in ${env.name}`, failed: `Couldn't save ${what}`, message: `added ${what}` }));
          });
        }
        const s = services.find((x) => x.id === does.service)!;
        return void run(of, async () => {
          await appsApi.setVariables(s.id, mainEnvironment(s)!.name, { set: Object.fromEntries(all.map((g) => [g.key, g.value])), seal: all.map((g) => g.key).filter(looksSecret) });
          lands.note({ key: "service:" + s.id, text: `${all.length} ${all.length === 1 ? "variable" : "variables"} set` });
        });
      }
    }
  }
  function look(next: Scope | undefined) {
    setScope(next);
    setText("");
    pick(undefined);
  }
  /** A file of the project's own is looked into as soon as it's here. */
  const its = apps && held?.item?.does.type === "file" ? held.item : undefined;
  useEffect(() => {
    if (!its || its.does.type !== "file") return;
    let live = true;
    setBusy({ id: its.id, step: "Reading it" });
    readImport(project, its.does.file).then(
      (read) => live && (setImported({ id: its.id, read }), setBusy(undefined)),
      (e) => live && (setWrong({ id: its.id, ...why(e, project.name) }), setBusy(undefined)),
    );
    return () => {
      live = false;
      setBusy(undefined);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once for each file
  }, [its]);

  const wants = (): ServicePreset | undefined => {
    if (item?.does.type === "function") return { way: "function" };
    if (!code || code.from === "folder") return;
    const links = joined.flatMap((j) => (j.ref ? [j.id] : []));
    return { ...(code.from === "repo" ? { repo: code.repo } : code.from === "git" ? { git: code.url } : { image: code.image }), ...(links.length && { links }) };
  };
  const preset = wants();
  useLayoutEffect(() => {
    const { text: letters, pasted: words = adding.pasted } = early?.current ?? { text: "" };
    if (early) early.current = { text: "" };
    if (words) paste(words);
    else if (letters) setText(letters);
    if (adding.dropped) void takeFiles(adding.dropped.name, adding.dropped.files);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- what it was opened with
  }, []);
  const inline = adding.place === "inline";
  return (
    <>
      {!inline && <div className="ad-back" data-still={still || undefined} data-dim={adding.place === "middle" || undefined} onPointerDown={close} />}
      {at.owners && ws.kinds.has("repo") && !app && <Listens key={at.owner} owner={at.owner} q={scope === "repo" || scope === "code" || (typed && !link && !file) ? typed : ""} tell={hear} />}
      <div className={inline ? "ad-start" : "ad-place"} data-place={adding.place} data-still={still || undefined} style={placeStyle(adding)}>
        {inline && <Joined project={project} adds />}
        <Field
          adding={adding}
          made={made}
          name={project.name}
          from={from}
          text={text}
          type={(next) => {
            setText(next);
            pick(undefined);
          }}
          hidden={hidden}
          paste={paste}
          scope={scope}
          look={look}
          held={held}
          letGo={() => {
            setHeld(undefined);
            setImported(undefined);
            pick(undefined);
          }}
          given={file?.given}
          unread={file?.wrong}
          nothing={!file || file.item || file.given ? undefined : unable ? (ws.kinds.has("service") ? "That makes an app, and here only an admin does." : "That makes an app, and this roll doesn't run apps.") : `Nothing to add in it. ${{ app: "A Git link, an image, a Compose file or a .env works.", card: "A Git link or a .env works.", none: "A .env works." }[takes ?? "none"]}`}
          takes={takes}
          links={!!takes || agents}
          missing={typed && !items.length ? unmade : undefined}
          foot={{ folder: apps, file: apps ? "Compose or .env file" : lands.secret ? ".env file" : undefined, more: apps ? "Templates and more" : things.loose.length ? "In no project" : undefined }}
          take={(name, files) => void takeFiles(name, files)}
          tiles={tiles}
          later={from ? undefined : notYet([...(ws.off?.has("postgres") ? ["Postgres"] : []), ...(ws.off?.has("service") ? ["apps"] : []), ...closedTo(ws.refused)])}
          lead={lead}
          items={items}
          here={here}
          waiting={!typed && !file && (!scope || scope === "code") && repos === undefined && !!takes && !app}
          item={item}
          pick={pick}
          go={go}
          busy={busy}
          wrong={wrong}
          read={code && code.from !== "image" ? (read ?? {}) : undefined}
          branch={code?.from === "git" ? code.branch : code?.from === "repo" ? repos?.find((r) => r.full_name === code.repo)?.default_branch : undefined}
          cost={quote && code && costSaid(quote, free, inside.length || 1)}
          folders={first?.folders ?? []}
          inside={inside}
          setFolders={setFolders}
          joins={joins}
          apart={apart}
          chosen={chosen}
          choose={(kind, id) => setChosen((was) => ({ ...was, [kind]: id }))}
          turn={(id) => setTurned((was) => (was.has(id) ? new Set([...was].filter((x) => x !== id)) : new Set([...was, id])))}
          asks={asks}
          asking={asking || (!!imported && imported.id === item?.id && asks.length > 0)}
          ask={() => setAsking(true)}
          answers={answers}
          answer={(id, value) => setAnswers((was) => ({ ...was, [id]: value }))}
          makeUp={(id) => setAnswers((was) => ({ ...was, [id]: generateValue(64) }))}
          plan={imported && imported.id === item?.id ? imported.read : undefined}
          leave={(name) => setImported((was) => was && { ...was, read: without(was.read, name) })}
          choice={kind && choices[kind]}
          like={like}
          prefer={(more) => setLiked((was) => ({ ...was, [kind!]: { ...was[kind!], ...more } }))}
          corner={(i) => {
            const choice = i.does.type === "make" ? choices[i.does.kind] : undefined;
            if (!choice) return;
            const run = () => (setText(i.title.toLowerCase() + " "), pick(i.id));
            if ("turn" in choice) return { about: `${i.title}: ${choice.turn.toLowerCase()}, or name it`, run };
            const now = (i.does.type === "make" && liked[i.does.kind]?.[choice.key]) || choice.is;
            // Its row, where it's chosen, and named by typing on.
            return { says: typeof now === "number" ? String(now) : undefined, about: `${i.title} ${choice.of.find((o) => o.value === now)?.name}: choose another, or name it`, run };
          }}
          files={known && bucket !== undefined ? { is: files!, set: setAccess, may: gives, project } : undefined}
          options={preset && (() => lands.sheet({ app: preset }, spot()))}
          github={
            !from && !typed && !file && scope !== "mcp" && scope !== "more" && ws.kinds.has("repo") && takes
              ? hub.at === "disconnected" || hub.at === "pick" || (hub.at === "listed" && !!hub.login && !hub.installations)
                ? { name: hub.at === "disconnected" && hub.expired ? "Reconnect GitHub" : "Connect GitHub", problem: tripped?.says ?? (hub.at === "disconnected" && hub.canManage === false ? `One of ${at.owner}'s admins connects it` : undefined), off: hub.at === "disconnected" && hub.canManage === false, busy: trip.leaving, run: () => (hub.at === "pick" || !at.owner ? lands.sheet({ repo: true }, spot()) : hub.at === "disconnected" ? trip.connect() : trip.install()) }
                : undefined
              : undefined
          }
          lost={
            hub.at === "failed" && takes && !app && from?.kind !== "repo" && !file && !link && scope !== "mcp" && scope !== "more"
              ? hub.refusedSince
                ? { ...(tripped ?? { says: missesHub(hub) }), act: trip.leaving ? "Going to GitHub" : "Connect again", busy: trip.leaving, run: trip.connect }
                : { says: missesHub(hub), exact: aboutHub(hub.problem) ? undefined : (trouble(hub.problem, "").exact ?? hub.problem), act: askingHub ? "Asking GitHub" : "Try again", busy: askingHub, run: () => (setAskingHub(true), askHub.current?.()) }
              : undefined
          }
          close={close}
        />
      </div>
    </>
  );

  function paste(words: string) {
    // A server's address may come without its `https://`; before a repository's there's only `git@`, which is no secret.
    const is = scope ? { text: scope === "mcp" ? clean(words).replace(/^[^/\s]+@/, "") : clean(words) } : pasted(words, fileOf, (w) => find(w, things).some((i) => i.does.type !== "deploy" || i.does.code.from !== "image"));
    pick(undefined);
    if ("text" in is) return setText(is.text);
    setHeld(is.held);
    setText("");
  }
  async function takeFiles(name: string, files: Files) {
    if (name) setHeld(folderHeld(name, files));
    else {
      const [{ file }] = files;
      // A page by itself is a whole site.
      setHeld((file.size < 1e6 && readHeld(await file.text(), file.name, fileOf)) || (/\.html?$/i.test(file.name) ? folderHeld("site", files) : { name: file.name }));
    }
    setText("");
    setScope(undefined);
    pick(undefined);
  }
}
const noApps: readonly Service[] = [];
/** Something in the file can't be done here. */
const stops = (read: ImportRead) => read.steps.some((s) => s.op === "conflict");
