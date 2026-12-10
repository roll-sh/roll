import { ArrowLeft, LoaderCircle } from "lucide-react";
import { useState } from "react";
import type { Repo, Visibility } from "@/lib/code-api";
import { HOSTS, hostLabel, hostOf, remoteHost } from "@/lib/hosts";
import { useSiteHost } from "@/lib/site";
import { addRepo, pickKey, pickName, type RepoOverrides, type RepoPick } from "@/lib/project-repos";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { RemoteTerms } from "../code/connect-host";
import { RepoMark } from "../code/host-mark";
import { NameHint, useRepoName } from "../code/names";
import { enterSubmits } from "../ui";
import { Head, Label } from "./inspector";
import { KindTile } from "./kind";
import { OwnerField, RepoPicker, useRepoOwner, type RepoOwner } from "./repo-picker";

const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60";
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * A repository for the project, in the canvas's sheet (like New service): pick one that's on roll
 * already and it's on the canvas at once; one on GitHub or another host, a git remote, or a new
 * one, is named first, then made and placed. A project takes as many as it has.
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

  if (pick)
    return (
      <RepoDetails
        key={pickKey(pick)}
        pick={pick}
        at={at}
        suggest={project.name}
        make={(owner, over) => addRepo(project.id, pick, owner, spot, over)}
        onBack={() => setPick(null)}
        onClose={onClose}
        onMade={onAdded}
      />
    );
  return (
    <>
      <Head tile={<KindTile kind="repo" size={30} />} title="Add a repository" sub={<>The code {project.name} is built from</>} onClose={onClose} />
      <div className="relative flex min-h-0 flex-1 flex-col border-t border-line">
        <RepoPicker owner={at.owner} suggest={project.name} returnTo={`/dashboard/projects/${project.id}?add=repo`} onPick={choose} autoFocus className="min-h-0 flex-1" />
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

/** Where a pick comes from, as the sheet's head says it. */
function origin(pick: Exclude<RepoPick, { type: "existing" }>) {
  switch (pick.type) {
    case "github":
      return { host: "github" as const, title: pick.repo.full_name, sub: `GitHub · ${pick.repo.default_branch}`, branch: pick.repo.default_branch };
    case "host":
      return { host: pick.connection.kind, title: pick.repo.path, sub: `${hostLabel(pick.connection)} · ${pick.repo.default_branch ?? hostOf(pick.connection.base_url)}`, branch: pick.repo.default_branch };
    case "git":
      return { host: "git" as const, title: pick.url.replace(/^https:\/\//, ""), sub: "Any git remote", branch: null };
    case "new":
      return { host: "native" as const, title: "New repository", sub: "Empty, on roll", branch: null };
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
  return (
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={enterSubmits(ready, () => void submit())}>
      <Head tile={<RepoMark host={from.host} size={30} />} title={from.title} sub={<>{from.sub}</>} onClose={onClose} />
      <div className="rise flex-1 overflow-y-auto border-t border-line p-3 [scrollbar-width:none]">
        {host && (
          <p className="mb-4 text-[11.5px] leading-relaxed text-muted">
            roll imports its history, lands pull requests{from.branch ? <> on <span className="font-mono text-fg">{from.branch}</span></> : null} and pushes every landed commit back to {hostCalled}. Its{" "}
            {host.change === "pull request"
              ? `pull requests${host.issues ? " and issues" : ""} come into roll`
              : `${host.change}s become pull requests${host.issues ? " and its issues come too" : ""}`}
            , so your team keeps {hostCalled}.
          </p>
        )}
        {pick.type === "git" && (
          <div className="mb-4">
            <RemoteTerms />
          </div>
        )}
        <Label>{!fixedOwner && at?.first ? "Your name on roll" : "Owner"}</Label>
        {fixedOwner || !at ? (
          <p className="flex h-8 items-center rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] text-muted">{ownerName}</p>
        ) : (
          <OwnerField at={at} />
        )}
        <Label>Name</Label>
        <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder={suggest} spellCheck={false} autoComplete="off" aria-label="Repository name" className={field} />
        <span className="mt-1 block">
          <NameHint status={status} available={ownerName ? `${site}/${ownerName}/${name}` : "available"} />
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
        <p className="mt-1.5 text-[11px] text-subtle">{visibility === "public" ? `Anyone can read it on ${site} and clone it.` : `Only ${ownerName ? `${ownerName}'s` : "its owner's"} people and tokens can read it.`}</p>
        {fresh && (
          <>
            <Label>Default branch</Label>
            <input value={branch} onChange={(e) => setBranch(e.target.value)} spellCheck={false} aria-label="Default branch" className={field} />
          </>
        )}
        {error && <p role="alert" className="mt-3 rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] text-danger">{error}</p>}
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
          {busy ? (fresh ? "Creating…" : "Connecting…") : fresh ? "Create repository" : "Connect and import"}
        </button>
      </div>
    </div>
  );
}
