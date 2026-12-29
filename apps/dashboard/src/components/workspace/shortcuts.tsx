import { PinOff } from "lucide-react";
import { Link } from "@/components/link";
import { useDesk } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { unpin, useShortcuts } from "@/lib/shortcuts";
import type { ResourceKind, Shortcut, WorkspaceProject } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { resourceKey } from "@/lib/resource-key";
import { useWorkspace } from "@/lib/workspace-store";
import { noticeFailed } from "@/lib/notice";
import { Portrait } from "../repo/avatar";
import { KindTile } from "./kind";

/** The org something lives in, by its name and mark: on a shortcut, a crumb, a card. */
function LivesIn({ org, className = "" }: { org: { name: string; display_name?: string }; className?: string }) {
  return (
    <span className={`inline-flex min-w-0 items-center gap-1 ${className}`} title={`In ${org.display_name || org.name}: its roles and billing decide`}>
      <Portrait name={org.name} size={12} org />
      <span className="truncate">{org.display_name || org.name}</span>
    </span>
  );
}

/**
 * On a desk with the person's own things: the resources they pinned from their orgs, each with the org it lives
 * in (every project they reach is a row above). Only those they still reach come back (the API
 * asks on every read).
 */
export function SidebarShortcuts({ pathname }: { pathname: string }) {
  const ws = useWorkspace();
  const orgs = useOrgs();
  const desk = useDesk();
  const s = useShortcuts([ws.projects, orgs.orgs]);
  const pinned = s.list.filter((x): x is Shortcut & { kind: ResourceKind } => x.kind !== "project" && x.kind !== "org");
  if (!desk.all.includes("personal") || !pinned.length) return null;
  return (
    <section aria-label="Pinned from your organisations">
      <div className="px-2 pb-1 text-[11px] font-medium text-subtle">From your organisations</div>
      <div className="flex flex-col gap-px">
        {pinned.map((x) => (
          <ShortcutRow key={`${x.kind}:${x.ref}`} shortcut={x} project={ws.projects.find((p) => p.id === x.project)} pathname={pathname} />
        ))}
      </div>
    </section>
  );
}

function ShortcutRow({ shortcut: x, project, pathname }: { shortcut: Shortcut & { kind: ResourceKind }; project?: WorkspaceProject; pathname: string }) {
  const ws = useWorkspace();
  const view = ws.inventory.get(resourceKey({ kind: x.kind, ref: x.ref }));
  const href = view?.href ?? `/dashboard/projects/${x.project}`;
  const active = pathname === href;
  const name = view?.name ?? x.ref;
  return (
    <div className={`group/pin relative flex items-center rounded-lg border transition-colors duration-150 motion-reduce:transition-none ${active ? "border-line-2 bg-raised inset-shadow-highlight" : "border-transparent hover:bg-fg/[0.03]"}`}>
      <Link href={href} className="flex min-w-0 flex-1 items-center gap-2.5 px-2 py-1.5">
        <span className="grid w-[26px] shrink-0 place-items-center">
          <KindTile kind={x.kind} size={24} />
        </span>
        <span className="min-w-0 flex-1 leading-tight">
          <span title={name} className="block truncate text-[12.5px] font-medium">
            {name}
          </span>
          <span className="flex items-center gap-1 text-[10.5px] text-subtle group-hover/pin:text-muted">
            <LivesIn org={x.org} />
            <span className="shrink-0">
              · {KIND_LABEL[x.kind]}
              {project ? ` on ${project.name}` : ""}
            </span>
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
