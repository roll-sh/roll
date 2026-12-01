import { ArrowLeft, LoaderCircle } from "lucide-react";
import { useState } from "react";
import type { Repo, Visibility } from "@/lib/code-api";
import { addRepo, type RepoPick } from "@/lib/project-repos";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { NameHint, useRepoName } from "../code/names";
import { enterSubmits } from "../ui";
import { Head, Label } from "./inspector";
import { KindTile } from "./kind";
import { OwnerField, RepoMark, RepoPicker, useRepoOwner, type RepoOwner } from "./repo-picker";

const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60";
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * A repository for the project, in the canvas's sheet (like New service): pick one that's on roll
 * already and it's on the canvas at once; one on GitHub, or a new one, is named first, then made
 * and placed. A project takes as many as it has.
 */
export function NewRepoSheet({
  project,
  spot,
  onClose,
  onAdded,
}: {
  project: WorkspaceProject;
  /** Where its card goes. */
  spot: { x: number; y: number };
  onClose: () => void;
  /** It's in roll code and on the canvas. */
  onAdded: (r: Repo) => void;
}) {
  const [pick, setPick] = useState<Exclude<RepoPick, { type: "existing" }> | null>(null);
  // One owner for the sheet: whose GitHub the list reads, and who a new repository is made under.
  const at = useRepoOwner();
  const [adding, setAdding] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const choose = (p: RepoPick) => {
    setError(null);
    if (p.type !== "existing") return setPick(p);
    // roll has it: nothing to name, so it goes straight on the canvas.
    setAdding(p.repo.full_name);
    addRepo(project.id, p, "", spot).then(onAdded, (e) => {
      setAdding(null);
      setError(message(e));
    });
  };

  if (pick) return <Details key={pick.type === "github" ? pick.repo.full_name : pick.name} project={project} pick={pick} at={at} spot={spot} onBack={() => setPick(null)} onClose={onClose} onAdded={onAdded} />;
  return (
    <>
      <Head tile={<KindTile kind="repo" size={30} />} title="Add a repository" sub={<>The code {project.name} is built from</>} onClose={onClose} />
      <div className="relative flex min-h-0 flex-1 flex-col border-t border-line">
        <RepoPicker owner={at.owner} suggest={project.name} returnTo={`/dashboard/projects/${project.id}?add=repo`} onPick={choose} autoFocus className="flex-1" />
        {adding && (
          <div className="fade-in absolute inset-0 grid place-items-center bg-sheet/80 text-[12px] text-muted" role="status">
            <span className="flex items-center gap-2">
              <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" /> Adding {adding}…
            </span>
          </div>
        )}
      </div>
      {error && <p className="mx-3 mb-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{error}</p>}
    </>
  );
}

/** What roll makes for a GitHub repository or a new one: who it's under, its name, who can read it. */
function Details({
  project,
  pick,
  at,
  spot,
  onBack,
  onClose,
  onAdded,
}: {
  project: WorkspaceProject;
  pick: Exclude<RepoPick, { type: "existing" }>;
  at: RepoOwner;
  spot: { x: number; y: number };
  onBack: () => void;
  onClose: () => void;
  onAdded: (r: Repo) => void;
}) {
  const github = pick.type === "github" ? pick.repo : null;
  const [name, setName] = useState(github ? github.name : pick.type === "new" ? pick.name : "");
  const [visibility, setVisibility] = useState<Visibility>(github ? (github.private ? "private" : "public") : "private");
  const [branch, setBranch] = useState("main");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const status = useRepoName(at.name, name);
  const ready = at.ready && status.state === "available" && (!!github || !!branch.trim()) && !busy;

  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      const owner = await at.ensure();
      onAdded(await addRepo(project.id, pick, owner, spot, { name, visibility, ...(github ? {} : { default_branch: branch.trim() }) }));
    } catch (e) {
      setError(message(e));
      setBusy(false);
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={enterSubmits(ready, () => void submit())}>
      <Head
        tile={<RepoMark github={!!github} size={30} />}
        title={github ? github.full_name : "New repository"}
        sub={github ? <>GitHub · {github.default_branch}</> : <>Empty, on roll</>}
        onClose={onClose}
      />
      <div className="rise flex-1 overflow-y-auto border-t border-line p-3 [scrollbar-width:none]">
        {github && (
          <p className="mb-4 text-[11.5px] leading-relaxed text-muted">
            roll imports its history, lands changes on <span className="font-mono text-fg">{github.default_branch}</span> and mirrors every landed commit back to GitHub. Its issues
            become work items and its pull requests become changes, so your team keeps GitHub.
          </p>
        )}
        <Label>{at.first ? "Your name on roll" : "Owner"}</Label>
        <OwnerField at={at} />
        <Label>Name</Label>
        <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder={project.name} spellCheck={false} autoComplete="off" aria-label="Repository name" className={field} />
        <span className="mt-1 block">
          <NameHint status={status} available={at.name ? `roll.sh/${at.name}/${name}` : "available"} />
        </span>
        <Label>Visibility</Label>
        <div className="flex rounded-lg border border-line-2 bg-canvas p-0.5" role="group" aria-label="Visibility">
          {(["private", "public"] as const).map((v) => (
            <button
              key={v}
              type="button"
              aria-pressed={visibility === v}
              onClick={() => setVisibility(v)}
              className={`h-7 flex-1 rounded-md text-[12px] transition-colors duration-150 ${visibility === v ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
            >
              {v === "private" ? "Private" : "Public"}
            </button>
          ))}
        </div>
        <p className="mt-1.5 text-[11px] text-subtle">{visibility === "public" ? "Anyone can read it on roll.sh and clone it." : "Only the project's people and tokens can read it."}</p>
        {!github && (
          <>
            <Label>Default branch</Label>
            <input value={branch} onChange={(e) => setBranch(e.target.value)} spellCheck={false} aria-label="Default branch" className={field} />
          </>
        )}
        {error && <p className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{error}</p>}
      </div>
      <div className="flex items-center gap-2 border-t border-line px-3 py-2">
        <button type="button" onClick={onBack} disabled={busy} className="mr-auto flex items-center gap-1 rounded-md px-2 py-1 text-[11.5px] text-muted hover:bg-fg/[0.05] hover:text-fg disabled:opacity-50">
          <ArrowLeft className="size-3.5" /> Back
        </button>
        <button
          type="button"
          onClick={() => void submit()}
          disabled={!ready}
          className="flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50"
        >
          {busy && <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" />}
          {busy ? (github ? "Connecting…" : "Creating…") : github ? "Connect and import" : "Create repository"}
        </button>
      </div>
    </div>
  );
}
