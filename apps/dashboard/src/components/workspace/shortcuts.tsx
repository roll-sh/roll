import { ChevronRight, Pin, PinOff, Plus } from "lucide-react";
import { Suspense, useEffect, useState } from "react";
import { Link } from "@/components/link";
import { onDemand } from "@/components/on-demand";
import { useOrgs } from "@/lib/org-scope";
import { isPinned, pin, shownOrgs, unpin, useShortcuts } from "@/lib/shortcuts";
import type { Shortcut, WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { resourceKey } from "@/lib/resource-key";
import { useWorkspace } from "@/lib/workspace-store";
import { useSession } from "@/lib/accounts-session";
import { noticeFailed } from "@/lib/notice";
import { Portrait } from "../repo/avatar";
import { KindTile } from "./kind";
import { ProjectIcon } from "./project-icon";
import { ProjectRow } from "./project-row";

/** The org something lives in, by its name and mark: on a shortcut, a crumb, a card. */
export function LivesIn({ org, className = "" }: { org: { name: string; display_name?: string }; className?: string }) {
  return (
    <span className={`inline-flex min-w-0 items-center gap-1 ${className}`} title={`In ${org.display_name || org.name}: its roles and billing decide`}>
      <Portrait name={org.name} size={12} org />
      <span className="truncate">{org.display_name || org.name}</span>
    </span>
  );
}

/**
 * Pin something of an org's to the person's own view, or take it out again: a signed-in person's
 * own (a token has no view). `compact` is the icon alone, for a page's top bar.
 */
export function PinButton({ kind, refId, compact = false }: { kind: Shortcut["kind"]; refId: string; compact?: boolean }) {
  const session = useSession();
  const s = useShortcuts();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (session.status !== "signed_in" || s.status === "none") return null;
  const on = isPinned(s, kind, refId);
  const label = on ? `Unpin from ${session.user.handle}` : `Pin to ${session.user.handle}`;
  const toggle = async () => {
    setBusy(true);
    setError(null);
    try {
      await (on ? unpin(kind, refId) : pin(kind, refId));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      noticeFailed(on ? "Couldn't unpin it" : "Couldn't pin it", e);
    }
    setBusy(false);
  };
  const Icon = on ? PinOff : Pin;
  return (
    <button
      type="button"
      disabled={busy}
      onClick={() => void toggle()}
      aria-pressed={on}
      aria-label={label}
      title={error ?? `${label}: a shortcut in your own view. It stays the organisation's.`}
      className={
        compact
          ? `grid size-7 place-items-center rounded-md transition-colors disabled:opacity-50 ${on ? "text-fg" : "text-muted hover:bg-fg/[0.05] hover:text-fg"} ${error ? "text-danger" : ""}`
          : `flex h-7 items-center gap-1.5 rounded-md border border-line-2 px-2 text-[12px] transition-colors hover:border-line-3 disabled:opacity-50 ${on ? "text-fg" : "text-muted hover:text-fg"}`
      }
    >
      <Icon className="size-3.5" strokeWidth={1.5} />
      {!compact && (on ? "Pinned" : "Pin to your view")}
    </button>
  );
}

/** The orgs whose projects the person folded in their own view, kept in this browser. */
const FOLDED = "roll.app.folded-orgs";
function useFolded(): [ReadonlySet<string>, (org: string) => void] {
  const [folded, setFolded] = useState<string[]>([]);
  useEffect(() => {
    try {
      const v: unknown = JSON.parse(localStorage.getItem(FOLDED) ?? "[]");
      if (Array.isArray(v)) setFolded(v.filter((x): x is string => typeof x === "string"));
    } catch {
      // Nothing kept: every org is open.
    }
  }, []);
  const toggle = (org: string) =>
    setFolded((f) => {
      const next = f.includes(org) ? f.filter((x) => x !== org) : [...f, org];
      try {
        localStorage.setItem(FOLDED, JSON.stringify(next));
      } catch {
        // Not kept; it still folds on this page.
      }
      return next;
    });
  return [new Set(folded), toggle];
}

/** What shows in the person's own view, with its code (Base UI's) loaded the first time it opens. */
const OwnViewMenu = onDemand(() => import("./own-view-menu").then((m) => m.OwnViewMenu));

/**
 * In the person's own view: what they show there from their orgs, so everything is managed from one
 * place. An org shown whole has all its projects (new ones too) under its name, as their own have
 * rows; then the projects and resources pinned one by one, each with the org it lives in. The "+"
 * picks what shows. Only what they still reach comes back (the API asks on every read).
 */
export function SidebarShortcuts({ pathname }: { pathname: string }) {
  const ws = useWorkspace();
  const orgs = useOrgs();
  const s = useShortcuts([ws.projects, orgs.orgs]);
  const [folded, fold] = useFolded();
  const [menu, setMenu] = useState<Element | null>(null);
  if (orgs.scope !== "personal" || s.status !== "ready" || (!orgs.orgs.length && !s.list.length)) return null;
  const whole = shownOrgs(s.list);
  // A project pinned before its whole org was shown is in the org's list already.
  const single = s.list.filter((x) => x.kind !== "org" && !(x.kind === "project" && whole.has(x.org.id)));
  const shown = s.list.filter((x) => x.kind === "org").sort((a, b) => a.org.name.localeCompare(b.org.name));
  return (
    <section aria-label="From your organisations">
      <div className="mt-4 flex items-center justify-between px-2 pb-1 text-[11px] font-medium text-subtle">
        From your organisations
        <button
          type="button"
          onClick={(e) => setMenu(e.currentTarget)}
          aria-label="Choose what shows here"
          aria-haspopup="menu"
          title="Choose what shows here"
          className="grid size-5 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg"
        >
          <Plus className="size-3.5" />
        </button>
      </div>
      <div className="flex flex-col gap-px">
        {shown.map(({ org }) => (
          <OrgProjects key={org.id} org={org} projects={ws.projects.filter((p) => p.owner === org.id)} open={!folded.has(org.id)} onFold={() => fold(org.id)} pathname={pathname} />
        ))}
        {single.map((x) => (
          <ShortcutRow key={`${x.kind}:${x.ref}`} shortcut={x} project={ws.projects.find((p) => p.id === x.project)} pathname={pathname} />
        ))}
        {!shown.length && !single.length && (
          <button
            type="button"
            onClick={(e) => setMenu(e.currentTarget)}
            aria-haspopup="menu"
            className="rounded-lg border border-dashed border-line-2 px-2 py-2 text-left text-[12px] text-muted transition-colors hover:border-line-3 hover:text-fg"
          >
            Show your organisations&apos; projects here
          </button>
        )}
      </div>
      {menu && (
        <Suspense fallback={null}>
          <OwnViewMenu at={menu} orgs={orgs.orgs} projects={ws.projects} list={s.list} onClose={() => setMenu(null)} />
        </Suspense>
      )}
    </section>
  );
}

/** An org shown whole in the person's own view: its name, which folds it, over its projects. */
function OrgProjects({ org, projects, open, onFold, pathname }: { org: Shortcut["org"]; projects: WorkspaceProject[]; open: boolean; onFold: () => void; pathname: string }) {
  const name = org.display_name || org.name;
  return (
    <div>
      <div className="group/org flex h-7 items-center rounded-md transition-colors hover:bg-fg/[0.03]">
        <button type="button" onClick={onFold} aria-expanded={open} className="flex h-full min-w-0 flex-1 items-center gap-2 px-2 text-left text-[12px] text-muted transition-colors hover:text-fg">
          <Portrait name={org.name} size={16} org />
          <span title={name} className="min-w-0 truncate font-medium">
            {name}
          </span>
          <ChevronRight aria-hidden className={`size-3.5 shrink-0 text-subtle transition-transform duration-200 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
          {!open && <span className="ml-auto font-mono text-[10.5px] text-subtle tabular-nums">{projects.length}</span>}
        </button>
        <Unpin name={name} onClick={() => unpin("org", org.id)} className="group-hover/org:opacity-100" />
      </div>
      <div className={`grid transition-[grid-template-rows] duration-200 ease-out motion-reduce:transition-none ${open ? "grid-rows-[1fr]" : "grid-rows-[0fr]"}`} inert={!open}>
        <div className="flex min-h-0 flex-col gap-px overflow-hidden">
          {projects.map((p) => (
            <ProjectRow key={p.id} project={p} pathname={pathname} />
          ))}
          {!projects.length && <p className="px-2 py-1 text-[11.5px] text-subtle">No projects you can see yet.</p>}
        </div>
      </div>
    </div>
  );
}

/** Take something out of the person's own view, under the pointer: it stays the org's. */
function Unpin({ name, onClick, className }: { name: string; onClick: () => Promise<void>; className: string }) {
  return (
    <button
      type="button"
      onClick={() => void onClick().catch((e) => noticeFailed(`Couldn't unpin ${name}`, e))}
      aria-label={`Unpin ${name}`}
      title="Take it out of your view: it stays in the organisation"
      className={`mr-1 grid size-6 shrink-0 place-items-center rounded-md text-subtle opacity-0 transition-opacity hover:bg-fg/[0.06] hover:text-fg focus-visible:opacity-100 ${className}`}
    >
      <PinOff className="size-3.5" strokeWidth={1.5} />
    </button>
  );
}

function ShortcutRow({ shortcut: x, project, pathname }: { shortcut: Shortcut; project?: WorkspaceProject; pathname: string }) {
  const ws = useWorkspace();
  const view = x.kind === "project" || x.kind === "org" ? undefined : ws.inventory.get(resourceKey({ kind: x.kind, ref: x.ref }));
  const href = x.kind === "project" ? `/dashboard/projects/${x.ref}` : (view?.href ?? `/dashboard/projects/${x.project}`);
  const active = pathname === href;
  const name = x.kind === "project" ? (project?.name ?? x.ref) : (view?.name ?? x.ref);
  return (
    <div className={`group/pin relative flex items-center rounded-lg border transition-colors duration-150 motion-reduce:transition-none ${active ? "border-line-2 bg-raised inset-shadow-highlight" : "border-transparent hover:bg-fg/[0.03]"}`}>
      <Link href={href} className="flex min-w-0 flex-1 items-center gap-2.5 px-2 py-1.5">
        {x.kind === "project" && project ? <ProjectIcon project={project} className="size-6" /> : x.kind === "project" || x.kind === "org" ? <Portrait name={x.org.name} size={24} org /> : <KindTile kind={x.kind} size={24} />}
        <span className="min-w-0 flex-1 leading-tight">
          <span title={name} className="block truncate text-[12.5px] font-medium">
            {name}
          </span>
          <span className="flex items-center gap-1 text-[10.5px] text-subtle group-hover/pin:text-muted">
            <LivesIn org={x.org} />
            {x.kind !== "project" && x.kind !== "org" && (
              <span className="shrink-0">
                · {KIND_LABEL[x.kind]}
                {project ? ` on ${project.name}` : ""}
              </span>
            )}
          </span>
        </span>
      </Link>
      <Unpin name={name} onClick={() => unpin(x.kind, x.ref)} className="group-hover/pin:opacity-100" />
    </div>
  );
}
