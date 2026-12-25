import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { appsApi } from "@/lib/apps-api";
import { secretsApi, type Deletion } from "@/lib/secrets-api";
import { DESCRIPTION_MAX, PROJECT_NAME, workspaceApi, type WorkspaceIcon, type WorkspaceProject } from "@/lib/workspace-api";
import { codeApi } from "@/lib/code-api";
import { loadWorkspace, workspace } from "@/lib/workspace-store";
import { managesOrg, orgsApi } from "@/lib/orgs-api";
import { setScope, useOrgs, type Scope } from "@/lib/org-scope";
import { useSession } from "@/lib/accounts-session";
import { Dialog } from "../agents/ui/dialog";
import { Select } from "../agents/ui/select";
import { Portrait } from "../repo/avatar";
import { ProjectApps } from "../apps/project-apps";
import { IconEditor } from "./project-icon-editor";
import { confirmAction } from "../confirm-dialog";
import { manages } from "@/lib/workspace-members";

const field = "w-full rounded-lg border border-line-2 bg-canvas px-3 outline-none transition-colors focus:border-accent/60";

/** A project's settings: how it looks, its name and description, and deleting it; with services,
 *  what roll apps keeps for all of them (notifications, log drains, spending limits). */
export function ProjectSettings({ project, open, onClose, initialTab = "general" }: { project: WorkspaceProject; open: boolean; onClose: () => void; initialTab?: "general" | "apps" }) {
  const [key, setKey] = useState(0);
  const [tab, setTab] = useState<"general" | "apps">(initialTab);
  const apps = project.resources.some((r) => r.kind === "service");
  const shown = apps ? tab : "general";
  return (
    <Dialog
      open={open}
      onClose={onClose}
      onExited={() => {
        setKey((k) => k + 1);
        setTab("general");
      }}
      title="Project settings"
      className={shown === "apps" ? "w-[min(820px,100%)]" : "w-[min(560px,100%)]"}
    >
      {apps && (
        <div className="-mt-1 mb-4 flex gap-1 border-b border-line pb-2" role="tablist" aria-label="Project settings">
          {(["general", "apps"] as const).map((t) => (
            <button
              key={t}
              id={`project-tab-${t}`}
              role="tab"
              aria-selected={shown === t}
              aria-controls="project-tabpanel"
              tabIndex={shown === t ? 0 : -1}
              onClick={() => setTab(t)}
              onKeyDown={(e) => {
                if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
                e.preventDefault();
                const next = t === "general" ? "apps" : "general";
                setTab(next);
                document.getElementById(`project-tab-${next}`)?.focus();
              }}
              className={`h-7 rounded-md px-2.5 text-[12px] transition-colors duration-150 ${shown === t ? "bg-fg/[0.07] text-fg" : "text-muted hover:bg-fg/[0.04] hover:text-fg"}`}
            >
              {t === "general" ? "General" : "Services"}
            </button>
          ))}
        </div>
      )}
      <div id="project-tabpanel" role={apps ? "tabpanel" : undefined} aria-labelledby={apps ? `project-tab-${shown}` : undefined}>
        {shown === "apps" ? <ProjectApps key={key} project={project.id} projectName={project.name} /> : <Form key={key} project={project} onDone={onClose} />}
      </div>
    </Dialog>
  );
}

function Form({ project, onDone }: { project: WorkspaceProject; onDone: () => void }) {
  const navigate = useNavigate();
  const [icon, setIcon] = useState<WorkspaceIcon | null>(project.icon);
  const [name, setName] = useState(project.name);
  const [description, setDescription] = useState(project.description);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState("");
  // What roll secrets would lose with it, as its refusal would say (never a dry-run delete):
  // unknown to someone who may not read the project's secrets.
  const [deletion, setDeletion] = useState<Deletion | null>(null);
  // Apps deleted in the last days, which could still be restored: not once their project is gone.
  const [deletedApps, setDeletedApps] = useState(0);
  useEffect(() => {
    let live = true;
    secretsApi(project.id)
      .overview()
      .then(
        (o) => live && setDeletion(o.deletion),
        () => live && setDeletion(null),
      );
    appsApi.deletedServices(project.id).then(
      (all) => live && setDeletedApps(all.length),
      () => live && setDeletedApps(0),
    );
    return () => {
      live = false;
    };
  }, [project.id]);

  const changed = name !== project.name || description !== project.description || JSON.stringify(icon) !== JSON.stringify(project.icon);
  const valid = PROJECT_NAME.test(name);

  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      await workspace.update(project.id, {
        ...(name !== project.name && { name }),
        ...(description !== project.description && { description }),
        ...(JSON.stringify(icon) !== JSON.stringify(project.icon) && { icon }),
      });
      onDone();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  // What the caller's role there allows (roll-auth's roles): admins and owners rename it, only an
  // owner deletes it, and the operator (no role) does both. The rest read it.
  const edits = manages(project.role);
  const deletes = project.role === undefined || project.role === "owner";
  return (
    <div className="space-y-4">
      {!edits && <p className="rounded-lg border border-line px-3 py-2 text-[12px] text-muted">Your role here is {project.role}: its admins change its name, look and place, and its owners delete it.</p>}
      <fieldset disabled={!edits} className="contents">
      <form
        className="space-y-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (changed && valid && !busy) void save();
        }}
      >
        <IconEditor project={{ id: project.id, name }} value={icon} onChange={setIcon} />
        <label className="block">
          <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Name</span>
          <input value={name} onChange={(e) => setName(e.target.value.toLowerCase())} className={`${field} h-9 font-mono text-[13px]`} />
          {!valid && <span className="mt-1 block text-[11px] text-danger">Lowercase letters, digits and dashes, not starting or ending with one.</span>}
        </label>
        <label className="block">
          <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Description</span>
          <textarea value={description} maxLength={DESCRIPTION_MAX} rows={2} onChange={(e) => setDescription(e.target.value)} className={`${field} resize-none py-2 text-[12.5px]`} />
        </label>
        {error && <p className="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">{error}</p>}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={onDone} className="h-8 rounded-lg px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
            Cancel
          </button>
          <button type="submit" disabled={!changed || !valid || busy} className="h-8 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
            {busy ? "Saving…" : "Save"}
          </button>
        </div>
      </form>
      </fieldset>

      {edits && <MoveToOrg project={project} />}

      {deletes && (
      <div className="rounded-xl border border-danger/30 p-3">
        <div className="text-[12.5px] font-medium">Delete this project</div>
        <p className="mt-0.5 text-[11.5px] text-subtle">Its databases, apps and buckets have to be deleted or moved first. Its repositories stay. {appsGoing(deletedApps)} {secretsGoing(deletion)}</p>
        <div className="mt-2.5 flex gap-2">
          <input value={confirm} onChange={(e) => setConfirm(e.target.value)} placeholder={project.name} aria-label="Type the project's name to delete it" className={`${field} h-8 flex-1 font-mono text-[12px]`} />
          <button
            disabled={confirm !== project.name || busy}
            onClick={() => workspace.removeProject(project.id, confirm).then(() => navigate({ href: "/dashboard" }), (e) => setError(e instanceof Error ? e.message : String(e)))}
            className="h-8 rounded-lg border border-danger/50 px-3 text-[12px] text-danger transition-colors hover:bg-danger/10 disabled:opacity-40"
          >
            Delete
          </button>
        </div>
      </div>
      )}
    </div>
  );
}

/**
 * Where the project lives (docs/orgs.md, "Transfer"). A person's own moves into an org they own or
 * administer: its members and homes stay, and the org's members get its base role. An org's moves
 * out to the owner or admin who takes it: they own it from then on, and the org's members keep
 * only what they were given on the project itself. The API asks the same either way.
 */
function MoveToOrg({ project }: { project: WorkspaceProject }) {
  const orgs = useOrgs();
  const session = useSession();
  const into = orgs.orgs.filter((o) => managesOrg(o.role) && o.id !== project.owner);
  const from = project.owner?.startsWith("org_") ? orgs.orgs.find((o) => o.id === project.owner) : undefined;
  const [to, setTo] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Its repositories on roll under the namespace it leaves go with it, unless the person says no.
  const [withRepos, setWithRepos] = useState(true);
  const reposUnder = (owner: string) => project.resources.filter((r) => r.kind === "repo" && r.ref.split("/")[0] === owner);
  // Who reaches the project changes either way (docs/orgs.md, "Transfer"): asked first. Then each
  // repository moves (`owner` → `into`), and the canvas holds it by its new name where it was.
  const move = async (question: string, action: string, go: () => Promise<unknown>, scope: Scope, repos: { owner: string; into: string }) => {
    if (!(await confirmAction(question, { action, danger: false }))) return;
    setBusy(true);
    setError(null);
    try {
      await go();
      const stuck: string[] = [];
      for (const r of withRepos ? reposUnder(repos.owner) : []) {
        try {
          const moved = await codeApi.transferRepo(r.ref, repos.into);
          if (moved.full_name !== r.ref) {
            await workspaceApi.place(project.id, "repo", moved.full_name, r.x, r.y);
            await workspaceApi.unplace(project.id, "repo", r.ref);
          }
        } catch (e) {
          stuck.push(`${r.ref} (${e instanceof Error ? e.message : String(e)})`);
        }
      }
      await loadWorkspace();
      setScope(scope);
      if (stuck.length) setError(`The project moved, but not ${stuck.join(", ")}: move ${stuck.length === 1 ? "it" : "them"} from the repository's settings.`);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
    setBusy(false);
  };
  /** The repositories that would move, and a way to keep them where they are. */
  const repoChoice = (owner: string, into: string) => {
    const repos = reposUnder(owner);
    if (!repos.length) return null;
    return (
      <label className="mt-2 flex items-start gap-2 text-[11.5px] text-muted">
        <input type="checkbox" checked={withRepos} onChange={(e) => setWithRepos(e.target.checked)} className="mt-0.5 accent-[var(--accent)]" />
        <span className="min-w-0">
          Move {repos.length === 1 ? "its repository" : `its ${repos.length} repositories`} too:{" "}
          <span className="font-mono text-fg">{repos.map((r) => r.ref).join(", ")}</span> → <span className="font-mono text-fg">{into}/…</span>
          <span className="block text-subtle">Old addresses keep working: they redirect.</span>
        </span>
      </label>
    );
  };
  const button = "h-8 shrink-0 rounded-lg border border-line-2 px-3 text-[12px] transition-colors hover:border-line-3 disabled:opacity-40";

  if (from) {
    // Out of an org: only someone who runs it, and only to themselves (a session's person).
    if (!managesOrg(from.role) || session.status !== "signed_in") return null;
    return (
      <div className="rounded-xl border border-line-2 p-3">
        <div className="text-[12.5px] font-medium">Move out of {from.display_name || from.name}</div>
        <p className="mt-0.5 text-[11.5px] text-subtle">
          It becomes yours ({session.user.handle}): you own it, its own members and canvas stay, and {from.name}&apos;s members keep only what they were given here. What it uses from then on is on your bill.
        </p>
        {repoChoice(from.name, session.user.handle)}
        <div className="mt-2.5 flex justify-end">
          <button type="button" disabled={busy} onClick={() =>
              void move(
                `Move ${project.name} out of ${from.display_name || from.name}? It becomes yours. ${from.name}'s members who reach it only through the organisation lose it, and their leases and tokens confined to it end.`,
                "Move to me",
                () => orgsApi.takeProject(project.id),
                "personal",
                { owner: from.name, into: session.user.handle },
              )
            } className={button}>
            {busy ? "Moving…" : "Move to me"}
          </button>
        </div>
        {error && <p className="mt-2 text-[11.5px] text-danger">{error}</p>}
      </div>
    );
  }
  if (project.owner?.startsWith("org_") || !into.length) return null;
  const target = into.find((o) => o.id === to) ?? into[0];
  return (
    <div className="rounded-xl border border-line-2 p-3">
      <div className="text-[12.5px] font-medium">Move to an organisation</div>
      <p className="mt-0.5 text-[11.5px] text-subtle">
        Its members and canvas stay; {target.name}&apos;s members get its base role ({target.base_project_role}) here, and what it uses from then on is on {target.name}&apos;s bill.
      </p>
      {session.status === "signed_in" && repoChoice(session.user.handle, target.name)}
      <div className="mt-2.5 flex gap-2">
        <Select
          label="Organisation"
          value={target.id}
          onChange={setTo}
          options={into.map((o) => ({ value: o.id, label: o.display_name || o.name, hint: o.display_name && o.display_name !== o.name ? o.name : undefined, icon: <Portrait name={o.name} size={16} org /> }))}
          className="h-8 min-w-0 flex-1 text-[12.5px]"
        />
        <button type="button" disabled={busy} onClick={() =>
            void move(
              `Move ${project.name} to ${target.display_name || target.name}? Every member of ${target.name} gets its base role (${target.base_project_role}) here, and it belongs to the organisation from then on.`,
              "Move",
              () => orgsApi.transferProject(project.id, target.id),
              target.id as Scope,
              { owner: session.status === "signed_in" ? session.user.handle : "", into: target.name },
            )
          } className={button}>
          {busy ? "Moving…" : "Move"}
        </button>
      </div>
      {error && <p className="mt-2 text-[11.5px] text-danger">{error}</p>}
    </div>
  );
}

/** What the delete says about apps that are deleted already and could still be restored. */
function appsGoing(n: number): string {
  if (n === 0) return "";
  return `${n === 1 ? "1 deleted app" : `${n} deleted apps`} can't be brought back afterwards.`;
}

/** What the delete says about roll secrets: exactly what goes and for how long it's recoverable, or neutral words without numbers. */
export function secretsGoing(d: Deletion | null): string {
  if (!d) return "Any secrets it holds, their history and encryption keys go too; an admin of them can restore them for a while.";
  if (!d.holds) return "It holds no secrets.";
  const days = d.window_days === 1 ? "1 day" : `${d.window_days} days`;
  return `This project's secrets go too (${d.holds}), with their history and encryption keys. They can be restored for ${days}.`;
}
