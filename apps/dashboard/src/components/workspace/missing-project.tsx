import { ArrowUpRight, Plus } from "lucide-react";
import { useEffect, type ReactNode } from "react";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-session";
import { loadWorkspace, useWorkspace, type Ended, type WorkspaceState } from "@/lib/workspace-store";
import { AppShell } from "../app-shell";
import { LoadFailed, SkeletonCrumb } from "../loading";
import { useMarkBusy } from "../mark-state";
import { useDeletedProjects } from "./back";
import { openNewProject } from "./new-project-open";
import { ProjectIcon } from "./project-icon";
import { DeletedRow } from "./recently-deleted";
import { near } from "./settings/words";
import { metAs } from "./team/people";

const btn =
  "inline-flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3";
const primary = "inline-flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg shadow-card inset-shadow-highlight transition-opacity hover:opacity-90";

/** How many of the user's projects a missing one's page offers to open instead. */
const PICK = 5;

/**
 * A project page whose project isn't in the workspace (deleted, or a link from another roll): the
 * way out. `to` is the same page in another project (its canvas, its secrets).
 */
export function MissingProject({ id, crumb, to }: { id: string; crumb: string; to: (id: string) => string }) {
  const ws = useWorkspace();
  useMarkBusy(ws.status === "loading");
  return (
    <AppShell
      crumb={
        ws.status === "loading" ? (
          <SkeletonCrumb />
        ) : (
          (ws.ended?.get(id)?.project.name ?? crumb)
        )
      }
      bleed
    >
      {ws.status === "ready" ? <WhatBecame id={id} ws={ws} to={to} /> : <NoSuchProject ws={ws} to={to} />}
    </AppShell>
  );
}

/** Whoever had it open, or may bring it back, hears what became of it. To anybody else there never was one. */
export function WhatBecame({ id, ws, to }: { id: string; ws: WorkspaceState; to: (id: string) => string }) {
  const deleted = useDeletedProjects();
  const { again } = deleted;
  // What was heard before it was deleted doesn't have it.
  // eslint-disable-next-line react-hooks/exhaustive-deps -- once: never heard before, it's being asked already
  useEffect(() => void (deleted.at && again()), [id]);
  const ended = ws.ended?.get(id);
  const mine = deleted.value?.projects.find((p) => p.id === id);
  if (mine)
    return (
      <Became title="This project was deleted">
        <ul className="mt-5 rounded-xl border border-line-2 bg-sheet text-left inset-shadow-highlight">
          <DeletedRow it={mine} again={again} />
        </ul>
      </Became>
    );
  if (ended?.by && ended.at) return <Deleted {...ended} by={ended.by} at={ended.at} days={deleted.value?.days} />;
  if (!ended && !deleted.at && !deleted.error) return null;
  return <NoSuchProject ws={ws} to={to} was={ended?.project.name} />;
}

function Deleted({ project, by, at, days }: Ended & { by: string; at: number; days?: number }) {
  const session = useSession();
  const who = session.status === "signed_in" && session.user.id === by ? "You" : by === "operator" ? "An admin of roll" : (metAs(by) ?? "Somebody");
  return (
    <Became title={`${project.name} was deleted`}>
      <p className="mt-1.5 text-pretty text-[12.5px] text-muted">
        {who} deleted it {near(at)}.{days ? ` ${project.org ? `An owner of ${project.org.display_name || project.org.name}` : "Whoever it belongs to"} can bring it back for ${days} days.` : ""}
      </p>
    </Became>
  );
}

function Became({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="rise mx-auto w-full max-w-[560px] px-4 py-20 text-center">
      <h1 className="text-[18px] font-semibold tracking-[-0.045em]">{title}</h1>
      {children}
      <div className="mt-5 flex justify-center">
        <Link href="/dashboard" className={btn}>
          All projects
        </Link>
      </div>
    </div>
  );
}

export function NoSuchProject({ ws, to, was }: { ws: WorkspaceState; to: (id: string) => string; /** What it was called, for somebody who had it. */ was?: string }) {
  if (ws.status === "loading") return null;
  if (ws.status === "error")
    return (
      <div className="mx-auto w-full max-w-[420px] px-4 py-20">
        <LoadFailed what="Projects" error={ws.error ?? "unknown error"} onRetry={() => void loadWorkspace()} />
      </div>
    );
  const some = ws.projects.slice(0, PICK);
  return (
    <div className="rise mx-auto w-full max-w-[420px] px-4 py-20 text-center">
      <h1 className="text-[18px] font-semibold tracking-[-0.045em]">{was ? `You can't open ${was} any more` : "There's no such project"}</h1>
      <p className="mt-1.5 text-[12.5px] text-muted">
        It was deleted, or you aren&apos;t in it (any more). Whoever runs it can invite you.{some.length > 0 ? " Pick one of yours:" : " Make one to start."}
      </p>
      {some.length > 0 && (
        <ul className="mt-5 divide-y divide-line rounded-xl border border-line-2 bg-sheet text-left inset-shadow-highlight">
          {some.map((p) => (
            <li key={p.id}>
              <Link href={to(p.id)} className="group flex items-center gap-2.5 px-3 py-2 transition-colors hover:bg-fg/[0.03]">
                <ProjectIcon project={p} className="size-5" />
                <span title={p.name} className="min-w-0 flex-1 truncate text-[12.5px] font-medium">{p.name}</span>
                <ArrowUpRight className="size-3.5 text-subtle transition-colors group-hover:text-fg" />
              </Link>
            </li>
          ))}
        </ul>
      )}
      <div className="mt-5 flex justify-center gap-2">
        <Link href="/dashboard" className={btn}>
          {ws.projects.length > PICK ? `All ${ws.projects.length} projects` : "All projects"}
        </Link>
        <button onClick={openNewProject} className={some.length ? btn : primary}>
          <Plus className="size-3.5" /> New project
        </button>
      </div>
    </div>
  );
}
