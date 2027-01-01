import { Plus, Users } from "lucide-react";
import { useState } from "react";
import { useSession } from "@/lib/accounts-session";
import { errorText, inWords } from "@/lib/error-text";
import { manages } from "@/lib/workspace-members";
import { workspaceApi, type PlacedResource, type ShareAccess, type SharedTo, type WorkspaceProject } from "@/lib/workspace-api";
import { workspace } from "@/lib/workspace-store";
import { Select } from "../agents/ui/select";
import { confirmAction } from "../confirm-dialog";
import { MakeDialog } from "./make-dialog";
import { FootButton, Group, MakeHead, PickFoot, PickRow, SearchField } from "./pick-row";
import { ProjectIcon } from "./project-icon";

const MEANS: { value: ShareAccess; label: string }[] = [
  { value: "view", label: "Can see it" },
  { value: "use", label: "Can use it" },
];
/** From as many projects on there's a field to find one. */
const FIND_FROM = 8;
const called = (o: SharedTo["org"]) => (o ? o.display_name || o.name : undefined);
/** By whose they are, the person's own first. */
function byOwner(projects: readonly WorkspaceProject[], me: string | undefined) {
  const all = new Map<string, WorkspaceProject[]>();
  for (const p of [...projects].sort((a, b) => Number(!!a.org) - Number(!!b.org))) {
    const whose = called(p.org) ?? (!p.owner || p.owner === me ? "Yours" : "Other people's");
    all.set(whose, [...(all.get(whose) ?? []), p]);
  }
  return [...all];
}

/** One thing of a project with another project, and where it's shared by now. */
export function ShareThing({ project, of, name, projects, open, onClose, whole }: { project: WorkspaceProject; of: PlacedResource; name: string; projects: readonly WorkspaceProject[]; open: boolean; onClose: () => void; /** Opens who's in the project, to share all of it. */ whole: () => void }) {
  const [find, setFind] = useState("");
  const [busy, setBusy] = useState("");
  const [wrong, setWrong] = useState("");
  // An app runs with its project's secrets, so nobody else changes it.
  const app = of.kind === "service";
  const on = of.shared_to ?? [];
  const could = projects.filter((p) => p.id !== project.id && manages(p.role) && !on.some((s) => s.project === p.id));
  const shown = could.filter((p) => `${p.name} ${called(p.org) ?? ""}`.toLowerCase().includes(find.trim().toLowerCase()));
  const act = async (to: string, run: () => Promise<unknown>) => {
    setBusy(to);
    setWrong("");
    try {
      await run();
      await workspace.reread(project.id);
    } catch (e) {
      setWrong(inWords(errorText(e)));
    } finally {
      setBusy("");
    }
  };
  const share = (to: string, access: ShareAccess) => void act(to, () => workspaceApi.shareThing(project.id, of, to, access));
  const stop = async (s: SharedTo) => {
    const keeps = s.access === "use" && !app ? " Whoever copied its password can still connect with it, until you change it." : "";
    if (await confirmAction(`Stop sharing ${name} with ${s.name}? Its people are out at once.${keeps}`, { action: "Stop sharing" })) await act(s.project, () => workspaceApi.unshareThing(project.id, of, s.project));
  };
  const session = useSession();
  const groups = byOwner(shown, session.status === "signed_in" ? session.user.id : undefined);
  return (
    <MakeDialog open={open} label={`Share ${name}`} width={460} onClose={onClose}>
      <MakeHead title={`Share ${name}`} sub="Live, not a copy. It stays yours, and you go on paying for it." onClose={onClose} />
      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
        {on.length > 0 && (
          <>
            <Group>Shared with</Group>
            <ul>
              {on.map((s) => {
                const p = projects.find((x) => x.id === s.project);
                return (
                  <li key={s.project} className="flex min-h-11 items-center gap-2.5 px-2 text-[13px]">
                    <ProjectIcon project={p ?? { id: s.project, name: s.name, icon: null }} />
                    <span className="min-w-0 flex-1 leading-tight">
                      <span className="block truncate">{s.name}</span>
                      {s.org && <span className="block truncate text-[11.5px] text-subtle">{called(s.org)}</span>}
                    </span>
                    {app ? <span className="text-[12px] text-muted">Can see it</span> : <Select value={s.access} onChange={(access) => share(s.project, access)} options={MEANS} label={`What ${s.name} may do with it`} variant="ghost" disabled={busy === s.project} />}
                    <button type="button" disabled={busy === s.project} onClick={() => void stop(s)} className="h-7 rounded-md px-2 text-[12px] text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg disabled:opacity-50">
                      Stop
                    </button>
                  </li>
                );
              })}
            </ul>
            <p className="px-2 pt-1 pb-2 text-[11.5px] leading-snug text-subtle">
              {app ? "They see how it runs and its logs. Changing it stays with your project, as it runs with your secrets." : "Who can use it reads and changes what's in it, and sees its password, as far as their role in their project goes. Only you delete it or change its settings."}
            </p>
          </>
        )}
        {wrong && (
          <p role="alert" className="px-2 py-1.5 text-[12px] text-danger">
            {wrong}
          </p>
        )}
        {could.length >= FIND_FROM && (
          <div className="-mx-1 pt-1">
            <SearchField value={find} onChange={setFind} onEnter={() => shown[0] && share(shown[0].id, "view")} placeholder="Find a project" label="Find a project" />
          </div>
        )}
        {groups.map(([whose, theirs]) => (
          <div key={whose}>
            <Group>{whose}</Group>
            {theirs.map((p) => (
              <PickRow key={p.id} mark={<ProjectIcon project={p} />} title={p.name} note={<Plus className="size-3.5" strokeWidth={1.5} />} action="Share" busy={busy === p.id} disabled={!!busy} onClick={() => share(p.id, "view")} />
            ))}
          </div>
        ))}
        {!could.length && !on.length && <p className="px-2 py-4 text-[12.5px] leading-relaxed text-muted">It goes on the canvas of another project you run: one of yours, or one where you&apos;re an admin. There is none yet.</p>}
      </div>
      <PickFoot>
        <FootButton
          icon={<Users strokeWidth={1.5} />}
          onClick={() => {
            onClose();
            whole();
          }}
        >
          Share all of {project.name} instead
        </FootButton>
      </PickFoot>
    </MakeDialog>
  );
}
