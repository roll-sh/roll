import { Building2, Check, Lock, Plus, X } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { forgetDrafts, useDraft } from "@/lib/drafts";
import { hostLabel } from "@/lib/hosts";
import { useSiteHost } from "@/lib/site";
import { addRepo, needsOwner, pickKey, pickName, type RepoPick } from "@/lib/project-repos";
import { DESCRIPTION_MAX, PROJECT_NAME, type ResourceKind, type WorkspaceIcon, type WorkspaceProject } from "@/lib/workspace-api";
import { CREATABLE, freeSpot, KIND_BLURB, KIND_LABEL, suggestName } from "@/lib/workspace-resources";
import { useWorkspace, workspace } from "@/lib/workspace-store";
import { useSession } from "@/lib/accounts-session";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { addOrg, projectInScope, setScope, useOrgs, type Scope } from "@/lib/org-scope";
import { validOwnerName } from "@/lib/code-api";
import { NameHint, useOwnerName } from "../code/names";
import { Dialog } from "../agents/ui/dialog";
import { Select } from "../agents/ui/select";
import { Portrait } from "../repo/avatar";
import { KindTile } from "./kind";
import { RESUME, resumed, resuming, setNewProjectOpen, useNewProjectOpen } from "./new-project-open";
import { IconEditor } from "./project-icon-editor";
import { RepoMark } from "../code/host-mark";
import { OwnerField, RepoPicker, useRepoOwner, type RepoOwner } from "./repo-picker";

/** What was typed before the trip, so the dialog comes back as it was left. */
const DRAFT = "roll:new-project:draft";
function draft(): { name?: string; description?: string } {
  try {
    const kept = sessionStorage.getItem(DRAFT);
    sessionStorage.removeItem(DRAFT);
    return kept ? JSON.parse(kept) : {};
  } catch {
    return {};
  }
}
/**
 * "New project": a name, how it looks, the repositories it's built from (connected from GitHub,
 * another host or a git remote, or made on roll as the project is) and what it starts with (staged on its canvas, made on Deploy).
 */
export function NewProjectDialog() {
  const shown = useNewProjectOpen();
  const [key, setKey] = useState(0);
  return (
    <Dialog
      open={shown}
      onClose={() => setNewProjectOpen(false)}
      onExited={() => setKey((k) => k + 1)}
      title="New project"
      lead="One thing you build: its databases, storage, repositories and agents, on one canvas."
      className="w-[min(560px,100%)]"
    >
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

function Form({ onDone }: { onDone: () => void }) {
  const ws = useWorkspace();
  const navigate = useNavigate();
  const [kept] = useState(() => (resuming() ? draft() : {}));
  // What's typed outlives a close (Escape, a click outside) for the tab's life; a made project forgets it.
  const [name, setName] = useDraft(FORM_DRAFT + "name", () => (typeof kept.name === "string" ? slug(kept.name) : ""));
  const [description, setDescription] = useDraft(FORM_DRAFT + "description", () => (typeof kept.description === "string" ? kept.description.slice(0, DESCRIPTION_MAX) : ""));
  const [icon, setIcon] = useDraft<WorkspaceIcon | null>(FORM_DRAFT + "icon", () => null);
  const [kinds, setKinds] = useDraft<Set<ResourceKind>>(FORM_DRAFT + "kinds", () => new Set());
  const [picks, setPicks] = useDraft<RepoPick[]>(FORM_DRAFT + "picks", () => []);
  const [picking, setPicking] = useState(resumed);
  const at = useRepoOwner();
  // Whose it is (docs/orgs.md): the person's own namespace, an org they own or administer, or a
  // new org made with it, starting from the app's context. Its repositories made here go under the
  // same owner, and its bill is that namespace's (docs/billing.md).
  const orgs = useOrgs();
  const session = useSession();
  const mine = orgs.orgs.filter((o) => managesOrg(o.role));
  const [space, setSpace] = useDraft<Space>(FORM_DRAFT + "space", () => (mine.some((o) => o.id === orgs.scope) ? orgs.scope : "personal"));
  // The org made for it, kept for a retry after a later step fails (a close and reopen too).
  const [madeOrg, setMadeOrg] = useDraft<Org | null>(FORM_DRAFT + "madeOrg", () => null);
  const [orgName, setOrgName] = useDraft(FORM_DRAFT + "orgName", () => "");
  const orgStatus = useOwnerName(space === NEW_ORG && !madeOrg ? orgName : "");
  const spaceOrg = madeOrg ?? mine.find((o) => o.id === space) ?? null;
  const pickSpace = (s: Space) => {
    setSpace(s);
    // New repositories go under the same owner, when the person may make them there.
    const name = mine.find((o) => o.id === s)?.name ?? (s === "personal" && session.status === "signed_in" ? session.user.handle : "");
    if (name && at.owners?.some((o) => o.name === name)) at.setOwner(name);
  };
  const newOrg = space === NEW_ORG && !madeOrg;
  // The project, once it's made: a repository that failed after it is tried again, not the project.
  const [made, setMade] = useDraft<WorkspaceProject | null>(FORM_DRAFT + "made", () => null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const offered = CREATABLE.filter((k) => ws.kinds.has(k));
  const clean = name.replace(/-+$/, "");
  const valid = PROJECT_NAME.test(clean);
  const taken = !made && space !== NEW_ORG && ws.projects.some((p) => p.name === clean && projectInScope(p, space));
  const making = picks.some(needsOwner);
  const orgReady = !newOrg || (validOwnerName(orgName) && orgStatus.state === "available");
  // A new org's repositories go under it; otherwise under the owner picked for them.
  const ready = valid && !taken && !busy && orgReady && (!making || space === NEW_ORG || at.ready);

  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    setError(null);
    try {
      // The org first, so the project is made in it (never in the person's own and moved after).
      let org = spaceOrg;
      if (!org && space === NEW_ORG) {
        org = await orgsApi.create(orgName);
        addOrg(org);
        setMadeOrg(org);
      }
      const p = made ?? (await workspace.createProject(clean, { description: description.trim() || undefined, icon, org: org?.id }));
      setMade(p);
      const owner = !making ? "" : space === NEW_ORG && org ? org.name : await at.ensure();
      const spots: { x: number; y: number }[] = [];
      for (const pick of picks) {
        const spot = freeSpot(spots);
        spots.push(spot);
        await addRepo(p.id, pick, owner, spot);
        // On the canvas: a retry after a later one fails leaves it alone.
        setPicks((l) => l.filter((x) => pickKey(x) !== pickKey(pick)));
      }
      const names = new Set([...ws.inventory.values()].map((v) => v.name));
      for (const k of offered.filter((k) => kinds.has(k))) names.add(workspace.stage(p.id, k, suggestName(k, p.name, names)).name);
      // Where it lives is the context it opens in: the org's sidebar, Home and bill.
      setScope(org ? (org.id as Scope) : "personal");
      forgetDrafts(FORM_DRAFT);
      onDone();
      navigate({ href: `/dashboard/projects/${p.id}` });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <form
      className="space-y-4"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <IconEditor project={{ id: "", name: clean || "project" }} value={icon} onChange={setIcon} />

      <label className="block">
        <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Name</span>
        <input
          autoFocus
          value={name}
          disabled={!!made}
          onChange={(e) => setName(slug(e.target.value))}
          placeholder="my-app"
          className="h-9 w-full rounded-lg border border-line-2 bg-canvas px-3 font-mono text-[13px] outline-none transition-colors focus:border-accent/60"
        />
        <span className={`mt-1 block text-[11px] ${taken ? "text-danger" : "text-subtle"}`}>
          {taken ? `${spaceOrg ? spaceOrg.name : "You"} ${spaceOrg ? "has" : "have"} a project named ${clean}.` : "Lowercase letters, digits and dashes."}
        </span>
      </label>

      {session.status === "signed_in" && (
        <OwnerChoice
          handle={session.user.handle}
          mine={mine}
          space={space}
          onPick={pickSpace}
          locked={!!made}
          org={spaceOrg}
          orgName={orgName}
          onOrgName={setOrgName}
          orgStatus={orgStatus}
          newOrg={newOrg}
        />
      )}

      <label className="block">
        <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Description</span>
        <textarea
          value={description}
          maxLength={DESCRIPTION_MAX}
          rows={2}
          onChange={(e) => setDescription(e.target.value)}
          placeholder="What it is, for whoever opens it next (optional)"
          className="w-full resize-none rounded-lg border border-line-2 bg-canvas px-3 py-2 text-[12.5px] outline-none transition-colors focus:border-accent/60"
        />
      </label>

      {ws.kinds.has("repo") && (
        <div>
          <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Repositories</span>
          <div className="overflow-hidden rounded-lg border border-line-2 bg-raised inset-shadow-highlight">
            {picks.map((p) => (
              <Picked
                key={pickKey(p)}
                pick={p}
                owner={space === NEW_ORG ? (madeOrg?.name ?? orgName) : at.name}
                onVisibility={(visibility) => setPicks((l) => l.map((x) => (x === p && x.type === "new" ? { ...x, visibility } : x)))}
                onRemove={() => setPicks((l) => l.filter((x) => x !== p))}
              />
            ))}
            {picking ? (
              // Escape closes the list, not the dialog under it.
              <div
                className={`rise ${picks.length ? "border-t border-line" : ""}`}
                onKeyDown={(e) => {
                  if (e.key !== "Escape") return;
                  e.stopPropagation();
                  setPicking(false);
                }}
              >
                <RepoPicker
                  owner={at.owner}
                  returnTo={`${window.location.pathname}?${RESUME}=project`}
                  onLeave={() => {
                    try {
                      sessionStorage.setItem(DRAFT, JSON.stringify({ name, description }));
                    } catch {
                      // No storage (a private window): the dialog comes back empty.
                    }
                  }}
                  suggest={clean || "my-app"}
                  taken={new Set(picks.map(pickKey))}
                  autoFocus
                  className="h-[232px] bg-canvas"
                  flowClassName="max-h-[min(540px,64vh,calc(100dvh-20rem))] bg-canvas"
                  onPick={(p) => {
                    setPicks((l) => (l.some((x) => pickKey(x) === pickKey(p)) ? l : [...l, p]));
                    setPicking(false);
                  }}
                />
              </div>
            ) : (
              <button
                type="button"
                onClick={() => setPicking(true)}
                className={`flex h-9 w-full items-center gap-2 px-2.5 text-left text-[12.5px] text-muted transition-colors hover:bg-fg/[0.03] hover:text-fg ${picks.length ? "border-t border-line" : ""}`}
              >
                <Plus className="size-3.5" />
                {picks.length ? "Add another" : "Connect a repository from GitHub, GitLab or any git host, or start a new one"}
              </button>
            )}
          </div>
          {making && (space === NEW_ORG ? <UnderNewOrg name={madeOrg?.name ?? orgName} /> : <Under at={at} />)}
          <p className="mt-1.5 text-[11px] text-subtle">Agents work in them and services deploy from them. One on another host stays there: roll mirrors it.</p>
        </div>
      )}

      {offered.length > 0 && (
        <div>
          <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Start with</span>
          <div className="grid grid-cols-2 gap-1.5 sm:grid-cols-3">
            {offered.map((k) => {
              const on = kinds.has(k);
              return (
                <button
                  key={k}
                  type="button"
                  aria-pressed={on}
                  onClick={() => setKinds((s) => (s.has(k) ? new Set([...s].filter((x) => x !== k)) : new Set([...s, k])))}
                  className={`flex items-center gap-2 rounded-lg border px-2 py-1.5 text-left transition-[border-color,background-color] duration-150 ${
                    on ? "border-accent/60 bg-accent/[0.06]" : "border-line-2 bg-raised hover:border-line-3"
                  }`}
                >
                  <KindTile kind={k} size={22} />
                  <span className="min-w-0 flex-1 leading-tight">
                    <span className="block text-[12px] font-medium">{KIND_LABEL[k]}</span>
                    <span className="block text-[10.5px] text-pretty text-subtle">{KIND_BLURB[k]}</span>
                  </span>
                  <Check className={`size-3.5 text-accent transition-opacity duration-150 ${on ? "opacity-100" : "opacity-0"}`} />
                </button>
              );
            })}
          </div>
          <p className="mt-1.5 text-[11px] text-subtle">They wait on the canvas until you deploy. Everything scales to zero when idle.</p>
        </div>
      )}

      {error && <p className="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">{error}</p>}

      {/* Kept at the sheet's foot while its body scrolls: a tall list never buries them (a phone). */}
      <div className="sticky -bottom-5 z-10 -mx-5 -mb-5 flex justify-end gap-2 rounded-b-2xl border-t border-line bg-sheet px-5 py-3">
        <button type="button" onClick={onDone} className="h-8 rounded-lg px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
          Cancel
        </button>
        <button
          type="submit"
          disabled={!ready}
          className="h-8 rounded-lg bg-fg px-3.5 text-[12.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40"
        >
          {busy ? "Creating…" : made ? "Try again" : "Create project"}
        </button>
      </div>
    </form>
  );
}

/** A repository picked for the project: where it's from, what roll will call it, and a way to take it back. */
function Picked({ pick, owner, onVisibility, onRemove }: { pick: RepoPick; owner: string; onVisibility: (v: "public" | "private") => void; onRemove: () => void }) {
  const site = useSiteHost();
  const host = pick.type === "existing" ? pick.repo.source : pick.type === "github" ? "github" : pick.type === "host" ? pick.connection.kind : pick.type === "git" ? "git" : "native";
  const locked = pick.type === "github" || pick.type === "host" ? pick.repo.private : pick.type === "existing" ? pick.repo.visibility === "private" : false;
  const title = pick.type === "existing" ? pick.repo.full_name : pick.type === "github" ? pick.repo.full_name : pick.type === "host" ? pick.repo.path : pickName(pick);
  const sub =
    pick.type === "new"
      ? "New, on roll"
      : pick.type === "github"
        ? `Imported from GitHub · ${pick.repo.default_branch}`
        : pick.type === "host"
          ? `Imported from ${hostLabel(pick.connection)} as ${pick.owner}/${pickName(pick)}`
          : pick.type === "git"
            ? `Imported from ${pick.url.replace(/^https:\/\//, "")}`
            : `On roll · ${pick.repo.default_branch}`;
  return (
    <div className="flex items-center gap-2.5 border-t border-line px-2.5 py-1.5 first:border-t-0">
      <RepoMark host={host} size={22} />
      <span className="min-w-0 flex-1 leading-tight">
        <span className="flex items-center gap-1.5 text-[12.5px] font-medium">
          <span className="truncate">
            {pick.type === "new" || pick.type === "git" ? (
              <>
                {owner && <span className="text-muted">{owner}/</span>}
                {title}
              </>
            ) : (
              title
            )}
          </span>
          {locked && <Lock className="size-3.5 shrink-0 text-subtle" aria-label="private" />}
        </span>
        <span className="block truncate text-[10.5px] text-subtle">{sub}</span>
      </span>
      {pick.type === "new" && (
        <button
          type="button"
          onClick={() => onVisibility(pick.visibility === "private" ? "public" : "private")}
          title={pick.visibility === "private" ? "Only the project's people and tokens read it. Press to make it public." : `Anyone can read it on ${site}. Press to make it private.`}
          className="flex h-6 items-center gap-1 rounded-md border border-line-2 px-1.5 text-[11px] text-muted transition-colors hover:border-line-3 hover:text-fg"
        >
          {pick.visibility === "private" && <Lock className="size-3.5" />}
          {pick.visibility}
        </button>
      )}
      <button type="button" onClick={onRemove} aria-label={`Remove ${title}`} className="grid size-6 shrink-0 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
        <X className="size-3.5" />
      </button>
    </div>
  );
}

/** Who the repositories roll makes are under: asked only when one is being made. */
function Under({ at }: { at: RepoOwner }) {
  return (
    <div className="mt-2 flex items-start gap-2.5">
      <span className="flex h-8 w-28 shrink-0 items-center text-[11.5px] text-subtle">{at.first ? "Your name on roll" : "Made under"}</span>
      <span className="min-w-0 flex-1">
        <OwnerField at={at} newOrg={false} />
      </span>
    </div>
  );
}

/** A new org's project makes its repositories under the org, with it: said, not asked. */
function UnderNewOrg({ name }: { name: string }) {
  return (
    <p className="mt-2 flex items-center gap-2 text-[11.5px] text-subtle">
      <Portrait name={name || "org"} size={14} org />
      Made under <span className="font-mono text-muted">{name || "the new organisation"}</span>, with the project.
    </p>
  );
}

/** The owner select's value: a namespace, or a new org made with the project. */
type Space = Scope | typeof NEW_ORG;
const NEW_ORG = "+new";

/**
 * Whose the project is, always asked and always shown: the person, an org they run, or a new one
 * (named here, checked as it's typed, made when the project is). The line under it says what that
 * means for who reaches it and whose bill it's on.
 */
function OwnerChoice({
  handle,
  mine,
  space,
  onPick,
  locked,
  org,
  orgName,
  onOrgName,
  orgStatus,
  newOrg,
}: {
  handle: string;
  mine: Org[];
  space: Space;
  onPick: (s: Space) => void;
  locked: boolean;
  org: Org | null;
  orgName: string;
  onOrgName: (s: string) => void;
  orgStatus: ReturnType<typeof useOwnerName>;
  newOrg: boolean;
}) {
  const site = useSiteHost();
  return (
    <div className="block">
      <span className="mb-1.5 block text-[11.5px] font-medium text-subtle">Owner</span>
      <Select<Space>
        label="Project owner"
        value={space}
        disabled={locked}
        onChange={onPick}
        options={[
          { value: "personal", label: handle, hint: "you", icon: <Portrait name={handle} size={16} /> },
          ...mine.map((o) => ({ value: o.id as Space, label: o.display_name || o.name, hint: "organisation", icon: <Portrait name={o.name} size={16} org /> })),
          { value: NEW_ORG, label: "New organisation…", icon: <Building2 className="size-4 text-muted" strokeWidth={1.5} /> },
        ]}
        className="h-9"
      />
      {newOrg && (
        <div className="rise mt-2 flex items-start gap-2">
          <Portrait name={orgName || "org"} size={32} org />
          <span className="min-w-0 flex-1">
            <input
              autoFocus
              value={orgName}
              onChange={(e) => onOrgName(e.target.value.toLowerCase().replace(/\s+/g, "-"))}
              placeholder="acme"
              spellCheck={false}
              autoComplete="off"
              aria-label="Organisation name"
              className="h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12.5px] outline-none placeholder:text-subtle focus:border-accent/60"
            />
            <span className="mt-1 block">{orgName ? <NameHint status={orgStatus} available={`${site}/${orgName} is free`} /> : <span className="block h-4" />}</span>
          </span>
        </div>
      )}
      <span className="mt-1 block text-[11px] text-pretty text-subtle">
        {newOrg
          ? "A new organisation you own, made with the project: the project, its new repositories and its bill are the organisation's. Invite people from its settings."
          : org
            ? `${org.display_name || org.name}'s: its members get the base role (${org.base_project_role}) here, and it's on the organisation's bill.`
            : "Yours: only you and the people you invite, on your own bill. Move it to an organisation any time from its settings."}
      </span>
    </div>
  );
}
