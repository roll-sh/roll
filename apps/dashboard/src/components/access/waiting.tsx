import { useLocation } from "@tanstack/react-router";
import { Hand } from "lucide-react";
import { Suspense, useCallback, useEffect, useRef, useState } from "react";
import type { Approval } from "@/lib/access-api";
import { answerHref } from "@/lib/access-approvals";
import { KIND_PRODUCT } from "@/lib/workspace-resources";
import { useWorkspace, workspaceState } from "@/lib/workspace-store";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { useDismiss } from "../menu-keys";
import { Link } from "../link";
import { onDemand } from "../on-demand";
import { useWaiting } from "./use-waiting";

export { askAnswered } from "./use-waiting";

/** The rows and their words come once something waits, not with every page. */
const WaitingRows = onDemand(() => import("./waiting-list").then((m) => m.WaitingRows));

const opens = (project: string) => workspaceState().projects.some((p) => p.id === project);
/** Where one is answered. */
export const askHref = (a: Approval) => answerHref(a, opens);
/** What waits for this person right now in all their projects, which Home names. */
export const useCounted = () => useWaiting().requests;

/** Whether a request is about this project: a role in it, its own settings and secrets, something on its canvas or something new there. */
const isOf = (a: Approval, project: string, all: readonly WorkspaceProject[]) =>
  a.resource === project || a.resource === `new in ${project}` || !!all.find((p) => p.id === project)?.resources.some((r) => r.ref === a.resource && KIND_PRODUCT[r.kind] === a.product);

/** The browser says that a new one waits while roll is in the background, when it was allowed to (the approvals page asks). */
function useNotices({ requests, known, again }: ReturnType<typeof useWaiting>) {
  const seen = useRef<Set<string> | null>(null);
  useEffect(() => {
    // The first look only learns what's there: nothing new yet.
    if (!known) return;
    const before = seen.current;
    seen.current = new Set(requests.map((a) => a.id));
    if (!before || !tells()) return;
    for (const a of requests.filter((a) => !before.has(a.id)))
      void import("@/lib/access-about").then(({ askLine }) => {
        const n = new Notification(`${a.grant_name} needs your approval`, { body: askLine(a, workspaceState()), tag: a.id });
        n.onclick = () => {
          window.focus();
          window.location.assign(askHref(a));
        };
      });
  }, [requests, known]);
  // A page in the background asks nothing by itself.
  useEffect(() => {
    const t = setInterval(() => tells() && void again(), 60_000);
    return () => clearInterval(t);
  }, [again]);
}
const tells = () => typeof Notification !== "undefined" && Notification.permission === "granted" && document.visibilityState !== "visible";

const SHOWN = 6;

/**
 * In every page's top bar: how many requests wait for your approval (an `ask` action, a role somebody asks for, a change to a
 * secret, a fork's preview); clicking it opens them, to approve or deny right there, and what's decided in a project there. Nothing
 * shows while none wait. In a project it's that project's only: another's would read as if they waited in this one.
 */
export function WaitingApprovals() {
  const all = useWaiting();
  useNotices(all);
  // The access pages show the same number on their tab, and the list on two of them.
  const shownThere = useLocation({ select: (l) => /^\/dashboard\/access(\/|$)/.test(l.pathname) });
  const here = useLocation({ select: (l) => /^\/dashboard\/projects\/([^/]+)/.exec(l.pathname)?.[1] });
  const { projects } = useWorkspace();
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = useCallback(() => setOpen(false), []);
  // A press outside or Escape closes it, and Escape gives the keyboard back to its button.
  useDismiss(open, close, box, trigger);
  const requests = here ? all.requests.filter((a) => isOf(a, here, projects)) : all.requests;
  const [secrets, previews] = [all.secrets, all.previews].map((l) => l.filter((s) => !here || s.project.id === here)) as [typeof all.secrets, typeof all.previews];
  const count = here ? [...secrets, ...previews].reduce((n, p) => n + p.asks.length, requests.length) : all.count;
  const some = count > 0 && !shownThere;
  useEffect(() => {
    if (some) WaitingRows.warm();
  }, [some]);
  if (!some) return null;
  const said = here ? "Waiting for your approval in this project" : "Requests waiting for your approval";
  return (
    <div ref={box} className="relative shrink-0">
      <button
        type="button"
        ref={trigger}
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        className="rise flex items-center gap-1.5 rounded-lg border border-accent/40 px-2 py-1 text-[12px] text-accent transition-colors duration-150 hover:border-accent"
        title={said}
      >
        <Hand className="size-3.5" />
        <span className="font-mono tabular-nums">{count}</span>
        <span className="max-sm:sr-only">to approve</span>
      </button>
      <div
        role="dialog"
        aria-label={said}
        aria-hidden={!open}
        inert={!open}
        className={`absolute top-full right-0 z-40 mt-1.5 w-[380px] max-w-[calc(100vw-2rem)] origin-top-right rounded-xl border border-pop bg-popover shadow-pop inset-shadow-highlight transition-[opacity,scale] duration-150 ease-out-soft motion-reduce:transition-none ${
          open ? "scale-100 opacity-100" : "pointer-events-none scale-95 opacity-0"
        }`}
      >
        <div className="max-h-[60vh] overflow-y-auto">
          <Suspense>
            <WaitingRows requests={requests} secrets={secrets} previews={previews} most={here ? undefined : SHOWN} open={open} close={close} />
          </Suspense>
        </div>
        <Link href="/dashboard/access/approvals" onClick={close} className="block border-t border-line px-3 py-2 text-[12px] text-accent hover:underline">
          {count > SHOWN && !here ? `All ${count} to approve` : "Open approvals"}
        </Link>
      </div>
    </div>
  );
}
