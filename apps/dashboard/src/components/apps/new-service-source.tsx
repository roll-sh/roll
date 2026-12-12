import { ArrowLeft, ChevronRight, FileCode, FileText, FolderUp, GitBranch, Image, LoaderCircle, Search, Sparkles } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { ApiError, codeApi, type GithubInstallation, type Owner, type Repo } from "@/lib/code-api";
import { STARTERS, starterFiles } from "@/lib/starters";
import { walkArrows } from "../menu-keys";
import { Label } from "../workspace/inspector";

/** The ways to a service that aren't a repository picked from the list. */
export type Way = "image" | "folder" | "function" | "starter" | "file";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
export const GIT_URL = /^https:\/\/[^/@\s]+\/\S+$/;
/** What reads as an image, not a search: a registry path or a tag (`nginx:1.27`, `ghcr.io/acme/api`). */
const IMAGE = /^[a-z0-9][a-z0-9._-]*(:\d+)?(\/[a-z0-9._-]+)*(:[\w.-]+|@sha256:[a-f0-9]+)?$/i;
const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60";

const Tile = ({ children }: { children: ReactNode }) => (
  <span className="grid size-7 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">{children}</span>
);

/** One thing to pick: what it is, a line about it, and where it leads. */
function Row({ icon, title, sub, right, busy, onClick }: { icon: ReactNode; title: string; sub?: string; right?: string; busy?: boolean; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={busy}
      className="group/row flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.05] focus-visible:bg-fg/[0.07] disabled:opacity-60"
    >
      <Tile>{icon}</Tile>
      <span className="min-w-0 flex-1 leading-tight">
        <span title={title} className="block truncate text-[12.5px] font-medium">{title}</span>
        {sub && <span title={sub} className="block truncate text-[11px] text-subtle">{sub}</span>}
      </span>
      {right && <span className="shrink-0 text-[10.5px] text-subtle">{right}</span>}
      {busy ? <LoaderCircle className="size-3.5 shrink-0 animate-spin text-accent motion-reduce:animate-none" /> : <ChevronRight className="size-3.5 shrink-0 text-subtle transition-transform duration-150 group-hover/row:translate-x-0.5 motion-reduce:transition-none" />}
    </button>
  );
}

const Group = ({ children }: { children: ReactNode }) => <div className="px-2 pt-3 pb-1 text-[10.5px] font-medium text-subtle first:pt-1">{children}</div>;

/** A sub-step's bar: back to the sources, and what this one is. */
export function Back({ title, onBack, children }: { title: string; onBack: () => void; children?: ReactNode }) {
  return (
    <div className="flex h-10 shrink-0 items-center gap-1.5 border-b border-line px-2">
      <button type="button" onClick={onBack} aria-label="Back to the sources" title="Pick another source" className="grid size-7 shrink-0 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
        <ArrowLeft className="size-3.5" />
      </button>
      <span className="min-w-0 flex-1 truncate text-[12.5px] font-medium">{title}</span>
      {children}
    </div>
  );
}

/**
 * New service's first step: where the code is. One list, searched from one field (Vercel's and
 * Railway's import): roll code's repositories (the project's first), GitHub's that roll's App can
 * see (imported on the way), a Git URL or an image typed or pasted into the search, then the
 * other ways (an image, a folder from this computer, a starter, a template or a file). Nothing
 * is asked here that roll can read from the code afterwards.
 */
export function SourcePicker({
  repos,
  error,
  inProject,
  onRepo,
  onGit,
  onImage,
  onWay,
  onImported,
}: {
  /** roll code's repositories; null while they load. */
  repos: Repo[] | null;
  /** Why there are none to list (roll code didn't answer). */
  error: string | null;
  inProject: Set<string>;
  onRepo: (fullName: string) => void;
  onGit: (url: string) => void;
  onImage: (image: string) => void;
  onWay: (way: Way) => void;
  /** A GitHub repository was imported: the list is read again. */
  onImported: () => void;
}) {
  const [q, setQ] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const t = requestAnimationFrame(() => input.current?.focus());
    return () => cancelAnimationFrame(t);
  }, []);
  const github = useGithub();
  const [importing, setImporting] = useState<string | null>(null);
  const [failed, setFailed] = useState<string | null>(null);

  const text = q.trim();
  const url = GIT_URL.test(text) ? text : null;
  const image = !url && !/^https?:/i.test(text) && IMAGE.test(text) && /[/:]/.test(text) ? text : null;
  // A pasted URL is its own answer: nothing else is listed under it.
  const match = (s: string) => !url && (!text || s.toLowerCase().includes(text.toLowerCase()));
  const mine = (repos ?? []).filter((r) => match(r.full_name));
  // GitHub's, less what roll code already mirrors (those are in the list above).
  const have = new Set((repos ?? []).map((r) => r.full_name));
  const theirs = github.repos.filter((g) => !(g.repo.connected_repo && have.has(g.repo.connected_repo)) && match(g.repo.full_name));
  const ways: { way: Way; icon: ReactNode; title: string; sub: string; words: string }[] = [
    { way: "image", icon: <Image className="size-3.5" />, title: "Docker image", sub: "From any registry, pinned by digest", words: "docker image container registry" },
    { way: "folder", icon: <FolderUp className="size-3.5" />, title: "A folder from this computer", sub: "Drop it here, or roll up from a terminal", words: "folder upload drop cli roll up local" },
    { way: "function", icon: <FileCode className="size-3.5" />, title: "A function", sub: "One file, edited here: no repository", words: "function serverless lambda edit code index.ts inline" },
    { way: "starter", icon: <Sparkles className="size-3.5" />, title: "Start from a starter", sub: `A new repository with ${STARTERS.slice(0, 3).map((s) => s.name).join(", ")}…`, words: `starter new template ${STARTERS.map((s) => s.name).join(" ")}` },
    { way: "file", icon: <FileText className="size-3.5" />, title: "A template or a file", sub: "n8n, Umami…, or a Compose file or roll.toml", words: "template compose roll.toml file import" },
  ];
  const shown = ways.filter((w) => !text || (!url && (w.title + w.words).toLowerCase().includes(text.toLowerCase())));
  const nothing = !url && !image && !mine.length && !theirs.length && !shown.length;

  const bring = async (g: (typeof github.repos)[number]) => {
    if (g.repo.connected_repo) return onRepo(g.repo.connected_repo);
    setImporting(g.repo.full_name);
    setFailed(null);
    try {
      const made = await codeApi.createRepo({
        owner: github.owner,
        name: g.repo.name,
        default_branch: g.repo.default_branch,
        visibility: g.repo.private ? "private" : "public",
        source: { github: { installation_id: g.install.id, owner: g.repo.owner, repo: g.repo.name } },
      });
      onImported();
      onRepo(made.full_name);
    } catch (e) {
      setFailed(`${g.repo.full_name} wasn't imported: ${message(e)}`);
    } finally {
      setImporting(null);
    }
  };

  // Enter takes the first thing listed: what was pasted, else the first repository.
  const first = () => {
    if (url) return onGit(url);
    if (mine[0]) return onRepo(mine[0].full_name);
    if (theirs[0]) return void bring(theirs[0]);
    if (image) return onImage(image);
    if (shown[0]) onWay(shown[0].way);
  };

  return (
    <div className="contents" onKeyDown={walkArrows}>
      <div className="flex shrink-0 items-center gap-2 border-b border-line px-3 py-2.5 text-subtle">
        <Search className="size-3.5 shrink-0" />
        <input
          ref={input}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && (e.preventDefault(), first())}
          placeholder="Find a repository, or paste a Git URL or an image"
          aria-label="Find a repository, or paste a Git URL or an image"
          spellCheck={false}
          className="min-w-0 flex-1 bg-transparent text-[12.5px] text-fg outline-none placeholder:text-subtle"
        />
      </div>
      <div className="rise min-h-0 flex-1 overflow-y-auto p-1 [scrollbar-width:none]">
        {url && <Row icon={<GitBranch className="size-3.5" />} title="Deploy this Git URL" sub={url} onClick={() => onGit(url)} />}
        {(mine.length > 0 || (!text && (repos === null || !!error || repos.length === 0))) && <Group>Repositories</Group>}
        {repos === null && !error ? (
          <p className="shimmer px-2 py-1.5 text-[11.5px] text-subtle" role="status">
            Loading repositories…
          </p>
        ) : error ? (
          !text && (
            <p className="px-2 py-1.5 text-[11.5px] leading-relaxed text-muted" title={error}>
              roll code isn&apos;t answering here, so there are no repositories to list. A Git URL, an image or a folder still deploys.
            </p>
          )
        ) : repos?.length === 0 && !text && !theirs.length ? (
          <p className="px-2 py-1.5 text-[11.5px] leading-relaxed text-muted">No repositories in roll code yet. Paste a Git URL above, or start from a starter below.</p>
        ) : null}
        {mine.map((r) => (
          <Row key={r.id} icon={<GitBranch className="size-3.5" />} title={r.full_name} right={inProject.has(r.full_name) ? "in this project" : undefined} onClick={() => onRepo(r.full_name)} />
        ))}
        {theirs.length > 0 && (
          <>
            <Group>
              From GitHub
              {github.owners.length > 1 && (
                <label className="ml-2 font-normal">
                  into{" "}
                  <select value={github.owner} onChange={(e) => github.setOwner(e.target.value)} aria-label="Import into the owner" className="rounded border border-line-2 bg-canvas px-1 py-px font-mono text-[10.5px] text-fg outline-none">
                    {github.owners.map((o) => (
                      <option key={o.name} value={o.name}>
                        {o.name}
                      </option>
                    ))}
                  </select>
                </label>
              )}
            </Group>
            {theirs.map((g) => (
              <Row
                key={g.repo.full_name}
                icon={<GitBranch className="size-3.5" />}
                title={g.repo.full_name}
                right={g.repo.connected_repo ? `in roll as ${g.repo.connected_repo}` : importing === g.repo.full_name ? "importing" : "imports, then mirrors"}
                busy={importing === g.repo.full_name}
                onClick={() => void bring(g)}
              />
            ))}
          </>
        )}
        {github.missing && !text && (
          <p className="px-2 pt-1 pb-0.5 text-[11px] leading-relaxed text-subtle">
            {github.missing.why === "unset" ? (
              "GitHub isn't connected to this roll: once an operator sets up its App, GitHub's repositories are listed here."
            ) : (
              <>
                roll&apos;s GitHub App can&apos;t see any repositories yet.{" "}
                {github.missing.install ? (
                  <a href={github.missing.install} target="_blank" rel="noreferrer" className="text-accent hover:underline">
                    Install it on an account or organization
                  </a>
                ) : (
                  "Install it on an account or organization"
                )}
                , and they&apos;re listed here.
              </>
            )}
          </p>
        )}
        {failed && <p className="mx-2 mt-1 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-1.5 text-[11.5px] text-danger">{failed}</p>}
        {image && <Row icon={<Image className="size-3.5" />} title="Deploy this image" sub={image} onClick={() => onImage(image)} />}
        {shown.length > 0 && <Group>Other ways</Group>}
        {shown.map((w) => (
          <Row key={w.way} icon={w.icon} title={w.title} sub={w.sub} onClick={() => onWay(w.way)} />
        ))}
        {nothing && <p className="px-2 py-3 text-[12px] text-subtle">Nothing matches. A Git URL starts with https://.</p>}
      </div>
    </div>
  );
}

/**
 * GitHub's repositories roll's App can see, and the owners one can be imported into. Why there
 * are none is said (GitHub isn't set up here, or its App sees nothing yet) instead of leaving a gap.
 */
function useGithub() {
  const [installs, setInstalls] = useState<GithubInstallation[]>([]);
  const [owners, setOwners] = useState<Owner[]>([]);
  const [owner, setOwner] = useState("");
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
        // No GitHub here (or not for this caller): its repositories just aren't listed.
      }
    })();
    return () => {
      alive = false;
    };
  }, []);
  // Importing needs an owner of the caller's own to hold the repository.
  const repos = installs.flatMap((i) => i.repos.map((r) => ({ install: i, repo: r }))).filter((g) => g.repo.connected_repo || owner);
  return { repos, owners, owner, setOwner, missing };
}

/**
 * A new roll code repo from a code starter (Vercel's Clone): made private, with the starter's
 * files as its first commit, then picked like any repo, so the service follows its default branch
 * and the first deploy is that commit. Pressed again after a failure, the private native repo it
 * made, with no commits yet, gets them; any other repo of that name is refused.
 */
export function StarterPane({ onPicked }: { onPicked: (fullName: string) => void }) {
  const [owners, setOwners] = useState<Owner[] | null>(null);
  const [owner, setOwner] = useState("");
  const [id, setId] = useState(STARTERS[0]!.id);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    codeApi.owners().then(
      (o) => {
        if (!alive) return;
        setOwners(o);
        setOwner(o[0]?.name ?? "");
      },
      () => alive && setOwners([]),
    );
    return () => {
      alive = false;
    };
  }, []);
  const starter = STARTERS.find((s) => s.id === id) ?? STARTERS[0]!;
  const repoName = (name.trim() || `my-${starter.id}`).toLowerCase();

  const go = async () => {
    setBusy(true);
    setError(null);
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
      await codeApi.land(made.full_name, { base: null, message: `Start ${repoName} from roll's ${starter.name} starter`, files: starterFiles(starter, repoName) });
      onPicked(made.full_name);
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="rise min-h-0 flex-1 overflow-y-auto p-3 [scrollbar-width:none]">
      <div role="radiogroup" aria-label="Starter" className="grid grid-cols-2 gap-1.5">
        {STARTERS.map((s) => (
          <button
            key={s.id}
            type="button"
            role="radio"
            aria-checked={id === s.id}
            onClick={() => setId(s.id)}
            className={`rounded-lg border px-2.5 py-2 text-left transition-colors duration-150 ${id === s.id ? "border-accent/60 bg-accent/[0.06]" : "border-line-2 hover:border-line-3"}`}
          >
            <span className="block text-[12.5px] font-medium">{s.name}</span>
            <span className="block truncate text-[11px] text-subtle" title={s.blurb}>{s.blurb}</span>
          </button>
        ))}
      </div>
      {owners?.length === 0 ? (
        <p className="mt-4 text-[11.5px] leading-relaxed text-muted">A starter becomes a new repository in roll code, and this account has no owner there to hold one yet.</p>
      ) : (
        <>
          <Label>
            Repository name <span className="font-normal">private, in roll code</span>
          </Label>
          <div className="flex gap-1.5">
            {(owners?.length ?? 0) > 1 && (
              <select value={owner} onChange={(e) => setOwner(e.target.value)} className={`${field} w-28 shrink-0`} aria-label="Repo owner">
                {owners!.map((o) => (
                  <option key={o.name} value={o.name}>
                    {o.name}
                  </option>
                ))}
              </select>
            )}
            <input value={name} onChange={(e) => setName(e.target.value)} onKeyDown={(e) => e.key === "Enter" && owner && !busy && void go()} placeholder={`my-${starter.id}`} className={`${field} min-w-0 flex-1`} spellCheck={false} aria-label="Repo name" />
          </div>
          <button
            type="button"
            onClick={() => void go()}
            disabled={busy || !owner}
            className="mt-3 flex h-8 w-full items-center justify-center gap-1.5 rounded-lg bg-fg text-[12px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50"
          >
            {busy && <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" />}
            {busy ? "Creating…" : "Create repository"}
          </button>
          <p className="mt-2 text-[11px] leading-relaxed text-subtle">Its first commit is the starter. The next step checks it over and deploys it.</p>
        </>
      )}
      {error && <p className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{error}</p>}
    </div>
  );
}
