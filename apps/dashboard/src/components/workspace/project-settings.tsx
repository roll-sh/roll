import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { secretsApi, type Deletion } from "@/lib/secrets-api";
import { DESCRIPTION_MAX, PROJECT_NAME, type WorkspaceIcon, type WorkspaceProject } from "@/lib/workspace-api";
import { loadWorkspace, workspace } from "@/lib/workspace-store";
import { managesOrg, orgsApi } from "@/lib/orgs-api";
import { setScope, useOrgs, type Scope } from "@/lib/org-scope";
import { Dialog } from "../agents/ui/dialog";
import { ProjectApps } from "../apps/project-apps";
import { IconEditor } from "./project-icon";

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
  useEffect(() => {
    let live = true;
    secretsApi(project.id)
      .overview()
      .then(
        (o) => live && setDeletion(o.deletion),
        () => live && setDeletion(null),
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

  return (
    <div className="space-y-4">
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

      <MoveToOrg project={project} />

      <div className="rounded-xl border border-danger/30 p-3">
        <div className="text-[12.5px] font-medium">Delete this project</div>
        <p className="mt-0.5 text-[11.5px] text-subtle">Its databases, buckets, streams and repositories stay. {secretsGoing(deletion)}</p>
        <div className="mt-2.5 flex gap-2">
          <input value={confirm} onChange={(e) => setConfirm(e.target.value)} placeholder={project.name} aria-label="Type the project's name to delete it" className={`${field} h-8 flex-1 font-mono text-[12px]`} />
          <button
            disabled={confirm !== project.name || busy}
            onClick={() => workspace.removeProject(project.id, confirm).then(() => navigate({ href: "/app" }), (e) => setError(e instanceof Error ? e.message : String(e)))}
            className="h-8 rounded-lg border border-danger/50 px-3 text-[12px] text-danger transition-colors hover:bg-danger/10 disabled:opacity-40"
          >
            Delete
          </button>
        </div>
      </div>
    </div>
  );
}

/**
 * Moving a project into an org the person owns or administers (docs/orgs.md): its members and
 * homes stay, the namespace changes, and the org's members get its base role. Only out of a
 * person's namespace (moving one out of an org isn't built), and only when there's an org to take it.
 */
function MoveToOrg({ project }: { project: WorkspaceProject }) {
  const orgs = useOrgs();
  const into = orgs.orgs.filter((o) => managesOrg(o.role) && o.id !== project.owner);
  const [to, setTo] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (project.owner?.startsWith("org_") || !into.length) return null;
  const target = into.find((o) => o.id === to) ?? into[0];
  return (
    <div className="rounded-xl border border-line-2 p-3">
      <div className="text-[12.5px] font-medium">Move to an organisation</div>
      <p className="mt-0.5 text-[11.5px] text-subtle">
        Its members and canvas stay; {target.name}&apos;s members get its base role ({target.base_project_role}) here.
      </p>
      <div className="mt-2.5 flex gap-2">
        <select value={target.id} onChange={(e) => setTo(e.target.value)} aria-label="Organisation" className={`${field} h-8 flex-1 text-[12.5px]`}>
          {into.map((o) => (
            <option key={o.id} value={o.id}>
              {o.display_name || o.name}
            </option>
          ))}
        </select>
        <button
          type="button"
          disabled={busy}
          onClick={async () => {
            setBusy(true);
            setError(null);
            try {
              await orgsApi.transferProject(project.id, target.id);
              await loadWorkspace();
              setScope(target.id as Scope);
            } catch (e) {
              setError(e instanceof Error ? e.message : String(e));
            }
            setBusy(false);
          }}
          className="h-8 rounded-lg border border-line-2 px-3 text-[12px] transition-colors hover:border-line-3 disabled:opacity-40"
        >
          {busy ? "Moving…" : "Move"}
        </button>
      </div>
      {error && <p className="mt-2 text-[11.5px] text-danger">{error}</p>}
    </div>
  );
}

/** What the delete says about roll secrets: exactly what goes and for how long it's recoverable, or neutral words without numbers. */
export function secretsGoing(d: Deletion | null): string {
  if (!d) return "Any secrets it holds, their history and encryption keys go too; an admin of them can restore them for a while.";
  if (!d.holds) return "It holds no secrets.";
  const days = d.window_days === 1 ? "1 day" : `${d.window_days} days`;
  return `This project's secrets go too (${d.holds}), with their history and encryption keys. They can be restored for ${days}.`;
}
