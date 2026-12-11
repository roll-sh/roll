import { Pin, PinOff } from "lucide-react";
import { useState } from "react";
import { Link } from "@/components/link";
import { hideAgents } from "@/lib/agents-surface";
import { useOrgs } from "@/lib/org-scope";
import { isPinned, pin, unpin, useShortcuts } from "@/lib/shortcuts";
import type { Shortcut, WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { resourceKey } from "@/lib/resource-key";
import { useWorkspace } from "@/lib/workspace-store";
import { useSession } from "@/lib/accounts-session";
import { noticeFailed } from "@/lib/notice";
import { Portrait } from "../repo/avatar";
import { KindTile } from "./kind";
import { ProjectIcon } from "./project-icon";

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

/**
 * In the person's own view: the projects and resources they pinned from their orgs, each with the
 * org it lives in. Only those they still reach come back (the API asks on every read).
 */
export function SidebarShortcuts({ pathname }: { pathname: string }) {
  const ws = useWorkspace();
  const orgs = useOrgs();
  const s = useShortcuts([ws.projects, orgs.orgs]);
  if (orgs.scope !== "personal" || !s.list.length) return null;
  return (
    <section aria-label="Pinned from your organisations">
      <div className="mt-4 px-2 pb-1 text-[11px] font-medium text-subtle">From your organisations</div>
      <div className="-mx-0.5 flex flex-col gap-px px-0.5">
        {s.list.map((x) => (
          <ShortcutRow key={`${x.kind}:${x.ref}`} shortcut={x} project={ws.projects.find((p) => p.id === x.project)} pathname={pathname} />
        ))}
      </div>
    </section>
  );
}

function ShortcutRow({ shortcut: x, project, pathname }: { shortcut: Shortcut; project?: WorkspaceProject; pathname: string }) {
  const ws = useWorkspace();
  const view = x.kind === "project" ? undefined : ws.inventory.get(resourceKey({ kind: x.kind, ref: x.ref }));
  const href = x.kind === "project" ? `/dashboard/projects/${x.ref}` : (view?.href ?? `/dashboard/projects/${x.project}`);
  const active = pathname === href;
  const name = x.kind === "project" ? (project?.name ?? x.ref) : (view?.name ?? x.ref);
  return (
    <div className={`group/pin relative flex items-center rounded-lg border transition-colors duration-150 motion-reduce:transition-none ${active ? "border-line-2 bg-raised inset-shadow-highlight" : "border-transparent hover:bg-fg/[0.03]"}`}>
      <Link href={href} onClick={() => hideAgents()} className="flex min-w-0 flex-1 items-center gap-2.5 px-2 py-1.5">
        {x.kind === "project" ? project ? <ProjectIcon project={project} className="size-6" /> : <Portrait name={x.org.name} size={24} org /> : <KindTile kind={x.kind} size={24} />}
        <span className="min-w-0 flex-1 leading-tight">
          <span title={name} className="block truncate text-[12.5px] font-medium">
            {name}
          </span>
          <span className="flex items-center gap-1 text-[10.5px] text-subtle group-hover/pin:text-muted">
            <LivesIn org={x.org} />
            {x.kind !== "project" && (
              <span className="shrink-0">
                · {KIND_LABEL[x.kind]}
                {project ? ` on ${project.name}` : ""}
              </span>
            )}
          </span>
        </span>
      </Link>
      <button
        type="button"
        onClick={() => void unpin(x.kind, x.ref).catch((e) => noticeFailed(`Couldn't unpin ${name}`, e))}
        aria-label={`Unpin ${name}`}
        title="Unpin: it stays in the organisation"
        className="mr-1 grid size-6 shrink-0 place-items-center rounded-md text-subtle opacity-0 transition-opacity group-hover/pin:opacity-100 hover:bg-fg/[0.06] hover:text-fg focus-visible:opacity-100"
      >
        <PinOff className="size-3.5" strokeWidth={1.5} />
      </button>
    </div>
  );
}
