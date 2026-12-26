import { ChevronRight } from "lucide-react";
import { useEffect, useId, useMemo, useState, type ReactNode } from "react";
import { forgetDrafts, useDraft } from "@/lib/drafts";
import { appsApi, parseEnv, SERVICE_NAME, type Plan, type Quote, type RootCandidate, type Service, type ServiceType, type Source } from "@/lib/apps-api";
import { costSaid } from "@/lib/app-cost";
import { appLogo } from "@/lib/app-logo";
import { useOnFree } from "@/lib/billing-summary";
import { codeApi, type Repo } from "@/lib/code-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { freeSpot, KIND_LABEL, resourceKey, suggestName, type ResourceView } from "@/lib/workspace-resources";
import { PlaceError, refreshInventory, useWorkspace, workspace } from "@/lib/workspace-store";
import { ImportPane } from "./import";
import { useKnown } from "@/lib/known";
import { LINKABLE, useAccessKnown } from "@/lib/linkable";
import { Face } from "../resource/face";
import { AccessPick, useMayGive } from "../resource/link-access";
import { stackOf } from "../workspace/add/items";
import { CopyField, Label } from "../workspace/inspector";
import { useMay } from "../workspace/may";
import { MakeButton, MakeHead, useStepFocus } from "../workspace/pick-row";
import { PlanBody } from "./plan-details";
import { FolderDeploy } from "./folder-deploy";
import { onDemand } from "../on-demand";
import { useInstallLine } from "@/lib/install-line";
import { enterSubmits } from "../ui";
import { GIT_URL, SourcePicker, StarterPane, TemplatePane, type Way } from "./new-service-source";

/** The function editor loads with its view: the sheet opens on every page. */
const NewFunction = onDemand(() => import("./new-function").then((m) => m.NewFunction));

/** What a service deploys from, once picked: a roll code repo, any Git URL, or an image. */
type From = "repo" | "git" | "image";
/** Where the sheet is: picking the source, one of the ways that make their own service, or checking what was picked. */
type View = "pick" | "set" | Exclude<Way, "image">;

/** Databases New service can make with the service (a template without a template). */
type Store = "postgres" | "redis";
const STORES: Store[] = ["postgres", "redis"];

const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60";

/** One of the project's own, or a new one, as the Add panel has them: its logo and its name. */
const chip = "inline-flex h-[26px] items-center gap-1.5 rounded-[7px] border px-2 text-[12px] whitespace-nowrap transition-colors duration-150";
const picked = "border-accent text-fg";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
/** A folder's service name: its last segment, as a name may be (`apps/web` → `web`). */
export const folderName = (root: string) =>
  (root.split("/").filter(Boolean).pop() ?? "app").toLowerCase().replace(/[^a-z0-9-]+/g, "-").slice(0, 32).replace(/^-+|-+$/g, "") || "app";

/** A word for `sh`: as is when it's plain, else in single quotes. */
const shellQuote = (w: string) => (/^[A-Za-z0-9_./-]+$/.test(w) ? w : `'${w.replace(/'/g, `'\\''`)}'`);

/** A name rolld takes, from a repo or image name: `acme/web-site` → `web-site`, `nginx:1.27` → `nginx`. */
export function nameFrom(s: string) {
  const last = s.split("/").pop()?.split(/[:@]/)[0] ?? "";
  return last.toLowerCase().replace(/[^a-z0-9-]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 32).replace(/-+$/, "");
}

/** What it may do in a bucket that's ticked. */
function InBucket({ project, bucket, writes, set }: { project: WorkspaceProject; bucket: ResourceView; writes: boolean; set: (writes: boolean) => void }) {
  const { write } = useMayGive(project, bucket.ref);
  return (
    <div className="mt-2.5">
      <p className="mb-1.5 text-[12px] text-subtle">In {bucket.name} it can</p>
      <AccessPick value={writes && write ? "write" : "read"} set={(to) => set(to === "write")} may={write} project={project} />
    </div>
  );
}

/** What New service was asked for with. */
export interface ServicePreset {
  /** Where the code is, already known (a repository's card, or what was typed into Add): the source step is done. */
  repo?: string;
  git?: string;
  image?: string;
  /** From a resource's card: what it starts linked to (`kind:ref`). */
  links?: string[];
  /** One of the other ways to deploy. */
  way?: Exclude<Way, "image">;
}

/**
 * New service, in the canvas's popup, in two steps (Railway's and Vercel's import). First where
 * the code is: one searched list of repositories, a pasted Git URL or image, a folder, a starter,
 * a template. Then what roll read from it (the build plan rolld detects, shown before anything is
 * made, so the build is never magic), its name and its databases; everything roll has a default
 * for (type, port, health check, root, variables) is folded away under one line that says what
 * the default is. A repo or an image deploys to production as soon as the service is made.
 */
export function NewServiceSheet({
  project,
  spot,
  preset,
  onClose,
  onCreated,
  onImported,
}: {
  project: WorkspaceProject;
  spot: { x: number; y: number };
  preset?: ServicePreset;
  onClose: () => void;
  onCreated: (s: Service) => void;
  /** A file's services made (already on the canvas). */
  onImported: (made: Service[]) => void;
}) {
  // What's typed is kept for the tab's life (closing the sheet by accident loses nothing), per
  // project and per card it was asked from; a made service forgets it. A registry password never.
  const starting = preset?.repo ?? preset?.git ?? preset?.image ?? "";
  const draftAt = `new-service:${project.id}:${starting}:${(preset?.links ?? []).join(",")}:${preset?.way ?? ""}:`;
  const draft = (k: string) => draftAt + k;
  const errId = useId();
  const [view, setView] = useDraft<View>(draft("view"), () => (starting ? "set" : (preset?.way ?? "pick")));
  const [from, setFrom] = useDraft<From>(draft("from"), () => (preset?.git ? "git" : preset?.image ? "image" : "repo"));
  const install = useInstallLine();
  const [repos, setRepos] = useState<Repo[] | null>(null);
  const [reposError, setReposError] = useState<string | null>(null);
  const [repo, setRepo] = useDraft(draft("repo"), () => preset?.repo ?? "");
  // Any Git URL instead (GitHub, GitLab…): no app to install, no mirror.
  const [gitUrl, setGitUrl] = useDraft(draft("gitUrl"), () => preset?.git ?? "");
  const [gitBranch, setGitBranch] = useDraft(draft("gitBranch"), () => "");
  // A roll code repo's branch to follow (Vercel's, Render's import): its default when empty.
  const [repoBranch, setRepoBranch] = useDraft(draft("repoBranch"), () => "");
  const [migrate, setMigrate] = useDraft(draft("migrate"), () => true);
  const [root, setRoot] = useDraft(draft("root"), () => "");
  // A monorepo's folders picked at once (Railway's monorepo import): one service each.
  const [pickedRoots, setPickedRoots] = useDraft<string[]>(draft("pickedRoots"), () => []);
  const [image, setImage] = useDraft(draft("image"), () => preset?.image ?? "");
  const [regUser, setRegUser] = useDraft(draft("regUser"), () => "");
  const [regPassword, setRegPassword] = useState("");
  // Bumped at each edit of the token, so a new one asks for the plan again (never the token itself in a key).
  const [loginRev, setLoginRev] = useState(0);
  const [name, setName] = useDraft(draft("name"), () => "");
  const [named, setNamed] = useDraft(draft("named"), () => false);
  const [port, setPort] = useDraft(draft("port"), () => "");
  const [health, setHealth] = useDraft(draft("health"), () => "");
  const [kind, setKind] = useDraft<ServiceType>(draft("kind"), () => "web");
  // What it costs at most with roll's defaults, said before it's made.
  const [quote, setQuote] = useState<Quote | null>(null);
  const free = useOnFree(project);
  const cost = quote && costSaid(quote, free);
  useEffect(() => {
    if (kind === "cron") return setQuote(null);
    let live = true;
    appsApi.quote({ type: kind }).then(
      (q) => live && setQuote(q),
      () => live && setQuote(null),
    );
    return () => {
      live = false;
    };
  }, [kind]);
  const [schedule, setSchedule] = useDraft(draft("schedule"), () => "");
  const [env, setEnv] = useDraft(draft("env"), () => "");
  // What's folded away: its settings, its variables, a private source's login.
  const [open, setOpen] = useState<Set<"settings" | "variables" | "login">>(new Set());
  const fold = (k: "settings" | "variables" | "login", to?: boolean) =>
    setOpen((o) => {
      const n = new Set(o);
      if (to ?? !n.has(k)) n.add(k);
      else n.delete(k);
      return n;
    });
  // The project's databases and storage, linked before the first deploy (their variables are in it).
  const ws = useWorkspace();
  const may = useMay(project);
  const linkable = useMemo(
    () => project.resources.filter((r) => LINKABLE[r.kind] && may.lends(resourceKey(r))).map((r) => ws.inventory.get(resourceKey(r))).filter((v): v is ResourceView => !!v && v.state !== "missing" && v.state !== "off"),
    [project.resources, ws.inventory, may],
  );
  const [links, setLinks] = useDraft<Set<string>>(draft("links"), () => new Set(preset?.links));
  // Asked for from a database's card: said before the code is picked.
  /** The buckets it may add and delete files in, where the server keeps that apart from reading them. */
  const [writes, setWrites] = useDraft<Set<string>>(draft("writes"), () => new Set());
  const apart = useAccessKnown(useKnown<Service[]>("the apps of " + project.id, { every: 60_000, read: () => appsApi.services(project.id) }).value);
  const starts = (preset?.links ?? []).map((k) => ws.inventory.get(k)?.name).filter(Boolean).join(", ");
  // New databases, made just before the service; those already made (a retry links them).
  const [make, setMake] = useState<Set<Store>>(new Set());
  const [made, setMade] = useState<{ kind: Store; ref: string }[]>([]);
  const [touched, setTouched] = useState(false);
  const makeable = STORES.filter((k) => ws.kinds.has(k) && may.joins(k));
  const [step, setStep] = useState("");
  const [plan, setPlan] = useState<{ key: string; plan?: Plan; error?: string } | null>(null);
  // A monorepo's folders that build on their own, offered as roots (per repo or URL).
  const [roots, setRoots] = useState<{ key: string; list: RootCandidate[] } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // The project's own repositories first.
  const inProject = useMemo(() => new Set(project.resources.filter((r) => r.kind === "repo").map((r) => r.ref)), [project.resources]);
  const [reload, setReload] = useState(0);
  useEffect(() => {
    codeApi.repos().then(
      (l) => {
        setRepos([...l].sort((a, b) => Number(inProject.has(b.full_name)) - Number(inProject.has(a.full_name)) || a.full_name.localeCompare(b.full_name)));
        setReposError(null);
      },
      (e) => setReposError(message(e)),
    );
  }, [inProject, reload]);

  /** A source picked: what the last one left (its login above all: it's another host's) doesn't follow. */
  const choose = (next: { from: From; repo?: string; git?: string; image?: string }) => {
    // The one it was, picked again (back, then forward): what was filled in is still there.
    if (next.from === from && (next.repo ?? "") === repo && (next.git ?? "") === gitUrl.trim() && (next.image ?? "") === image.trim() && source) return setView("set");
    setFrom(next.from);
    setRepo(next.repo ?? "");
    setGitUrl(next.git ?? "");
    setImage(next.image ?? "");
    setGitBranch("");
    setRepoBranch("");
    setRegUser("");
    setRegPassword("");
    setNamed(false);
    setEnv("");
    setRoot("");
    setPickedRoots([]);
    setTouched(false);
    setLinks(new Set(preset?.links));
    setMake(new Set());
    setError(null);
    setOpen(new Set());
    setView("set");
  };

  const code = from !== "image";
  const git = from === "git" ? gitUrl.trim() : "";
  // What the plan and the folders are read from.
  const target = from === "git" ? git : from === "repo" ? repo : "";
  const gitOk = from !== "git" || GIT_URL.test(git);

  // The name follows the source until it's typed.
  useEffect(() => {
    if (named) return;
    setName(nameFrom(from === "git" ? git.replace(/\.git$/, "") : from === "repo" ? repo : image));
  }, [from, repo, git, image, named]);

  // rolld's plan for the repo (or the Git URL, at its branch) and root, looked up when they settle.
  // A private repository's login, for the plan and the roots as for the service.
  const gitLogin = git && regUser.trim() && regPassword ? { git_login: { username: regUser.trim(), password: regPassword } } : {};
  const loginKey = "git_login" in gitLogin ? `${regUser.trim()}:${loginRev}` : "";
  const planKey = `${target}\n${gitBranch.trim()}\n${root.trim()}\n${loginKey}`;
  useEffect(() => {
    if (!target || !gitOk) return;
    let live = true;
    const at = root.trim() ? { root: root.trim() } : {};
    const t = setTimeout(() => {
      setPlan({ key: planKey });
      appsApi.plan(git ? { git, ...(gitBranch.trim() ? { branch: gitBranch.trim() } : {}), ...at, ...gitLogin } : { repo, ...at }).then(
        (p) => live && setPlan({ key: planKey, plan: p }),
        (e) => live && setPlan({ key: planKey, error: message(e) }),
      );
    }, git ? 800 : 350);
    return () => {
      live = false;
      clearTimeout(t);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the login is in planKey
  }, [target, gitOk, gitBranch, root, planKey]);
  const rootsKey = `${target}\n${gitBranch.trim()}\n${loginKey}`;
  useEffect(() => {
    if (!target || !gitOk || roots?.key === rootsKey) return;
    let live = true;
    const t = setTimeout(() => {
      appsApi.roots(git ? { git, ...(gitBranch.trim() ? { branch: gitBranch.trim() } : {}), ...gitLogin } : { repo }).then(
        (r) => live && setRoots({ key: rootsKey, list: r.roots }),
        () => live && setRoots({ key: rootsKey, list: [] }),
      );
    }, git ? 800 : 350);
    return () => {
      live = false;
      clearTimeout(t);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the login is in rootsKey
  }, [target, gitOk, gitBranch, rootsKey, roots?.key]);
  const read = code && plan?.key === planKey ? plan : null;

  // What the code uses, ticked until the user picks: the project's one database of that kind,
  // else a new one (with two or more, they choose).
  const uses = read?.plan?.uses;
  useEffect(() => {
    if (touched || !uses) return;
    // What it was asked for with stays linked, and stands for its kind.
    const link = new Set<string>(preset?.links);
    const fresh = new Set<Store>();
    for (const k of uses) {
      if ([...link].some((l) => l.startsWith(`${k}:`))) continue;
      const have = linkable.filter((v) => v.kind === k);
      if (have.length === 1) link.add(resourceKey(have[0]!));
      else if (have.length === 0 && ws.kinds.has(k) && may.joins(k) && !project.resources.some((r) => r.kind === k)) fresh.add(k);
    }
    setLinks(link);
    setMake(fresh);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the preset is the sheet's own (it's keyed by it)
  }, [uses, touched, linkable, ws.kinds, may]);
  const toggle = <T,>(set: (f: (s: Set<T>) => Set<T>) => void, v: T) => {
    setTouched(true);
    set((s) => {
      const n = new Set(s);
      if (n.has(v)) n.delete(v);
      else n.add(v);
      return n;
    });
  };

  const rootPart = root.trim() ? { root: root.trim() } : {};
  const source: Source | null =
    from === "git" ? (git ? { kind: "git", url: git, ...rootPart } : null) : from === "repo" ? (repo ? { kind: "repo", repo, ...rootPart } : null) : image.trim() ? { kind: "image", image: image.trim() } : null;
  const portN = port.trim() ? Number(port) : undefined;
  const portOk = portN === undefined || (Number.isInteger(portN) && portN > 0 && portN < 65536);
  const parsed = useMemo(() => parseEnv(env), [env]);
  const set = Object.keys(parsed.vars).length;
  // What its `.env.example` names that isn't set yet (a database it links sets its own URL).
  const expects = read?.plan?.variables ?? [];
  // By what's linked or made: a Redis link sets no DATABASE_URL.
  const linkedKinds = new Set<string>([...make, ...[...links].map((k) => k.split(":")[0]!)]);
  const linkedUrls = new Set([...(linkedKinds.has("postgres") ? ["DATABASE_URL", "PGHOST", "PGPORT", "PGUSER", "PGPASSWORD", "PGDATABASE"] : []), ...(linkedKinds.has("redis") ? ["REDIS_URL"] : []), ...(linkedKinds.has("sqlite") ? ["DATABASE_URL", "DATABASE_AUTH_TOKEN"] : []), ...(linkedKinds.has("mysql") ? ["DATABASE_URL"] : [])]);
  const unset = expects.filter((n) => !(n in parsed.vars) && !linkedUrls.has(n));
  // Five fields, or a macro the server reads (`@daily`, `@hourly`…).
  const scheduleOk = kind !== "cron" || schedule.trim().split(/\s+/).length === 5 || /^@(yearly|annually|monthly|weekly|daily|midnight|hourly)$/.test(schedule.trim());
  const healthOk = !health.trim() || health.trim().startsWith("/");
  // What the framework suggests (`fly launch`'s release command): its migrations before each
  // deploy, offered ticked; its health route, as the health check's default.
  const suggest = read?.plan?.suggest;
  const healthPath = health.trim() || suggest?.health_path || "";
  const ready = !!source && gitOk && SERVICE_NAME.test(name) && portOk && healthOk && scheduleOk && parsed.errors.length === 0 && !busy;
  const many = pickedRoots.length > 1;

  const create = async () => {
    if (!source) return;
    setBusy(true);
    setError(null);
    try {
      const variables = set ? { variables: parsed.vars } : {};
      const web = { ...(portN ? { port: portN } : {}), ...(healthPath ? { health_path: healthPath } : {}), ...(suggest?.pre_deploy && migrate ? { pre_deploy: suggest.pre_deploy } : {}) };
      const run = kind === "web" ? (Object.keys(web).length ? web : undefined) : kind === "cron" ? { type: kind, schedule: schedule.trim() } : { type: kind };
      const login = regUser.trim() && regPassword ? { username: regUser.trim(), password: regPassword } : null;
      const registry = from === "image" && login ? { registry: login } : from === "git" && login ? { git_login: login } : {};
      // The new databases first, each placed beside the service, so their variables are in the
      // first deploy. One made before a failure stays in the project, and a retry links it.
      const fresh = [...made];
      const taken: { x: number; y: number }[] = [...project.resources, spot];
      for (const k of make) {
        setStep(`Making the ${KIND_LABEL[k]} database…`);
        const names = new Set([...ws.inventory.values()].map((v) => v.name));
        const at = freeSpot(taken);
        taken.push(at);
        const called = suggestName(k, project.name, names);
        // Made but not placed: it exists, so it's linked (and a retry doesn't make another), and its card says what's left.
        const ref = await workspace.make(project.id, k, called, at).catch((e: unknown) => {
          if (!(e instanceof PlaceError)) throw e;
          workspace.unplaced(project.id, k, called, at, e);
          return e.ref;
        });
        fresh.push({ kind: k, ref });
        setMade([...fresh]);
        setMake((m) => {
          const n = new Set(m);
          n.delete(k);
          return n;
        });
        setLinks((l) => new Set(l).add(resourceKey({ kind: k, ref })));
      }
      if (fresh.length) void refreshInventory();
      setStep("");
      const freshKeys = new Set(fresh.map(resourceKey));
      const chosen = [
        ...fresh.map((r) => ({ kind: LINKABLE[r.kind]!, ref: r.ref })),
        ...linkable.filter((v) => links.has(resourceKey(v)) && !freshKeys.has(resourceKey(v))).map((v) => ({ kind: LINKABLE[v.kind]!, ref: v.ref, ...(apart && v.kind === "bucket" && { access: writes.has(resourceKey(v)) ? ("write" as const) : ("read" as const) }) })),
      ];
      const picked = source.kind === "git" ? gitBranch.trim() : source.kind === "repo" ? repoBranch.trim() : "";
      const branch = picked ? { branch: picked } : {};
      const common = { project: project.id, ...branch, ...variables, ...registry, ...(chosen.length ? { links: chosen } : {}) };
      // Several folders: a service each, side by side, each watching its own folder.
      if (many && (source.kind === "repo" || source.kind === "git")) {
        // What was typed only: the plan (its port, its framework's migrations and health route)
        // is the first folder's, and another folder's framework may be another.
        const typed = { ...(portN ? { port: portN } : {}), ...(health.trim() ? { health_path: health.trim() } : {}) };
        const own = kind === "web" ? (Object.keys(typed).length ? { run: typed } : {}) : run ? { run } : {};
        const taken = new Set([...ws.inventory.values()].map((v) => v.name));
        const made: Service[] = [];
        for (const [i, r] of pickedRoots.entries()) {
          let n = folderName(r);
          for (let k = 2; taken.has(n); k++) n = `${folderName(r).slice(0, 29).replace(/-+$/, "")}-${k}`;
          taken.add(n);
          setStep(`Making ${n}…`);
          try {
            made.push(await appsApi.create({ ...common, ...own, name: n, source: { ...source, root: r }, build: { watch: [`${r}/**`] }, x: spot.x + i * 300, y: spot.y }));
          } catch (e) {
            // Those made stay (on the canvas once it's read again); a retry takes the rest.
            if (made.length) {
              void refreshInventory();
              setPickedRoots(pickedRoots.slice(i));
              throw new Error(`made ${made.map((m) => m.name).join(", ")}; ${n} wasn't: ${message(e)}`);
            }
            throw e;
          }
        }
        forgetDrafts(draftAt);
        onCreated(made[made.length - 1]!);
        return;
      }
      const s = await appsApi.create({ ...common, ...(run ? { run } : {}), name, source, ...spot });
      forgetDrafts(draftAt);
      onCreated(s);
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
      setStep("");
    }
  };

  const back = () => setView(view === "file" ? "template" : "pick");
  const box = useStepFocus(view);
  const folders = roots?.key === rootsKey ? roots.list : [];
  const inFolders = pickedRoots.length ? pickedRoots : root ? [root] : [];
  const detectedPort = read?.plan?.port;
  const its = repos?.find((r) => r.full_name === repo);
  /** What it's made with once that's read, as its card will have it; until then where it's kept. */
  const logo = appLogo({ source: from === "image" ? { kind: "image", image: image.trim() } : { kind: "upload" } }, read?.plan) ?? ((from === "repo" ? its?.source === "github" : /^https:\/\/github\.com\//i.test(git)) ? "github" : undefined);
  const settings = [
    kind === "web" ? "Web" : kind === "worker" ? "Worker" : "Cron",
    ...(kind === "web" ? [`port ${port || (from === "image" ? "the image's" : (detectedPort ?? 8080))}`, healthPath ? `checks ${healthPath}` : "no health path"] : []),
    ...(kind === "cron" ? [schedule.trim() || "no schedule yet"] : []),
    ...(root.trim() && !many ? [root.trim()] : []),
  ].join(" · ");

  return (
    // Enter in one of the review's fields deploys, as the button does once everything is filled in.
    <div className="contents" onKeyDown={view === "set" ? enterSubmits(ready, () => void create()) : undefined}>
      {/* Escape is Back in a step; from the list it closes the popup. */}
      <div ref={box} tabIndex={-1} className="flex min-h-0 flex-1 flex-col outline-none" onKeyDown={(e) => view !== "pick" && e.key === "Escape" && !e.defaultPrevented && (e.stopPropagation(), back())}>
        {view === "pick" && (
          <SourcePicker
            repos={repos}
            error={reposError}
            inProject={inProject}
            sub={starts ? `It starts linked to ${starts}` : undefined}
            onClose={onClose}
            onRepo={(full) => choose({ from: "repo", repo: full })}
            onGit={(url) => choose({ from: "git", git: url })}
            onImage={(ref) => choose({ from: "image", image: ref })}
            onWay={(way) => (way === "image" ? choose({ from: "image" }) : setView(way))}
            onImported={() => setReload((n) => n + 1)}
          />
        )}
        {view === "starter" && (
          <>
            <MakeHead title="Start from a starter" onBack={back} backLabel="Back to the sources" onClose={onClose} />
            <StarterPane
              onPicked={(full) => {
                setReload((n) => n + 1);
                choose({ from: "repo", repo: full });
              }}
            />
          </>
        )}
        {view === "folder" && (
          <>
            <MakeHead title="A folder from this computer" onBack={back} backLabel="Back to the sources" onClose={onClose} />
            <div className="rise min-h-0 flex-1 overflow-y-auto px-4 pt-1 pb-4 [scrollbar-width:none]">
              <FolderDeploy env="production" make={(name) => appsApi.create({ project: project.id, name, source: { kind: "upload" }, ...spot })} onDeployed={(_, s) => s && (forgetDrafts(draftAt), onCreated(s))} />
              <Label>Or from the app&apos;s directory, in a terminal</Label>
              <CopyField shown={`roll up --project ${shellQuote(project.name)}`} value={`roll up --project ${shellQuote(project.name)}`} />
              <p className="mt-2 text-[12.5px] leading-relaxed text-muted">
                Makes a service named after the directory in {project.name}, uploads the tree and follows the build. Its card shows up here; run it again to deploy what changed.
              </p>
              <Label>No CLI yet? Install it, then sign it in</Label>
              <CopyField shown={install} value={`${install}\nroll login`} />
            </div>
          </>
        )}
        {view === "function" && (
          <>
            <MakeHead title="A function" onBack={back} backLabel="Back to the sources" onClose={onClose} />
            <div className="rise min-h-0 flex-1 overflow-y-auto px-4 pt-1 pb-4 [scrollbar-width:none]">
              <NewFunction project={project.id} spot={spot} onCreated={(s) => (forgetDrafts(draftAt), onCreated(s))} />
              <Label>Or from a terminal</Label>
              <CopyField shown="roll apps function index.ts" value={`roll apps function index.ts --project ${shellQuote(project.name)}`} />
            </div>
          </>
        )}
        {view === "template" && (
          <>
            <MakeHead title="Deploy a template" onBack={back} backLabel="Back to the sources" onClose={onClose} />
            <TemplatePane project={project.id} onFile={() => setView("file")} />
          </>
        )}
        {view === "file" && (
          <>
            <MakeHead title="From a file" onBack={back} backLabel="Back to the templates" onClose={onClose} />
            <div className="rise min-h-0 flex-1 overflow-y-auto px-4 pt-1 pb-4 [scrollbar-width:none]">
              <ImportPane project={project} spot={spot} onDone={onImported} />
            </div>
          </>
        )}
        {view === "set" && (
          <>
            <MakeHead
              mark={<Face kind="repo" logo={logo} size={22} />}
              title={from === "repo" ? repo : from === "git" ? git.replace(/^https:\/\//, "").replace(/\.git$/, "") || "A Git URL" : image.trim() || "Docker image"}
              onBack={back}
              backLabel="Back to the sources"
              onClose={onClose}
            />
            <div className="rise min-h-0 flex-1 overflow-y-auto px-4 pt-1 pb-4 [scrollbar-width:none]">
              {from === "image" && (
                <>
                  <Label>Image</Label>
                  <input value={image} onChange={(e) => setImage(e.target.value)} placeholder="docker.io/library/nginx:1.27" className={field} spellCheck={false} autoFocus={!image} aria-label="Image" />
                  <p className="mt-1.5 text-[12px] leading-relaxed text-subtle">Each deploy pins its digest, so a moving tag never changes what&apos;s running.</p>
                </>
              )}
              {from === "git" && (
                <>
                  <Label>
                    Git URL <span className="font-normal">any host, no app to install</span>
                  </Label>
                  <input value={gitUrl} onChange={(e) => setGitUrl(e.target.value)} placeholder="https://github.com/owner/name" className={`${field} ${gitOk ? "" : "border-danger/60"}`} spellCheck={false} aria-invalid={!gitOk} aria-describedby={gitOk ? undefined : `${errId}-git`} aria-label="Git URL" />
                  {!gitOk && <p id={`${errId}-git`} className="mt-1.5 text-[12px] text-danger">An https:// URL of a repository, without a login in it.</p>}
                </>
              )}
              {code && gitOk && (
                <>
                  <Label>
                    Detected <span className="font-normal">how roll builds and runs it</span>
                  </Label>
                  <Detected state={read ?? {}} />
                  {suggest?.pre_deploy && kind === "web" && !many && (
                    <label className="mt-2 flex items-start gap-2 text-[12.5px] text-muted">
                      <input type="checkbox" checked={migrate} onChange={(e) => setMigrate(e.target.checked)} className="mt-0.5" />
                      <span>
                        Run its migrations before each deploy: <code className="font-mono text-fg">{suggest.pre_deploy}</code>
                      </span>
                    </label>
                  )}
                </>
              )}
              {folders.length > 0 && (
                <>
                  <Label>
                    Folders <span className="font-normal">a monorepo: one, or several for a service each</span>
                  </Label>
                  <div className="flex flex-wrap gap-1.5" aria-label="Folders that build">
                    {folders.map((c) => {
                      const on = inFolders.includes(c.root);
                      return (
                        <button
                          key={c.root}
                          type="button"
                          onClick={() => {
                            const next = on ? inFolders.filter((r) => r !== c.root) : [...inFolders, c.root];
                            setPickedRoots(next);
                            setRoot(next[0] ?? "");
                          }}
                          aria-pressed={on}
                          className={`h-7 rounded-md border px-2 font-mono text-[12.5px] transition-colors ${on ? "border-accent/50 bg-accent/[0.08] text-fg" : "border-line text-muted hover:text-fg"}`}
                          title={`${c.framework ?? c.provider} builds there`}
                        >
                          {c.root}
                        </button>
                      );
                    })}
                  </div>
                  {many && (
                    <p className="mt-1.5 text-[12px] leading-relaxed text-subtle">
                      {pickedRoots.length} services, one per folder: each named after its folder and deployed only by changes in it (Settings → Watch paths adds a shared one).
                    </p>
                  )}
                </>
              )}
              <div className={`mt-4 grid gap-2 ${code && !many ? "grid-cols-2" : "grid-cols-1"}`}>
                {!many && (
                  <div>
                    <Label>Name</Label>
                    <input
                      value={name}
                      onChange={(e) => {
                        setNamed(true);
                        setName(e.target.value.toLowerCase());
                      }}
                      aria-label="Name"
                      aria-invalid={!!name && !SERVICE_NAME.test(name)}
                      aria-describedby={name && !SERVICE_NAME.test(name) ? `${errId}-name` : undefined}
                      className={`${field} ${name && !SERVICE_NAME.test(name) ? "border-danger/60" : ""}`}
                      spellCheck={false}
                    />
                    {name && !SERVICE_NAME.test(name) && <p id={`${errId}-name`} className="mt-1.5 text-[12.5px] text-danger">1–32 characters of a-z, 0-9 and -, not starting or ending with -.</p>}
                  </div>
                )}
                {code && (
                  <div>
                    <Label>
                      Branch <span className="font-normal">for production</span>
                    </Label>
                    {from === "repo" ? (
                      <input value={repoBranch} onChange={(e) => setRepoBranch(e.target.value)} placeholder={its?.default_branch ?? "The default one"} aria-label="Repository branch" className={field} spellCheck={false} />
                    ) : (
                      <input value={gitBranch} onChange={(e) => setGitBranch(e.target.value)} placeholder="The default one" aria-label="Git branch" className={field} spellCheck={false} />
                    )}
                  </div>
                )}
              </div>
              {from === "git" && <p className="mt-1.5 text-[12px] leading-relaxed text-subtle">Each new commit on it deploys (checked every 5 minutes, or at once with its push webhook).</p>}
              {(linkable.length > 0 || makeable.length > 0) && (
                <>
                  <Label>
                    Uses <span className="font-normal">DATABASE_URL… set in the first deploy</span>
                  </Label>
                  <div className="flex flex-wrap gap-1.5">
                    {linkable.map((v) => {
                      const k = resourceKey(v);
                      const on = links.has(k);
                      return (
                        <button
                          key={k}
                          type="button"
                          aria-pressed={on}
                          aria-label={`${v.name}, ${KIND_LABEL[v.kind]}`}
                          title={KIND_LABEL[v.kind]}
                          onClick={() => toggle(setLinks, k)}
                          className={`${chip} ${on ? picked : "border-line-3 text-soft hover:text-fg"}`}
                        >
                          <Face kind={v.kind} logo={v.logo} size={13} />
                          {v.name}
                        </button>
                      );
                    })}
                    {makeable.map((k) => {
                      const on = make.has(k);
                      return (
                        <button
                          key={k}
                          type="button"
                          aria-pressed={on}
                          onClick={() => toggle(setMake, k)}
                          aria-label={`New ${KIND_LABEL[k]}`}
                          className={`${chip} border-dashed ${on ? picked : "border-line-3 text-muted hover:text-fg"}`}
                        >
                          <Face kind={k} size={13} />
                          New {KIND_LABEL[k]}
                        </button>
                      );
                    })}
                  </div>
                  {apart &&
                    linkable
                      .filter((v) => v.kind === "bucket" && links.has(resourceKey(v)))
                      .map((v) => (
                        <InBucket
                          key={v.ref}
                          project={project}
                          bucket={v}
                          writes={writes.has(resourceKey(v))}
                          set={(on) => setWrites((s) => new Set(on ? [...s, resourceKey(v)] : [...s].filter((k) => k !== resourceKey(v))))}
                        />
                      ))}
                  {!touched && uses && uses.length > 0 && (
                    <p className="mt-1.5 text-[12px] leading-relaxed text-subtle">
                      The code uses {uses.map((k) => KIND_LABEL[k]).join(" and ")}, so {uses.length > 1 ? "they're" : "it's"} ticked.
                    </p>
                  )}
                </>
              )}
              {unset.length > 0 && (
                <div className="mt-3 flex items-center gap-2 rounded-lg border border-line-2 px-2.5 py-2 text-[12.5px] text-muted">
                  <span className="min-w-0 flex-1 leading-relaxed">
                    Its example file expects <span className="font-mono text-fg">{unset.slice(0, 8).join(", ")}</span>
                    {unset.length > 8 ? ` and ${unset.length - 8} more` : ""}: without them the first deploy may crash.
                  </span>
                  <button
                    type="button"
                    className="shrink-0 rounded-md px-2 py-1 text-[12.5px] text-accent hover:bg-fg/[0.05]"
                    onClick={() => {
                      setEnv((e) => [e.trimEnd(), ...unset.map((n) => `${n}=`)].filter(Boolean).join("\n"));
                      fold("variables", true);
                    }}
                  >
                    Add them
                  </button>
                </div>
              )}
              <div className="mt-4">
                <Fold title="Settings" summary={settings} open={open.has("settings")} onToggle={() => fold("settings")}>
                  <Label>Type</Label>
                  <div role="radiogroup" aria-label="Type" className="grid grid-cols-3 gap-1 rounded-lg border border-line p-0.5">
                    {(["web", "worker", "cron"] as const).map((k) => (
                      <button
                        key={k}
                        type="button"
                        role="radio"
                        aria-checked={kind === k}
                        onClick={() => setKind(k)}
                        className={`rounded-md px-2 py-1 text-[12.5px] transition-colors duration-150 ${kind === k ? "bg-fg/[0.08] text-fg" : "text-muted hover:text-fg"}`}
                      >
                        {k === "web" ? "Web" : k === "worker" ? "Worker" : "Cron"}
                      </button>
                    ))}
                  </div>
                  <p className="mt-1.5 text-[12px] leading-relaxed text-subtle">
                    {kind === "web" ? "Answers HTTP; sleeps when idle and wakes on the first request." : kind === "worker" ? "Runs all the time, with no public URL." : "Runs on a schedule, to its exit."}
                  </p>
                  {kind === "web" && (
                    <div className="mt-4 grid grid-cols-2 gap-2">
                      <div>
                        <Label>
                          Port <span className="font-normal">{code && detectedPort ? `detected ${detectedPort}` : from === "image" ? "the image's" : "default 8080"}</span>
                        </Label>
                        <input value={port} onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))} placeholder={from === "image" ? "its EXPOSE" : String(detectedPort ?? 8080)} inputMode="numeric" aria-label="Port" className={`${field} ${portOk ? "" : "border-danger/60"}`} />
                      </div>
                      <div>
                        <Label>
                          Health check <span className="font-normal">optional</span>
                        </Label>
                        <input value={health} onChange={(e) => setHealth(e.target.value)} placeholder={suggest?.health_path ?? "/healthz"} spellCheck={false} aria-label="Health check path" className={`${field} ${healthOk ? "" : "border-danger/60"}`} />
                      </div>
                      <p className="col-span-2 -mt-0.5 text-[12px] leading-relaxed text-subtle">With no health path, a deploy is live once its port accepts connections.</p>
                    </div>
                  )}
                  {kind === "cron" && (
                    <>
                      <Label>
                        Schedule <span className="font-normal">five fields, UTC</span>
                      </Label>
                      <input value={schedule} onChange={(e) => setSchedule(e.target.value)} placeholder="0 3 * * *" spellCheck={false} aria-label="Schedule" className={`${field} ${schedule && !scheduleOk ? "border-danger/60" : ""}`} />
                    </>
                  )}
                  {code && (
                    <>
                      <Label>
                        Root directory <span className="font-normal">optional</span>
                      </Label>
                      <input
                        value={root}
                        onChange={(e) => {
                          setRoot(e.target.value);
                          setPickedRoots([]);
                        }}
                        placeholder="apps/web"
                        aria-label="Root directory"
                        className={field}
                        spellCheck={false}
                      />
                    </>
                  )}
                </Fold>
                <Fold
                  title="Variables"
                  summary={parsed.errors.length ? `line ${parsed.errors.join(", ")} isn't KEY=value` : set ? `${set} set` : "none yet; paste a .env"}
                  open={open.has("variables")}
                  onToggle={() => fold("variables")}
                >
                  <textarea
                    value={env}
                    onChange={(e) => setEnv(e.target.value)}
                    placeholder={"DATABASE_URL=postgres://…\nNODE_ENV=production"}
                    rows={4}
                    spellCheck={false}
                    aria-label="Variables"
                    aria-invalid={parsed.errors.length > 0}
                    aria-describedby={parsed.errors.length > 0 ? "new-service-vars-error" : undefined}
                    className={`${field} h-auto resize-y py-1.5 ${parsed.errors.length ? "border-danger/60" : ""}`}
                  />
                  <p className="mt-1.5 text-[12px] leading-relaxed text-subtle">KEY=value lines, a .env pasted as is. They&apos;re in the first deploy.</p>
                  {parsed.errors.length > 0 && <p id="new-service-vars-error" className="mt-1 text-[12px] text-danger">Line {parsed.errors.join(", ")} isn&apos;t KEY=value, or opens a quote that never closes.</p>}
                </Fold>
                {from !== "repo" && (
                  <Fold
                    title={from === "git" ? "Private repository" : "Private registry"}
                    summary={regUser.trim() && regPassword ? `logs in as ${regUser.trim()}` : "no login: it's public"}
                    open={open.has("login")}
                    onToggle={() => fold("login")}
                  >
                    <div className="flex gap-2">
                      <input value={regUser} onChange={(e) => setRegUser(e.target.value)} placeholder="username" aria-label={from === "git" ? "Git username" : "Registry username"} className={field} spellCheck={false} autoComplete="off" />
                      <input
                        value={regPassword}
                        onChange={(e) => {
                          setRegPassword(e.target.value);
                          setLoginRev((r) => r + 1);
                        }}
                        placeholder={from === "git" ? "token or app password" : "password or token"}
                        aria-label={from === "git" ? "Git token" : "Registry password"}
                        type="password"
                        className={field}
                        autoComplete="new-password"
                      />
                    </div>
                    <p className="mt-1.5 text-[12px] leading-relaxed text-subtle">
                      {from === "git" ? "A deploy token, app password or access token: sealed, sent only to this repository's host, never shown again." : "Sealed, sent only to the image's own registry, never shown again."}
                    </p>
                  </Fold>
                )}
              </div>
              {error && <p className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[12.5px] text-danger">{error}</p>}
            </div>
          </>
        )}
      </div>
      {view === "set" && (
        <div className="flex shrink-0 items-center gap-3 border-t border-line py-2.5 pr-3 pl-4">
          <span className="mr-auto min-w-0 text-[12px] leading-snug text-muted">
            {cost ? (
              <span title={cost.more ?? quote.note}>{cost.parts.join(", ")}</span>
            ) : (
              "Deploys to production"
            )}
          </span>
          <MakeButton busy={busy} disabled={!ready} onClick={() => void create()}>
            {busy ? step || "Deploying…" : "Deploy"}
          </MakeButton>
        </div>
      )}
    </div>
  );
}

/** Something with a default, folded under one line that says what the default is. Its height animates. */
function Fold({ title, summary, open, onToggle, children }: { title: string; summary: string; open: boolean; onToggle: () => void; children: ReactNode }) {
  return (
    <div className="mt-1.5 rounded-lg border border-line-2 bg-raised inset-shadow-highlight first:mt-0">
      <button type="button" onClick={onToggle} aria-expanded={open} className="flex w-full items-center gap-1.5 px-2.5 py-2 text-left text-[12px] text-fg">
        <ChevronRight className={`size-3.5 shrink-0 text-muted transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
        <span className="shrink-0 font-medium">{title}</span>
        <span title={summary} className="ml-auto min-w-0 truncate pl-3 text-[12px] text-subtle">{summary}</span>
      </button>
      <div className={`grid transition-[grid-template-rows] duration-200 ease-out-soft motion-reduce:transition-none ${open ? "grid-rows-[1fr]" : "grid-rows-[0fr]"}`}>
        <div className="overflow-hidden" inert={!open}>
          <div className="border-t border-line p-2.5">{children}</div>
        </div>
      </div>
    </div>
  );
}

/**
 * What rolld read from the tree, in one line (what it is, how it starts, its port), with the whole
 * plan and the Dockerfile a click away: nothing about the build is hidden, and nothing is asked.
 */
function Detected({ state }: { state: { plan?: Plan; error?: string } }) {
  const [open, setOpen] = useState(false);
  const { plan, error } = state;
  if (error)
    return (
      <div className="rounded-lg border border-line-2 bg-raised px-2.5 py-2 inset-shadow-highlight">
        <div className="text-[12px] font-medium">roll couldn&apos;t read how it builds</div>
        <div className="mt-0.5 text-[12.5px] leading-relaxed text-muted">{error}</div>
      </div>
    );
  if (!plan)
    return (
      <div className="rounded-lg border border-line-2 bg-raised px-2.5 py-2.5 inset-shadow-highlight" role="status">
        <span className="shimmer text-[12.5px] text-subtle">Reading the tree…</span>
      </div>
    );
  const runtime = stackOf({ provider: plan.provider, framework: null }) + (plan.language_version ? ` ${plan.language_version}` : "");
  return (
    <div className="rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
      <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} aria-label="Build plan" className="flex w-full items-center gap-2.5 px-2.5 py-2 text-left">
        <Face kind="service" logo={appLogo({ source: { kind: "upload" } }, plan)} size={22} />
        <span className="min-w-0 flex-1 leading-tight">
          <span className="block truncate text-[12.5px] font-medium">{plan.framework ? `${stackOf(plan)} · ${runtime}` : runtime}</span>
          <span className="block truncate font-mono text-[12px] text-subtle">{plan.start ?? "the image's command"}</span>
        </span>
        <span className="shrink-0 font-mono text-[12px] text-muted">port {plan.port}</span>
        <ChevronRight className={`size-3.5 shrink-0 text-muted transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
      </button>
      <div className={`grid transition-[grid-template-rows] duration-200 ease-out-soft motion-reduce:transition-none ${open ? "grid-rows-[1fr]" : "grid-rows-[0fr]"}`}>
        <div className="overflow-hidden" inert={!open}>
          <div className="border-t border-line p-2.5">
            <PlanBody plan={plan} />
          </div>
        </div>
      </div>
    </div>
  );
}

