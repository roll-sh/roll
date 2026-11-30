import { ChevronRight, FileText, GitBranch, Image, LoaderCircle, Plus, Terminal } from "lucide-react";
import { useEffect, useMemo, useState, type KeyboardEvent } from "react";
import { appsApi, parseEnv, SERVICE_NAME, type Plan, type Quote, type RootCandidate, type Service, type ServiceType, type Source } from "@/lib/apps-api";
import { ApiError, codeApi, type GithubInstallation, type Owner, type Repo } from "@/lib/code-api";
import { STARTERS, starterFiles } from "@/lib/starters";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { freeSpot, KIND_LABEL, resourceKey, suggestName, type ResourceView } from "@/lib/workspace-resources";
import { PlaceError, refreshInventory, useWorkspace, workspace } from "@/lib/workspace-store";
import { ImportPane } from "./import";
import { LINKABLE } from "./variables";
import { CopyField, Head, Label, Rows } from "../workspace/inspector";
import { KindTile } from "../workspace/kind";
import { FolderDeploy } from "./folder-deploy";
import { TemplateList } from "./deploy-repo";
import { useInstallLine } from "@/lib/install-line";
import { Connecting } from "../ui";

type From = "repo" | "image" | "upload" | "file";

/** Databases New service can make with the service (a template without a template). */
type Store = "postgres" | "redis";
const STORES: Store[] = ["postgres", "redis"];

const FROM: { value: From; label: string; Icon: typeof GitBranch }[] = [
  { value: "repo", label: "Repository", Icon: GitBranch },
  { value: "image", label: "Image", Icon: Image },
  { value: "upload", label: "roll up", Icon: Terminal },
  { value: "file", label: "File", Icon: FileText },
];

const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60";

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

/**
 * New service, in the canvas's sheet: a roll code repo (with the build plan rolld detects shown
 * before anything is made, so the build is never magic), a public image, or `roll up` from a
 * machine. A repo or an image deploys to production as soon as the service is made.
 */
export function NewServiceSheet({
  project,
  spot,
  onClose,
  onCreated,
  onImported,
}: {
  project: WorkspaceProject;
  spot: { x: number; y: number };
  onClose: () => void;
  onCreated: (s: Service) => void;
  /** A file's services made (already on the canvas). */
  onImported: (made: Service[]) => void;
}) {
  const [from, setFrom] = useState<From>("repo");
  const install = useInstallLine();
  const [repos, setRepos] = useState<Repo[] | null>(null);
  const [reposError, setReposError] = useState<string | null>(null);
  const [repo, setRepo] = useState("");
  // Any public Git URL instead (GitHub, GitLab…): no app to install, no mirror.
  const [gitUrl, setGitUrl] = useState("");
  const [gitBranch, setGitBranch] = useState("");
  // A roll code repo's branch to follow (Vercel's, Render's import): its default when empty.
  const [repoBranch, setRepoBranch] = useState("");
  const [migrate, setMigrate] = useState(true);
  const [root, setRoot] = useState("");
  // A monorepo's folders picked at once (Railway's monorepo import): one service each.
  const [pickedRoots, setPickedRoots] = useState<string[]>([]);
  const [image, setImage] = useState("");
  const [regUser, setRegUser] = useState("");
  const [regPassword, setRegPassword] = useState("");
  // Bumped at each edit of the token, so a new one asks for the plan again (never the token itself in a key).
  const [loginRev, setLoginRev] = useState(0);
  const [name, setName] = useState("");
  const [named, setNamed] = useState(false);
  const [port, setPort] = useState("");
  const [health, setHealth] = useState("");
  const [kind, setKind] = useState<ServiceType>("web");
  // What it costs at most with roll's defaults, said before it's made.
  const [quote, setQuote] = useState<Quote | null>(null);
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
  const [schedule, setSchedule] = useState("");
  const [env, setEnv] = useState("");
  // The project's databases and storage, linked before the first deploy (their variables are in it).
  const ws = useWorkspace();
  const linkable = useMemo(
    () => project.resources.filter((r) => LINKABLE[r.kind]).map((r) => ws.inventory.get(resourceKey(r))).filter((v): v is ResourceView => !!v && v.state !== "missing"),
    [project.resources, ws.inventory],
  );
  const [links, setLinks] = useState<Set<string>>(new Set());
  // New databases, made just before the service; those already made (a retry links them).
  const [make, setMake] = useState<Set<Store>>(new Set());
  const [made, setMade] = useState<{ kind: Store; ref: string }[]>([]);
  const [touched, setTouched] = useState(false);
  const makeable = STORES.filter((k) => ws.kinds.has(k));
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
        const sorted = [...l].sort((a, b) => Number(inProject.has(b.full_name)) - Number(inProject.has(a.full_name)) || a.full_name.localeCompare(b.full_name));
        setRepos(sorted);
        setRepo((r) => r || sorted[0]?.full_name || "");
      },
      (e) => setReposError(message(e)),
    );
  }, [inProject, reload]);

  // The name follows the source until it's typed.
  useEffect(() => {
    if (named) return;
    const base = from === "repo" ? nameFrom(gitUrl.trim() ? gitUrl.trim().replace(/\.git$/, "") : repo) : from === "image" ? nameFrom(image) : "";
    setName(base);
  }, [from, repo, gitUrl, image, named]);

  // rolld's plan for the repo (or the Git URL, at its branch) and root, looked up when they settle.
  const git = gitUrl.trim();
  // A private repository's login, for the plan and the roots as for the service.
  const gitLogin = git && regUser.trim() && regPassword ? { git_login: { username: regUser.trim(), password: regPassword } } : {};
  const loginKey = "git_login" in gitLogin ? `${regUser.trim()}:${loginRev}` : "";
  const planKey = `${git || repo}\n${gitBranch.trim()}\n${root.trim()}\n${loginKey}`;
  useEffect(() => {
    if (from !== "repo" || (!git && !repo) || (git && !/^https:\/\/[^/@\s]+\/\S+$/.test(git))) return;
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
  }, [from, repo, git, gitBranch, root, planKey]);
  const rootsKey = `${git || repo}\n${gitBranch.trim()}\n${loginKey}`;
  useEffect(() => {
    if (from !== "repo" || (!git && !repo) || (git && !/^https:\/\/[^/@\s]+\/\S+$/.test(git)) || roots?.key === rootsKey) return;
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
  }, [from, repo, git, gitBranch, rootsKey, roots?.key]);

  // What the code uses, ticked until the user picks: the project's one database of that kind,
  // else a new one (with two or more, they choose).
  const uses = from === "repo" && plan?.key === planKey ? plan.plan?.uses : undefined;
  useEffect(() => {
    if (touched || !uses) return;
    const link = new Set<string>();
    const fresh = new Set<Store>();
    for (const k of uses) {
      const have = linkable.filter((v) => v.kind === k);
      if (have.length === 1) link.add(resourceKey(have[0]!));
      else if (have.length === 0 && ws.kinds.has(k)) fresh.add(k);
    }
    setLinks(link);
    setMake(fresh);
  }, [uses, touched, linkable, ws.kinds]);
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
    from === "repo"
      ? gitUrl.trim()
        ? { kind: "git", url: gitUrl.trim(), ...rootPart }
        : repo
          ? { kind: "repo", repo, ...rootPart }
          : null
      : from === "image"
        ? image.trim()
          ? { kind: "image", image: image.trim() }
          : null
        : null;
  const gitOk = !gitUrl.trim() || /^https:\/\/[^/@\s]+\/\S+$/.test(gitUrl.trim());
  const portN = port.trim() ? Number(port) : undefined;
  const portOk = portN === undefined || (Number.isInteger(portN) && portN > 0 && portN < 65536);
  const parsed = useMemo(() => parseEnv(env), [env]);
  // What its `.env.example` names that isn't set yet (a database it links sets its own URL).
  const expects = from === "repo" && plan?.key === planKey ? (plan.plan?.variables ?? []) : [];
  // By what's linked or made: a Redis link sets no DATABASE_URL.
  const linkedKinds = new Set<string>([...make, ...[...links].map((k) => k.split(":")[0]!)]);
  const linkedUrls = new Set([...(linkedKinds.has("postgres") ? ["DATABASE_URL", "PGHOST", "PGPORT", "PGUSER", "PGPASSWORD", "PGDATABASE"] : []), ...(linkedKinds.has("redis") ? ["REDIS_URL"] : [])]);
  const unset = expects.filter((n) => !(n in parsed.vars) && !linkedUrls.has(n));
  // Five fields, or a macro the server reads (`@daily`, `@hourly`…).
  const scheduleOk = kind !== "cron" || schedule.trim().split(/\s+/).length === 5 || /^@(yearly|annually|monthly|weekly|daily|midnight|hourly)$/.test(schedule.trim());
  const healthOk = !health.trim() || health.trim().startsWith("/");
  // What the framework suggests (`fly launch`'s release command): its migrations before each
  // deploy, offered ticked; its health route, as the health check's default.
  const suggest = from === "repo" && plan?.key === planKey ? plan.plan?.suggest : undefined;
  const healthPath = health.trim() || suggest?.health_path || "";
  const ready = !!source && gitOk && SERVICE_NAME.test(name) && portOk && healthOk && scheduleOk && parsed.errors.length === 0 && !busy;

  const create = async () => {
    if (!source) return;
    setBusy(true);
    setError(null);
    try {
      const variables = Object.keys(parsed.vars).length ? { variables: parsed.vars } : {};
      const web = { ...(portN ? { port: portN } : {}), ...(healthPath ? { health_path: healthPath } : {}), ...(suggest?.pre_deploy && migrate ? { pre_deploy: suggest.pre_deploy } : {}) };
      const run = kind === "web" ? (Object.keys(web).length ? web : undefined) : kind === "cron" ? { type: kind, schedule: schedule.trim() } : { type: kind };
      const login = regUser.trim() && regPassword ? { username: regUser.trim(), password: regPassword } : null;
      const registry = from === "image" && login ? { registry: login } : from === "repo" && gitUrl.trim() && login ? { git_login: login } : {};
      // The new databases first, each placed beside the service, so their variables are in the
      // first deploy. One made before a failure stays in the project, and a retry links it.
      const fresh = [...made];
      const taken: { x: number; y: number }[] = [...project.resources, spot];
      for (const k of make) {
        setStep(`Making the ${KIND_LABEL[k]} database…`);
        const names = new Set([...ws.inventory.values()].map((v) => v.name));
        const at = freeSpot(taken);
        taken.push(at);
        // Made but not placed: it exists, so it's linked (and a retry doesn't make another).
        const ref = await workspace.make(project.id, k, suggestName(k, project.name, names), at).catch((e: unknown) => {
          if (e instanceof PlaceError) return e.ref;
          throw e;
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
        ...linkable.filter((v) => links.has(resourceKey(v)) && !freshKeys.has(resourceKey(v))).map((v) => ({ kind: LINKABLE[v.kind]!, ref: v.ref })),
      ];
      const picked = source.kind === "git" ? gitBranch.trim() : source.kind === "repo" ? repoBranch.trim() : "";
      const branch = picked ? { branch: picked } : {};
      const common = { project: project.id, ...branch, ...variables, ...registry, ...(chosen.length ? { links: chosen } : {}) };
      // Several folders: a service each, side by side, each watching its own folder.
      if (pickedRoots.length > 1 && (source.kind === "repo" || source.kind === "git")) {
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
        onCreated(made[made.length - 1]!);
        return;
      }
      const s = await appsApi.create({ ...common, ...(run ? { run } : {}), name, source, ...spot });
      onCreated(s);
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
      setStep("");
    }
  };

  // Enter in one of its fields deploys, as the button does once everything is filled in. A field
  // that handles Enter itself (a picker) keeps it.
  const enter = (e: KeyboardEvent<HTMLDivElement>) => {
    const t = e.target as HTMLElement;
    if (e.key !== "Enter" || e.defaultPrevented || e.nativeEvent.isComposing || !(t instanceof HTMLInputElement) || t.type === "checkbox" || t.type === "radio") return;
    if (from === "upload" || from === "file" || !ready) return;
    e.preventDefault();
    void create();
  };

  return (
    <div className="contents" onKeyDown={enter}>
      <Head tile={<KindTile kind="service" size={30} />} title="New service" sub="Your code, scales to zero" onClose={onClose} />
      <div className="flex gap-1 border-b border-line px-3 pb-2" role="radiogroup" aria-label="Source">
        {FROM.map(({ value, label, Icon }) => (
          <button
            key={value}
            role="radio"
            aria-checked={from === value}
            onClick={() => setFrom(value)}
            className={`flex h-7 flex-1 items-center justify-center gap-1.5 rounded-md text-[12px] transition-colors ${
              from === value ? "bg-fg/[0.07] text-fg" : "text-muted hover:bg-fg/[0.04] hover:text-fg"
            }`}
          >
            <Icon className="size-3.5" />
            {label}
          </button>
        ))}
      </div>
      <div key={from} className="rise flex-1 overflow-y-auto p-3 [scrollbar-width:none]">
        {from === "repo" && (
          <>
            <Label>Repository</Label>
            {reposError ? (
              <p className="text-[11.5px] text-danger">roll code didn't answer: {reposError}</p>
            ) : repos === null ? (
              <div className="text-[11.5px] text-subtle"><Connecting shape="lines" rows={2} label="Loading repositories…" /></div>
            ) : repos.length === 0 ? (
              <p className="text-[11.5px] leading-relaxed text-muted">There are no repositories in roll code yet: push one, or bring one from GitHub below.</p>
            ) : (
              <select value={repo} onChange={(e) => setRepo(e.target.value)} className={field}>
                {repos.map((r) => (
                  <option key={r.id} value={r.full_name}>
                    {r.full_name}
                    {inProject.has(r.full_name) ? " · in this project" : ""}
                  </option>
                ))}
              </select>
            )}
            {repo && !gitUrl.trim() && (
              <>
                <Label>
                  Branch <span className="font-normal">optional; production follows it</span>
                </Label>
                <input value={repoBranch} onChange={(e) => setRepoBranch(e.target.value)} placeholder="its default branch" aria-label="Repository branch" className={field} spellCheck={false} />
              </>
            )}
            <FromGithub
              onPicked={(full) => {
                setReload((n) => n + 1);
                setRepo(full);
              }}
            />
            <FromStarter
              onPicked={(full) => {
                setReload((n) => n + 1);
                setRepo(full);
              }}
            />
            <Label>
              Or a Git URL <span className="font-normal">no app to install</span>
            </Label>
            <input value={gitUrl} onChange={(e) => setGitUrl(e.target.value)} placeholder="https://github.com/owner/name" className={field} spellCheck={false} aria-invalid={!gitOk} />
            {gitUrl.trim() && (
              <>
                {!gitOk && <p className="mt-1.5 text-[11px] text-danger">An https:// URL of a repository, without a login in it.</p>}
                <Label>
                  Branch <span className="font-normal">optional</span>
                </Label>
                <input value={gitBranch} onChange={(e) => setGitBranch(e.target.value)} placeholder="its default branch" className={field} spellCheck={false} />
                <p className="mt-1.5 text-[11px] leading-relaxed text-subtle">Each new commit on it deploys (checked every 5 minutes, or at once with its push webhook).</p>
                <Label>
                  Private repository login <span className="font-normal">optional</span>
                </Label>
                <div className="flex gap-2">
                  <input value={regUser} onChange={(e) => setRegUser(e.target.value)} placeholder="username" aria-label="Git username" className={field} spellCheck={false} autoComplete="off" />
                  <input
                    value={regPassword}
                    onChange={(e) => {
                      setRegPassword(e.target.value);
                      setLoginRev((r) => r + 1);
                    }}
                    placeholder="token or app password"
                    aria-label="Git token"
                    type="password"
                    className={field}
                    autoComplete="new-password"
                  />
                </div>
                <p className="mt-1.5 text-[11px] leading-relaxed text-subtle">A deploy token, app password or access token: sealed, sent only to this repository's host, never shown again.</p>
              </>
            )}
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
              className={field}
              spellCheck={false}
            />
            {roots?.key === rootsKey && roots.list.length > 0 && (
              <div className="mt-1.5 flex flex-wrap gap-1" aria-label="Folders that build">
                {roots.list.map((c) => (
                  <button
                    key={c.root}
                    type="button"
                    onClick={() => {
                      const was = pickedRoots.length ? pickedRoots : root ? [root] : [];
                      const next = was.includes(c.root) ? was.filter((r) => r !== c.root) : [...was, c.root];
                      setPickedRoots(next);
                      setRoot(next[0] ?? "");
                    }}
                    aria-pressed={(pickedRoots.length ? pickedRoots : [root]).includes(c.root)}
                    className={`h-6 rounded-md border px-1.5 font-mono text-[11px] transition-colors ${(pickedRoots.length ? pickedRoots : [root]).includes(c.root) ? "border-accent/60 text-fg" : "border-line-2 text-muted hover:text-fg"}`}
                    title={`${c.framework ?? c.provider} builds there`}
                  >
                    {c.root}
                  </button>
                ))}
              </div>
            )}
            {pickedRoots.length > 1 && (
              <p className="mt-1.5 text-[11px] leading-relaxed text-subtle">
                {pickedRoots.length} services, one per folder: each named after its folder and deployed only by changes in it (Settings → Watch paths adds a shared one).
              </p>
            )}
          </>
        )}
        {from === "image" && (
          <>
            <Label>Image</Label>
            <input value={image} onChange={(e) => setImage(e.target.value)} placeholder="docker.io/library/nginx:1.27" className={field} spellCheck={false} autoFocus />
            <p className="mt-1.5 text-[11px] leading-relaxed text-subtle">Each deploy pins its digest, so a moving tag never changes what's running.</p>
            <Label>Private registry login (optional)</Label>
            <div className="flex gap-2">
              <input value={regUser} onChange={(e) => setRegUser(e.target.value)} placeholder="username" className={field} spellCheck={false} autoComplete="off" />
              <input value={regPassword} onChange={(e) => setRegPassword(e.target.value)} placeholder="password or token" type="password" className={field} autoComplete="new-password" />
            </div>
            <p className="mt-1.5 text-[11px] leading-relaxed text-subtle">Sealed, sent only to the image's own registry, never shown again.</p>
          </>
        )}
        {from === "file" ? (
          <>
            <Label>A template</Label>
            <TemplateList project={project.id} className="grid grid-cols-2 gap-1.5" />
            <ImportPane project={project} spot={spot} onDone={onImported} />
          </>
        ) : from === "upload" ? (
          <>
            <Label>A folder, from here</Label>
            <FolderDeploy
              env="production"
              make={(name) => appsApi.create({ project: project.id, name, source: { kind: "upload" }, ...spot })}
              onDeployed={(_, s) => s && onCreated(s)}
            />
            <Label>From the app's directory</Label>
            <CopyField shown={`roll up --project ${shellQuote(project.name)}`} value={`roll up --project ${shellQuote(project.name)}`} />
            <p className="mt-2 text-[11.5px] text-subtle">No CLI yet? Install it, then sign it in:</p>
            <CopyField shown={install} value={`${install}\nroll login`} />
            <p className="mt-2 text-[11.5px] leading-relaxed text-muted">
              Makes a service named after the directory in {project.name}, uploads the tree and follows the build. Its card shows up here; run it again to deploy what changed.
            </p>
          </>
        ) : (
          <>
            <Label>Name</Label>
            <input
              value={name}
              onChange={(e) => {
                setNamed(true);
                setName(e.target.value.toLowerCase());
              }}
              className={`${field} ${name && !SERVICE_NAME.test(name) ? "border-danger/60" : ""}`}
              spellCheck={false}
            />
            <Label>Type</Label>
            <div role="radiogroup" aria-label="Type" className="grid grid-cols-3 gap-1 rounded-lg border border-line p-0.5">
              {(["web", "worker", "cron"] as const).map((k) => (
                <button
                  key={k}
                  type="button"
                  role="radio"
                  aria-checked={kind === k}
                  onClick={() => setKind(k)}
                  className={`rounded-md px-2 py-1 text-[11.5px] transition-colors duration-150 ${kind === k ? "bg-white/[0.08] text-fg" : "text-muted hover:text-fg"}`}
                >
                  {k === "web" ? "Web" : k === "worker" ? "Worker" : "Cron"}
                </button>
              ))}
            </div>
            <p className="mt-1.5 text-[11px] leading-relaxed text-subtle">
              {kind === "web" ? "Answers HTTP; sleeps when idle and wakes on the first request." : kind === "worker" ? "Runs all the time, with no public URL." : "Runs on a schedule, to its exit."}
            </p>
            {kind === "web" && (
              <>
                <Label>
                  Port <span className="font-normal">{from === "repo" && plan?.plan ? `detected ${plan.plan.port}` : from === "image" ? "default: the one the image exposes" : "default 8080"}</span>
                </Label>
                <input value={port} onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))} placeholder={from === "image" ? "its EXPOSE" : String(plan?.plan?.port ?? 8080)} inputMode="numeric" className={field} />
                <Label>
                  Health check path <span className="font-normal">optional; none: the port accepting</span>
                </Label>
                <input value={health} onChange={(e) => setHealth(e.target.value)} placeholder={suggest?.health_path ?? "/healthz"} spellCheck={false} className={`${field} font-mono ${health && !health.startsWith("/") ? "border-danger/60" : ""}`} />
                {suggest?.pre_deploy && (
                  <label className="mt-2 flex items-start gap-2 text-[11.5px] text-muted">
                    <input type="checkbox" checked={migrate} onChange={(e) => setMigrate(e.target.checked)} className="mt-0.5" />
                    <span>
                      Run its migrations before each deploy: <code className="font-mono text-fg">{suggest.pre_deploy}</code>
                    </span>
                  </label>
                )}
              </>
            )}
            {kind === "cron" && (
              <>
                <Label>
                  Schedule <span className="font-normal">five fields, UTC</span>
                </Label>
                <input value={schedule} onChange={(e) => setSchedule(e.target.value)} placeholder="0 3 * * *" spellCheck={false} className={`${field} font-mono ${schedule && !scheduleOk ? "border-danger/60" : ""}`} />
              </>
            )}
            {(linkable.length > 0 || makeable.length > 0) && (
              <>
                <Label>
                  Databases <span className="font-normal">their connection variables (DATABASE_URL…) are in the first deploy</span>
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
                        onClick={() => toggle(setLinks, k)}
                        className={`h-7 rounded-md border px-2 text-[12px] transition-colors ${on ? "border-accent/50 bg-accent/[0.08] text-fg" : "border-line text-muted hover:text-fg"}`}
                      >
                        {v.name} <span className="text-subtle">{v.kind}</span>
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
                        className={`flex h-7 items-center gap-1 rounded-md border border-dashed px-2 text-[12px] transition-colors ${on ? "border-accent/50 bg-accent/[0.08] text-fg" : "border-line-2 text-muted hover:text-fg"}`}
                      >
                        <Plus className="size-3" strokeWidth={1.5} />
                        New {KIND_LABEL[k]}
                      </button>
                    );
                  })}
                </div>
                {!touched && uses && uses.length > 0 && (
                  <p className="mt-1.5 text-[11px] leading-relaxed text-subtle">
                    The code uses {uses.map((k) => KIND_LABEL[k]).join(" and ")}, so {uses.length > 1 ? "they're" : "it's"} ticked.
                  </p>
                )}
              </>
            )}
            <Label>
              Variables <span className="font-normal">optional: KEY=value lines, a .env pasted as is</span>
            </Label>
            <textarea
              value={env}
              onChange={(e) => setEnv(e.target.value)}
              placeholder={"DATABASE_URL=postgres://…\nNODE_ENV=production"}
              rows={3}
              spellCheck={false}
              aria-invalid={parsed.errors.length > 0}
              className={`${field} h-auto resize-y py-1.5 font-mono ${parsed.errors.length ? "border-danger/60" : ""}`}
            />
            {parsed.errors.length > 0 && <p className="mt-1 text-[11px] text-danger">Line {parsed.errors.join(", ")} isn't KEY=value, or opens a quote that never closes.</p>}
            {unset.length > 0 && (
              <div className="mt-2 flex flex-wrap items-center gap-2 text-[11.5px] text-muted">
                <span className="min-w-0 flex-1">
                  Its example file expects <span className="font-mono text-fg">{unset.slice(0, 8).join(", ")}</span>
                  {unset.length > 8 ? ` and ${unset.length - 8} more` : ""}: set them now, or the first deploy may crash without them.
                </span>
                <button type="button" className="rounded-md px-2 py-1 text-[11.5px] text-accent hover:bg-white/[0.05]" onClick={() => setEnv((e) => [e.trimEnd(), ...unset.map((n) => `${n}=`)].filter(Boolean).join("\n"))}>
                  Add them
                </button>
              </div>
            )}
            {from === "repo" && <PlanView state={!repo ? null : plan?.key === planKey ? plan : {}} />}
          </>
        )}
        {error && <p className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{error}</p>}
      </div>
      <div className="flex items-center gap-2 border-t border-line px-3 py-2">
        <span className="mr-auto text-[11px] text-subtle">
          {from === "upload" ? "Nothing is made until you run it." : from === "file" ? "A project's roll.toml, or a Compose file." : "Deploys to production when it's made."}
          {quote && from !== "file" && (
            <span className="font-mono" title={quote.note}>
              {" "}
              {quote.scales_to_zero ? "Free while asleep" : `$${quote.idle_hour.toFixed(3)}/h idle`}, at most ${quote.month.most.toFixed(2)}/mo.
            </span>
          )}
        </span>
        <button onClick={onClose} className="rounded-md px-2 py-1 text-[11.5px] text-muted hover:bg-white/[0.05] hover:text-fg">
          {from === "upload" ? "Done" : "Cancel"}
        </button>
        {from !== "upload" && from !== "file" && (
          <button
            onClick={create}
            disabled={!ready}
            className="flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50"
          >
            {busy && <LoaderCircle className="size-3 animate-spin motion-reduce:animate-none" />}
            {busy ? step || "Deploying…" : "Deploy"}
          </button>
        )}
      </div>
    </div>
  );
}

/** The plan rolld detected: what builds the image, so nothing about the build is hidden. */
function PlanView({ state }: { state: { plan?: Plan; error?: string } | null }) {
  if (!state)
    return (
      <>
        <Label>Build plan</Label>
        <p className="text-[11.5px] text-subtle">Pick a repository to see how it builds.</p>
      </>
    );
  if (state.error)
    return (
      <>
        <Label>Build plan</Label>
        <p className="text-[11.5px] leading-relaxed text-danger">{state.error}</p>
      </>
    );
  if (!state.plan)
    return (
      <>
        <Label>Build plan</Label>
        <div className="text-[11.5px] text-subtle"><Connecting shape="lines" rows={2} label="Reading the tree…" /></div>
      </>
    );
  return <PlanDetails plan={state.plan} />;
}

export function PlanDetails({ plan }: { plan: Plan }) {
  const rows: [string, string][] = [
    ["provider", plan.provider + (plan.language_version ? ` ${plan.language_version}` : "")],
    ["framework", plan.framework ?? "—"],
    ...(plan.install ? ([["install", plan.install]] as [string, string][]) : []),
    ...(plan.build ? ([["build", plan.build]] as [string, string][]) : []),
    ["start", plan.start ?? "the image's command"],
    ["port", String(plan.port)],
  ];
  return (
    <>
      <Label>Build plan</Label>
      <Rows rows={rows} />
      {plan.notes.length > 0 && (
        <ul className="mt-2 space-y-0.5 text-[11px] text-subtle">
          {plan.notes.map((n) => (
            <li key={n}>· {n}</li>
          ))}
        </ul>
      )}
      <Dockerfile text={plan.dockerfile} generated={plan.provider !== "dockerfile"} />
    </>
  );
}

/** The Dockerfile behind a build, in a disclosure that animates its height. */
export function Dockerfile({ text, generated }: { text: string; generated: boolean }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="mt-2 rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
      <button onClick={() => setOpen((o) => !o)} aria-expanded={open} className="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-left text-[11.5px] text-muted hover:text-fg">
        <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} />
        Dockerfile
        <span className="ml-auto font-mono text-[10.5px] text-subtle">{generated ? "generated" : "the repo's own"}</span>
      </button>
      <div className={`grid transition-[grid-template-rows] duration-200 ease-out-soft motion-reduce:transition-none ${open ? "grid-rows-[1fr]" : "grid-rows-[0fr]"}`}>
        <div className="overflow-hidden">
          <pre className="max-h-72 overflow-auto border-t border-line px-2.5 py-2 font-mono text-[10.5px] leading-relaxed whitespace-pre text-soft">{text}</pre>
        </div>
      </div>
    </div>
  );
}

/**
 * A new roll code repo from a code starter (Vercel's Clone): made private, with the starter's
 * files as its first commit, then picked like any repo, so the service follows its default branch
 * and the first deploy is that commit. Pressed again after a failure, the private native repo it
 * made, with no commits yet, gets them; any other repo of that name is refused.
 */
function FromStarter({ onPicked }: { onPicked: (fullName: string) => void }) {
  const [owners, setOwners] = useState<Owner[]>([]);
  const [owner, setOwner] = useState("");
  const [id, setId] = useState(STARTERS[0].id);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    codeApi
      .owners()
      .then((o) => {
        if (!alive) return;
        setOwners(o);
        setOwner(o[0]?.name ?? "");
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);
  // Without an owner of its own the caller can't make a repo: nothing to offer.
  if (!owners.length) return null;
  const starter = STARTERS.find((s) => s.id === id) ?? STARTERS[0];
  const repoName = (name.trim() || `my-${starter.id}`).toLowerCase();

  const go = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      let made: Repo;
      try {
        made = await codeApi.createRepo({ owner, name: repoName, visibility: "private", source: "native", description: `Started from roll's ${starter.name} starter` });
      } catch (e) {
        const had = e instanceof ApiError && e.status === 409 ? await codeApi.repo(`${owner}/${repoName}`).catch(() => null) : null;
        // Only what a press before made: native, private, not importing, still empty.
        if (!had || had.head || had.source !== "native" || had.import || had.visibility !== "private") throw e;
        made = had;
      }
      const landed = await codeApi.land(made.full_name, { base: null, message: `Start ${repoName} from roll's ${starter.name} starter`, files: starterFiles(starter, repoName) });
      if (landed.status !== "landed") setNote(`Its first commit is ${landed.status}: the service deploys once it lands on ${made.default_branch}.`);
      onPicked(made.full_name);
      setName("");
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <Label>
        Or start from code <span className="font-normal">a new repo with a starter in it</span>
      </Label>
      <div className="flex gap-1.5">
        <select value={id} onChange={(e) => setId(e.target.value)} className={`${field} min-w-0 flex-1`} aria-label="Starter">
          {STARTERS.map((s) => (
            <option key={s.id} value={s.id}>
              {s.name} · {s.blurb}
            </option>
          ))}
        </select>
        {owners.length > 1 && (
          <select value={owner} onChange={(e) => setOwner(e.target.value)} className={`${field} w-28`} aria-label="Repo owner">
            {owners.map((o) => (
              <option key={o.name} value={o.name}>
                {o.name}
              </option>
            ))}
          </select>
        )}
      </div>
      <div className="mt-1.5 flex gap-1.5">
        <input value={name} onChange={(e) => setName(e.target.value)} placeholder={`my-${starter.id}`} className={`${field} min-w-0 flex-1`} spellCheck={false} aria-label="Repo name" />
        <button type="button" onClick={() => void go()} disabled={busy || !owner} className="shrink-0 rounded-md border border-line px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-50">
          {busy ? "Creating…" : "Create repo"}
        </button>
      </div>
      {note && <p className="mt-1 text-[11px] text-muted">{note}</p>}
      {error && <p className="mt-1 text-[11px] text-danger">{error}</p>}
    </>
  );
}

/**
 * A GitHub repository as the source in one step: one roll code already mirrors is picked as it
 * is; another is imported first (roll code mirrors it from then on). Only when this rolld has a
 * GitHub App that can see repositories.
 */
function FromGithub({ onPicked }: { onPicked: (fullName: string) => void }) {
  const [installs, setInstalls] = useState<GithubInstallation[] | null>(null);
  const [owners, setOwners] = useState<Owner[]>([]);
  const [owner, setOwner] = useState("");
  const [pick, setPick] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Why there's no picker, said instead of leaving a gap: GitHub isn't set up here, or its App
  // sees no repositories yet (with where to install it).
  const [missing, setMissing] = useState<{ why: "unset" | "empty"; install: string | null } | null>(null);

  useEffect(() => {
    let alive = true;
    (async () => {
      try {
        const app = await codeApi.github();
        if (!alive) return;
        if (!app.configured) return setMissing({ why: "unset", install: null });
        const [i, o] = await Promise.all([codeApi.installations(), codeApi.owners()]);
        if (!alive) return;
        setInstalls(i);
        setOwners(o);
        setOwner(o[0]?.name ?? "");
        if (!i.some((x) => x.repos.length)) setMissing({ why: "empty", install: app.install_url });
      } catch {
        // No GitHub here (or not for this caller): the picker just doesn't show.
      }
    })();
    return () => {
      alive = false;
    };
  }, []);

  const repos = (installs ?? []).flatMap((i) => i.repos.map((r) => ({ install: i, repo: r })));
  if (!repos.length)
    return missing ? (
      <p className="mt-3 text-[11px] leading-relaxed text-subtle">
        {missing.why === "unset" ? (
          "GitHub isn't connected to this roll: an operator sets up its GitHub App in roll code, then repositories can be picked here."
        ) : (
          <>
            roll's GitHub App can't see any repositories yet.{" "}
            {missing.install ? (
              <a href={missing.install} target="_blank" rel="noreferrer" className="text-accent hover:underline">
                Install it on an account or organization
              </a>
            ) : (
              "Install it on an account or organization"
            )}
            , then pick one here.
          </>
        )}
      </p>
    ) : null;
  const chosen = repos.find((r) => r.repo.full_name === pick);

  const go = async () => {
    if (!chosen) return;
    if (chosen.repo.connected_repo) return onPicked(chosen.repo.connected_repo);
    setBusy(true);
    setError(null);
    try {
      const made = await codeApi.createRepo({
        owner,
        name: chosen.repo.name,
        default_branch: chosen.repo.default_branch,
        visibility: chosen.repo.private ? "private" : "public",
        source: { github: { installation_id: chosen.install.id, owner: chosen.repo.owner, repo: chosen.repo.name } },
      });
      onPicked(made.full_name);
      setPick("");
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <Label>
        Or from GitHub <span className="font-normal">roll code mirrors it</span>
      </Label>
      <div className="flex gap-1.5">
        <select value={pick} onChange={(e) => setPick(e.target.value)} className={`${field} min-w-0 flex-1`} aria-label="GitHub repository">
          <option value="">Pick a repository…</option>
          {repos.map(({ repo }) => (
            <option key={repo.full_name} value={repo.full_name}>
              {repo.full_name}
              {repo.connected_repo ? ` · in roll as ${repo.connected_repo}` : ""}
            </option>
          ))}
        </select>
        {chosen && !chosen.repo.connected_repo && owners.length > 1 && (
          <select value={owner} onChange={(e) => setOwner(e.target.value)} className={`${field} w-28`} aria-label="Into the owner">
            {owners.map((o) => (
              <option key={o.name} value={o.name}>
                {o.name}
              </option>
            ))}
          </select>
        )}
        <button type="button" onClick={() => void go()} disabled={!chosen || busy || (!chosen.repo.connected_repo && !owner)} className="shrink-0 rounded-md border border-line px-2 text-[11.5px] text-fg hover:bg-fg/[0.05] disabled:opacity-50">
          {busy ? "Importing…" : chosen?.repo.connected_repo ? "Use" : "Import"}
        </button>
      </div>
      {error && <p className="mt-1 text-[11px] text-danger">{error}</p>}
    </>
  );
}
