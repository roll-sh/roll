import { LoaderCircle } from "lucide-react";
import { useState } from "react";
import type { Repo, Visibility } from "@/lib/code-api";
import { HOSTS, remoteHost } from "@/lib/hosts";
import { useSiteHost } from "@/lib/site";
import { addRepo, pickKey, pickName, type RepoOverrides, type RepoPick } from "@/lib/project-repos";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { RemoteTerms } from "../code/connect-host";
import { RepoMark } from "../code/host-mark";
import { NameHint, useRepoName } from "../code/names";
import { SlidePages } from "../agents/slide-pages";
import { enterSubmits } from "../ui";
import { MakeButton, MakeHead } from "./pick-row";
import { OwnerField, OwnerSelect, RepoPicker, useRepoOwner, type RepoOwner } from "./repo-picker";
import { Label } from "./sheet-rows";

const field = "h-9 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12.5px] outline-none placeholder:text-subtle focus:border-accent/60";
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * A repository for the project, in the canvas's popup, in two steps: pick one, and if roll doesn't
 * have it yet, check its name and who reads it, then it's made and placed. One that's on roll
 * already goes on the canvas at once. A project takes as many as it has.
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
  // One owner for the popup: whose GitHub the list reads, and who a new repository is made under.
  const at = useRepoOwner(project.owner);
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

  return (
    <SlidePages page={pick ? pickKey(pick) : "list"} direction={pick ? 1 : -1} className="flex min-h-0 flex-col">
      {pick ? (
        // Escape is Back here, as in the list's own steps; from the list it closes the popup.
        <div className="contents" onKeyDown={(e) => e.key === "Escape" && !e.defaultPrevented && (e.stopPropagation(), setPick(null))}>
          <RepoDetails
            pick={pick}
            at={at}
            suggest={project.name}
            make={(owner, over) => addRepo(project.id, pick, owner, spot, over)}
            onBack={() => setPick(null)}
            onClose={onClose}
            onMade={onAdded}
          />
        </div>
      ) : (
        <>
          <RepoPicker title="Add a repository" owner={at.owner} suggest={project.name} returnTo={`/dashboard/projects/${project.id}?add=repo`} onPick={choose} onClose={onClose} autoFocus className="min-h-0 flex-1" />
          {adding && (
            <div className="fade-in absolute inset-0 grid place-items-center bg-sheet/80 text-[12.5px] text-muted" role="status">
              <span className="flex items-center gap-2">
                <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" /> Adding {adding}…
              </span>
            </div>
          )}
          {error && <p role="alert" className="mx-3 mb-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[12px] text-danger">{error}</p>}
        </>
      )}
    </SlidePages>
  );
}

/** Where a pick comes from, as the sheet's head says it. */
function origin(pick: Exclude<RepoPick, { type: "existing" }>) {
  switch (pick.type) {
    case "github":
      return { host: "github" as const, title: pick.repo.full_name, branch: pick.repo.default_branch };
    case "host":
      return { host: pick.connection.kind, title: pick.repo.path, branch: pick.repo.default_branch };
    case "git":
      return { host: "git" as const, title: pick.url.replace(/^https:\/\//, ""), branch: null };
    case "new":
      return { host: "native" as const, title: "New repository", branch: null };
  }
}

/**
 * What roll makes for a pick from a host, a git remote or a new one: who it's under, its name, who
 * can read it. A project's Add a repository places what it makes on the canvas; an owner's
 * connected hosts only make it, under that owner.
 */
export function RepoDetails({
  pick,
  at,
  suggest,
  make,
  onBack,
  onClose,
  onMade,
}: {
  pick: Exclude<RepoPick, { type: "existing" }>;
  /** Who it's made under, chosen here. A host's repository needs none: its connection's owner. */
  at?: RepoOwner;
  /** The name field's placeholder. */
  suggest: string;
  /** Makes it real under `owner`, as chosen here. */
  make: (owner: string, over: RepoOverrides) => Promise<Repo>;
  onBack: () => void;
  onClose: () => void;
  onMade: (r: Repo) => void;
}) {
  const from = origin(pick);
  const fresh = pick.type === "new";
  // A host's repository is made under the owner whose connection reaches it.
  const fixedOwner = pick.type === "host" ? pick.owner : null;
  const [name, setName] = useState(pickName(pick));
  const [visibility, setVisibility] = useState<Visibility>(pick.type === "github" || pick.type === "host" ? (pick.repo.private ? "private" : "public") : "private");
  const [branch, setBranch] = useState("main");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ownerName = fixedOwner ?? at?.name ?? "";
  const status = useRepoName(ownerName, name);
  const site = useSiteHost();
  const ready = (fixedOwner !== null || !!at?.ready) && status.state === "available" && (!fresh || !!branch.trim()) && !busy;

  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      const owner = fixedOwner ?? (await at!.ensure());
      onMade(await make(owner, { name, visibility, ...(fresh ? { default_branch: branch.trim() } : {}) }));
    } catch (e) {
      setError(message(e));
      setBusy(false);
    }
  };

  const host = from.host === "native" || from.host === "git" ? null : HOSTS[from.host];
  // Where it's kept, as the person knows it: Codeberg, a self-hosted server by its address.
  const hostCalled = pick.type === "host" ? remoteHost(pick.connection) : host?.name;
  // Its owner is a name to claim, or an organisation to make: a field of its own over the name's.
  const naming = !fixedOwner && !!at?.fresh;
  return (
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={enterSubmits(ready, () => void submit())}>
      <MakeHead mark={<RepoMark host={from.host} />} title={from.title} onBack={onBack} onClose={onClose} />
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pt-2 pb-4 [scrollbar-width:none]">
        {naming && (
          <div className="mb-4">
            <Label>{at?.first ? "Your name on roll" : "Owner"}</Label>
            <OwnerField at={at!} />
          </div>
        )}
        <Label>Name</Label>
        <div className="flex items-center gap-1.5">
          {!naming && (
            <>
              {fixedOwner || !at ? <span className="shrink-0 font-mono text-[12.5px] text-muted">{ownerName}</span> : <OwnerSelect at={at} className="h-9 w-auto max-w-44 shrink-0" />}
              <span aria-hidden className="text-subtle">
                /
              </span>
            </>
          )}
          <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder={suggest} spellCheck={false} autoComplete="off" aria-label="Repository name" className={`${field} min-w-0 flex-1`} />
        </div>
        <span className="mt-1.5 block">
          <NameHint status={status} available={ownerName ? `${site}/${ownerName}/${name}` : "available"} />
        </span>
        <div className="mt-3 flex items-center gap-3">
          <span className="min-w-0 flex-1 leading-tight">
            <span className="block text-[12.5px] font-medium">Visibility</span>
            <span className="mt-0.5 block text-[12px] text-muted">{visibility === "public" ? "Anyone can read and clone it" : `Only ${ownerName ? `${ownerName}'s` : "its owner's"} people and tokens`}</span>
          </span>
          <div className="flex shrink-0 rounded-lg border border-line-2 bg-canvas p-0.5" role="group" aria-label="Visibility">
            {(["private", "public"] as const).map((v) => (
              <button
                key={v}
                type="button"
                aria-pressed={visibility === v}
                onClick={() => setVisibility(v)}
                className={`h-7 rounded-md px-3 text-[12px] transition-colors duration-150 ${visibility === v ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
              >
                {v === "private" ? "Private" : "Public"}
              </button>
            ))}
          </div>
        </div>
        {fresh && (
          <div className="mt-3 flex items-center gap-3">
            <span className="min-w-0 flex-1 text-[12.5px] font-medium">Default branch</span>
            <input value={branch} onChange={(e) => setBranch(e.target.value)} spellCheck={false} aria-label="Default branch" className={`${field} max-w-36`} />
          </div>
        )}
        {host && (
          <p className="mt-4 text-[12px] leading-relaxed text-pretty text-subtle">
            Its {host.issues ? `history, ${host.change}s and issues` : `history and ${host.change}s`} come into roll, and what lands{from.branch ? <> on <span className="font-mono text-muted">{from.branch}</span></> : null} is pushed back, so your team keeps {hostCalled}.
          </p>
        )}
        {pick.type === "git" && (
          <div className="mt-4">
            <RemoteTerms />
          </div>
        )}
        {error && <p role="alert" className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[12px] text-danger">{error}</p>}
      </div>
      <div className="flex shrink-0 justify-end border-t border-line px-3 py-2.5">
        <MakeButton busy={busy} disabled={!ready} onClick={() => void submit()}>
          {busy ? (fresh ? "Creating…" : "Importing…") : fresh ? "Create repository" : "Import"}
        </MakeButton>
      </div>
    </div>
  );
}
