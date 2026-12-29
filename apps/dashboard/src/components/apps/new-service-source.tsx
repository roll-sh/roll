import { Database, FileCode2, FileUp, FolderUp, GitBranch, Image, LayoutTemplate, LoaderCircle, Sparkles } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { ApiError, codeApi, type GithubInstallation, type Owner, type Repo } from "@/lib/code-api";
import { STARTERS, starterFiles } from "@/lib/starters";
import { useTemplates } from "@/lib/use-templates";
import { walkArrows } from "../menu-keys";
import { RepoMark } from "../code/host-mark";
import { FootButton, Group, MakeButton, MakeHead, PickFoot, PickRow, PickRowsLoading, SearchField, Tile } from "../workspace/pick-row";
import { RepoName } from "../workspace/repo-picker";
import { Label } from "../workspace/sheet-rows";

/** The ways to a service that aren't a repository picked from the list. */
export type Way = "image" | "folder" | "function" | "starter" | "template" | "file";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
export const GIT_URL = /^https:\/\/[^/@\s]+\/\S+$/;
/** What reads as an image, not a search: a registry path or a tag (`nginx:1.27`, `ghcr.io/acme/api`). */
const IMAGE = /^[a-z0-9][a-z0-9._-]*(:\d+)?(\/[a-z0-9._-]+)*(:[\w.-]+|@sha256:[a-f0-9]+)?$/i;
const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60";

/**
 * New service's first step: where the code is. One list, searched from one field (Vercel's and
 * Railway's import): roll code's repositories (the project's first), GitHub's that roll's App can
 * see (imported on the way), a Git URL or an image typed or pasted into the search. The other ways
 * (an image, a folder from this computer, a function, a starter, a template) are the list's foot,
 * and rows once they're searched for (a file too, which is otherwise in the templates' foot).
 * Nothing is asked here that roll can read from the code afterwards.
 */
export function SourcePicker({
  repos,
  error,
  inProject,
  sub,
  onClose,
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
  /** Under the title (what the service starts linked to). */
  sub?: string;
  onClose: () => void;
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
  const ways: { way: Way; icon: ReactNode; title: string; short: string; sub: string; words: string }[] = [
    { way: "image", icon: <Image className="size-3.5" />, title: "Docker image", short: "Image", sub: "From any registry, pinned by digest", words: "docker image container registry" },
    { way: "folder", icon: <FolderUp className="size-3.5" />, title: "A folder from this computer", short: "Folder", sub: "Drop it here, or roll up from a terminal", words: "folder upload drop cli roll up local" },
    { way: "function", icon: <FileCode2 className="size-3.5" />, title: "A function", short: "Function", sub: "One file, edited here: no repository", words: "function serverless lambda edit code index.ts inline" },
    { way: "starter", icon: <Sparkles className="size-3.5" />, title: "Start from a starter", short: "Starter", sub: `A new repository with ${STARTERS.slice(0, 3).map((s) => s.name).join(", ")}…`, words: `starter new template ${STARTERS.map((s) => s.name).join(" ")}` },
    { way: "template", icon: <LayoutTemplate className="size-3.5" />, title: "A template", short: "Template", sub: "n8n, Umami, Metabase…", words: "template" },
    { way: "file", icon: <FileUp className="size-3.5" />, title: "A file", short: "File", sub: FILES, words: "compose roll.toml render fly railway heroku file import" },
  ];
  const shown = ways.filter((w) => !!text && (!url && (w.title + w.words).toLowerCase().includes(text.toLowerCase())));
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
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={walkArrows}>
      <MakeHead title="New service" sub={sub} onClose={onClose} />
      <SearchField ref={input} value={q} onChange={setQ} onEnter={first} placeholder="Find a repository, or paste a Git URL or an image" label="Find a repository, or paste a Git URL or an image" />
      <div className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-1.5 [scrollbar-width:none]">
        {url && <PickRow mark={<RepoMark host="git" />} title={<span className="font-medium">Deploy this Git URL</span>} sub={url} onClick={() => onGit(url)} />}
        {image && (
          <PickRow
            mark={
              <Tile>
                <Image className="size-3.5" />
              </Tile>
            }
            title={<span className="font-medium">Deploy this image</span>}
            sub={image}
            onClick={() => onImage(image)}
          />
        )}
        {repos === null && !error ? (
          <div aria-busy="true">
            <span className="sr-only" role="status">
              Loading repositories
            </span>
            <PickRowsLoading />
          </div>
        ) : error ? (
          !text && (
            <p className="px-2 py-2 text-[12.5px] leading-relaxed text-pretty text-muted" title={error}>
              roll code isn&apos;t answering here, so there are no repositories to list. A Git URL, an image or a folder still deploys.
            </p>
          )
        ) : repos?.length === 0 && !text && !theirs.length ? (
          <p className="px-2 py-2 text-[12.5px] leading-relaxed text-pretty text-muted">No repositories in roll code yet. Paste a Git URL above, or start from a starter below.</p>
        ) : null}
        {mine.length > 0 && theirs.length > 0 && <Group>On roll</Group>}
        {mine.map((r) => (
          <PickRow key={r.id} mark={<RepoMark host={r.source ?? null} />} title={<RepoName full={r.full_name} />} locked={r.visibility === "private"} note={inProject.has(r.full_name) ? "In this project" : undefined} action="Deploy" onClick={() => onRepo(r.full_name)} />
        ))}
        {theirs.length > 0 && (
          <>
            <Group>
              <span className="flex min-h-5 items-center gap-1.5">
                GitHub
                {github.owners.length > 1 && (
                  <label className="ml-auto font-normal">
                    Imported into{" "}
                    <select value={github.owner} onChange={(e) => github.setOwner(e.target.value)} aria-label="Import into the owner" className="rounded border border-line-2 bg-canvas px-1 py-px text-[11px] text-fg outline-none">
                      {github.owners.map((o) => (
                        <option key={o.name} value={o.name}>
                          {o.name}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
              </span>
            </Group>
            {theirs.map((g) => (
              <PickRow
                key={g.repo.full_name}
                mark={<RepoMark host="github" />}
                title={<RepoName full={g.repo.full_name} />}
                locked={g.repo.private}
                note={g.repo.connected_repo ? `On roll as ${g.repo.connected_repo}` : undefined}
                action={g.repo.connected_repo ? "Deploy" : "Import and deploy"}
                tip={g.repo.connected_repo ? undefined : "Imported into roll, which mirrors it from then on"}
                busy={importing === g.repo.full_name}
                onClick={() => void bring(g)}
              />
            ))}
          </>
        )}
        {github.missing && !text && (
          <p className="px-2 pt-1 pb-0.5 text-[12px] leading-relaxed text-pretty text-subtle">
            {github.missing.why === "unset" ? (
              "GitHub isn't set up on this roll. A repository's Git URL still deploys."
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
        {failed && <p className="mx-2 mt-1 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-1.5 text-[12px] text-danger">{failed}</p>}
        {shown.map((w) => (
          <PickRow key={w.way} mark={<Tile>{w.icon}</Tile>} title={<span className="font-medium">{w.title}</span>} sub={w.sub} onClick={() => onWay(w.way)} />
        ))}
        {nothing && <p className="px-2 py-3 text-[12.5px] text-muted">Nothing matches. A Git URL starts with https://.</p>}
      </div>
      <PickFoot>
        {ways.filter((w) => w.way !== "file").map((w) => (
          <FootButton key={w.way} icon={<span className="contents max-sm:hidden">{w.icon}</span>} label={`${w.title}: ${w.sub}`} onClick={() => onWay(w.way)}>
            {w.short}
          </FootButton>
        ))}
      </PickFoot>
    </div>
  );
}

const FILES = "roll.toml, Compose, render.yaml, fly.toml…";

/** The templates, each deployed into the project from its own page, and a file of one's own. */
export function TemplatePane({ project, onFile }: { project: string; onFile: () => void }) {
  const templates = useTemplates();
  return (
    <>
      <div className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-1.5 [scrollbar-width:none]" onKeyDown={walkArrows}>
        {templates.map((t) => (
          <PickRow
            key={t.id}
            mark={
              <Tile>
                {t.database ? <Database className="size-3.5" /> : <LayoutTemplate className="size-3.5" />}
              </Tile>
            }
            title={<span className="font-medium">{t.name}</span>}
            sub={t.database ? "Private to the project" : t.blurb}
            tip={`${t.blurb}, with ${t.with}`}
            href={`/dashboard/deploy?template=${t.id}&project=${project}`}
          />
        ))}
      </div>
      <PickFoot>
        <FootButton icon={<FileUp />} label={`From a file: ${FILES}`} onClick={onFile}>
          From a file
        </FootButton>
      </PickFoot>
    </>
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
    <>
      <div className="rise min-h-0 flex-1 overflow-y-auto px-4 pt-1 pb-4 [scrollbar-width:none]">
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
          </>
        )}
        {error && <p className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{error}</p>}
      </div>
      {owners?.length !== 0 && (
        <div className="flex shrink-0 items-center gap-3 border-t border-line py-2.5 pr-3 pl-4">
          <span className="mr-auto min-w-0 text-[12px] text-muted">Next, check it over and deploy.</span>
          <MakeButton busy={busy} disabled={!owner} onClick={() => void go()}>
            {busy ? "Creating…" : "Create repository"}
          </MakeButton>
        </div>
      )}
    </>
  );
}
