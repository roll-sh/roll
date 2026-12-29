import { Building2, Check } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { useState, type CSSProperties } from "react";
import { forgetDrafts, useDraft } from "@/lib/drafts";
import { useSiteHost } from "@/lib/site";
import { PROJECT_NAME, type ResourceKind } from "@/lib/workspace-api";
import { CREATABLE, KIND_BLURB, KIND_LABEL, suggestName } from "@/lib/workspace-resources";
import { madeHere } from "@/lib/desks";
import { useWorkspace, workspace } from "@/lib/workspace-store";
import { useSession } from "@/lib/accounts-session";
import { managesOrg, orgsApi, type BaseProjectRole, type Org } from "@/lib/orgs-api";
import { addOrg, projectInScope, useOrgs, type Scope } from "@/lib/org-scope";
import { validOwnerName } from "@/lib/code-api";
import { NameHint, useOwnerName } from "../code/names";
import { Dialog } from "../agents/ui/dialog";
import { Select } from "../agents/ui/select";
import { Portrait } from "../repo/avatar";
import { Face } from "../resource/face";
import { setNewProjectOpen, useNewProjectOpen } from "./new-project-open";
import { refusalOf } from "../resource/service/words";

/** "New project": its name, what it starts with, and whose it is. How it looks and what it's about are in its settings. */
export function NewProjectDialog() {
  const shown = useNewProjectOpen();
  const [key, setKey] = useState(0);
  return (
    <Dialog open={shown} onClose={() => setNewProjectOpen(false)} onExited={() => setKey((k) => k + 1)} title="New project">
      <Form key={key} onDone={() => setNewProjectOpen(false)} />
    </Dialog>
  );
}

const slug = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+/, "")
    .slice(0, 48);

const FORM_DRAFT = "new-project:";

/** The owner select's value: a namespace, or a new org made with the project. */
type Space = Scope | typeof NEW_ORG;
const NEW_ORG = "+new";

/** As Add names them. */
const NAMES: Partial<Record<ResourceKind, string>> = { service: "Your code", queue: "Queue" };

/** Who else opens an organisation's project, by the role its members have on every one. */
const OPENS: Record<BaseProjectRole, (org: string) => string> = {
  none: (org) => `Only ${org}'s admins and the people you invite can open it.`,
  viewer: (org) => `Everyone in ${org} can look at it.`,
  developer: (org) => `Everyone in ${org} can build in it.`,
  admin: (org) => `Everyone in ${org} can change everything in it.`,
};

function Form({ onDone }: { onDone: () => void }) {
  const ws = useWorkspace();
  const navigate = useNavigate();
  const site = useSiteHost();
  // What's typed outlives a close (Escape, a click outside) for the tab's life; a made project forgets it.
  const [name, setName] = useDraft(FORM_DRAFT + "name", () => "");
  const [kinds, setKinds] = useDraft<Set<ResourceKind>>(FORM_DRAFT + "kinds", () => new Set());
  // Whose it is (docs/orgs.md): the person's own namespace, an org they own or administer, or a new
  // org made with it, starting from the app's context. Its bill is that namespace's (docs/billing.md).
  const orgs = useOrgs();
  const session = useSession();
  const mine = orgs.orgs.filter((o) => managesOrg(o.role));
  const here: Space = mine.some((o) => o.id === orgs.scope) ? orgs.scope : "personal";
  const [space, setSpace] = useDraft<Space>(FORM_DRAFT + "space", () => here);
  // The org made for it, kept for a retry when the project then fails (a close and reopen too).
  const [madeOrg, setMadeOrg] = useDraft<Org | null>(FORM_DRAFT + "madeOrg", () => null);
  const [orgName, setOrgName] = useDraft(FORM_DRAFT + "orgName", () => "");
  const naming = space === NEW_ORG && !madeOrg;
  const orgStatus = useOwnerName(naming ? orgName : "");
  const org = space === NEW_ORG ? madeOrg : (mine.find((o) => o.id === space) ?? null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Code comes from a repository, so without apps it's still a card of its own.
  const code = ws.kinds.has("service") ? "service" : ws.kinds.has("repo") ? "repo" : undefined;
  const offered = CREATABLE.filter((k) => (k === "service" ? code : ws.kinds.has(k)));
  const clean = name.replace(/-+$/, "");
  const taken = space !== NEW_ORG && ws.projects.some((p) => p.name === clean && projectInScope(p, space));
  const ready = PROJECT_NAME.test(clean) && !taken && !busy && (!naming || (validOwnerName(orgName) && orgStatus.state === "available"));

  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      // The org first, so the project is made in it (never in the person's own and moved after).
      let owner = org;
      if (naming) {
        owner = await orgsApi.create(orgName);
        addOrg(owner);
        setMadeOrg(owner);
      }
      const p = await workspace.createProject(clean, { org: owner?.id });
      const names = new Set([...ws.inventory.values()].map((v) => v.name));
      // Made at once, as on the canvas: one that fails says so on its card.
      for (const k of offered.filter((k) => k !== "service" && kinds.has(k))) names.add(workspace.stage(p.id, k, suggestName(k, p.name, names)).name);
      void workspace.deploy(p.id);
      // On the desk it's made from, or on its org's.
      madeHere("projects", p.id, owner ? (owner.id as Scope) : "personal");
      forgetDrafts(FORM_DRAFT);
      onDone();
      // Which code is Add's to ask: it has the repositories, a link, an image and a folder.
      navigate({ href: `/dashboard/projects/${p.id}${code && kinds.has("service") ? `?add=${code}` : ""}` });
    } catch (e) {
      setError(refusalOf(e));
      setBusy(false);
    }
  };

  const orgTitle = org ? org.display_name || org.name : "";
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <div className="mb-1 flex h-7 items-center justify-between gap-4 text-[12px] text-subtle">
        <label htmlFor="new-project-name">Name</label>
        {session.status === "signed_in" && (
          <span className="-mr-1.5 flex min-w-0 items-center gap-0.5">
            <span className="shrink-0">in</span>
            <Select<Space>
              label="Project owner"
              variant="ghost"
              value={space}
              disabled={busy}
              onChange={setSpace}
              icon={naming ? <Building2 className="size-3.5" strokeWidth={1.5} /> : <Portrait name={org?.name ?? session.user.handle} size={14} org={!!org} />}
              options={[
                { value: "personal", label: session.user.handle, hint: "you", icon: <Portrait name={session.user.handle} size={16} /> },
                ...mine.map((o) => ({ value: o.id as Space, label: o.display_name || o.name, hint: "organisation", icon: <Portrait name={o.name} size={16} org /> })),
                { value: NEW_ORG, label: "New organisation", icon: <Building2 className="size-4 text-muted" strokeWidth={1.5} /> },
              ]}
              className="min-w-0"
            />
          </span>
        )}
      </div>
      <input
        id="new-project-name"
        autoFocus
        aria-invalid={taken || undefined}
        aria-describedby={taken ? "new-project-taken" : undefined}
        value={name}
        onChange={(e) => setName(slug(e.target.value))}
        placeholder="my-app"
        spellCheck={false}
        autoComplete="off"
        className="h-10 w-full rounded-lg border border-line-2 bg-canvas px-3 font-mono text-[14px] outline-none transition-colors placeholder:text-subtle focus:border-accent/60 max-sm:h-11 max-sm:text-[16px]"
      />
      {taken && (
        <p id="new-project-taken" role="alert" className="mt-1.5 text-[12px] text-danger">
          {org ? `${orgTitle} has` : "You have"} a project named {clean}.
        </p>
      )}

      {offered.length > 0 && (
        <fieldset className="mt-5">
          <legend className="mb-1.5 text-[12px] text-subtle">Start with</legend>
          <div className="-mx-1.5 grid grid-cols-3 gap-1 sm:grid-cols-(--columns)" style={{ "--columns": `repeat(${offered.length === 8 ? 4 : Math.min(5, Math.max(offered.length, 4))}, 1fr)` } as CSSProperties}>
            {offered.map((k) => {
              const on = kinds.has(k);
              return (
                <button
                  key={k}
                  type="button"
                  aria-pressed={on}
                  title={KIND_BLURB[k === "service" && code ? code : k]}
                  onClick={() => setKinds((s) => (s.has(k) ? new Set([...s].filter((x) => x !== k)) : new Set([...s, k])))}
                  className={`relative flex h-[78px] flex-col items-center justify-center gap-[9px] rounded-[10px] text-[13px] whitespace-nowrap transition-colors duration-150 ${
                    on ? "bg-accent/[0.08] text-fg shadow-[inset_0_0_0_1px_var(--accent)]" : "text-muted hover:bg-fg/[0.04] hover:text-fg"
                  }`}
                >
                  <Face kind={k} size={24} />
                  {NAMES[k] ?? KIND_LABEL[k]}
                  <Check className={`absolute top-1.5 right-1.5 size-3.5 text-accent transition-opacity duration-150 ${on ? "opacity-100" : "opacity-0"}`} />
                </button>
              );
            })}
          </div>
        </fieldset>
      )}

      {naming && (
        <div className="rise mt-4 flex items-start gap-2.5">
          <Portrait name={orgName || "org"} size={36} org />
          <span className="min-w-0 flex-1">
            <input
              autoFocus
              value={orgName}
              onChange={(e) => setOrgName(e.target.value.toLowerCase().replace(/\s+/g, "-"))}
              placeholder="acme"
              spellCheck={false}
              autoComplete="off"
              aria-label="Organisation name"
              className="h-9 w-full rounded-lg border border-line-2 bg-canvas px-3 font-mono text-[13px] outline-none transition-colors placeholder:text-subtle focus:border-accent/60 max-sm:h-11 max-sm:text-[16px]"
            />
            <span className="mt-1.5 block">
              {orgName ? <NameHint status={orgStatus} available={`${site}/${orgName} is free`} /> : <span className="block h-4 text-[11px] text-subtle">The new organisation owns the project and pays for it.</span>}
            </span>
          </span>
        </div>
      )}
      {/* Who opens it, always for an organisation's. Who pays, only where that isn't who pays where they are now. */}
      {(org || (space === "personal" && space !== here)) && (
        <p className="rise mt-4 text-[12px] text-pretty text-subtle">
          {org ? OPENS[org.base_project_role](orgTitle) : "Only you and the people you invite can open it."}
          {space !== here && ` ${org ? `${orgTitle} pays` : "You pay"} for it.`}
        </p>
      )}
      {error && (
        <p role="alert" className="mt-4 text-[12.5px] text-danger">
          {error}
        </p>
      )}

      {/* Kept at the sheet's foot while its body scrolls: a phone's keyboard never buries it. */}
      <div className="sticky -bottom-5 z-10 -mx-5 mt-5 -mb-5 flex justify-end rounded-b-2xl border-t border-line bg-sheet px-5 py-3">
        <button type="submit" disabled={!ready} className="h-8 shrink-0 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40 max-sm:h-10">
          {busy ? "Creating…" : error ? "Try again" : "Create project"}
        </button>
      </div>
    </form>
  );
}
