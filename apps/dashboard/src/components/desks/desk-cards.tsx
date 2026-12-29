import { X } from "lucide-react";
import { Suspense, useLayoutEffect, useRef, type ReactNode, type RefObject } from "react";
import type { TeamRow } from "@/lib/bots-team";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { WorkspaceState } from "@/lib/workspace-store";
import { RosterHead } from "../bots/sidebar-bots";
import { onDemand } from "../on-demand";
import { ProjectIcon } from "../workspace/project-icon";

const MiniMap = onDemand(() => import("../workspace/home-panels").then((m) => m.MiniMap));

/** What stands on the desk being made or changed, each as a card: a bot with its face, a project with its canvas, small. */
export type Thing = { id: string; name: string; owner: string; off: () => void } & ({ bot: TeamRow } | { project: WorkspaceProject });

/** This few have the room to be large. */
const FEW = 6;

export function DeskCards({ things, ws, tray }: { things: readonly Thing[]; ws: WorkspaceState; tray: RefObject<HTMLElement | null> }) {
  const list = useRef<HTMLUListElement>(null);
  useLanding(list, tray, things.map((t) => t.id).join());
  const few = things.length <= FEW;
  return (
    <ul ref={list} aria-label="In this space" className="flex content-start gap-3 max-md:-mx-3 max-md:min-h-[152px] max-md:overflow-x-auto max-md:px-3 md:flex-wrap">
      {things.map((t) => (
        <li key={t.id} data-thing={t.id} className={`group/thing relative h-[152px] shrink-0 overflow-hidden rounded-xl border border-line-2 bg-raised shadow-card inset-shadow-highlight ${few ? "md:h-[216px] md:grow" : ""} ${"bot" in t ? `w-[152px] ${few ? "md:w-[196px] md:max-w-[240px]" : ""}` : `w-[224px] ${few ? "md:w-[296px] md:max-w-[400px]" : ""}`}`}>
          {"bot" in t ? (
            <div className="flex h-full flex-col items-center justify-center px-3 text-center">
              <span className={`grid place-items-center ${few ? "md:mb-1.5 md:scale-[1.3]" : ""}`}>
                <RosterHead row={t.bot} size={56} />
              </span>
              <Name className="mt-2.5">{t.name}</Name>
              <span className="mt-0.5 w-full truncate text-[11.5px] text-subtle">{t.owner}</span>
            </div>
          ) : (
            <>
              <div className={`h-[100px] border-b border-line bg-canvas ${few ? "md:h-[164px]" : ""}`}>
                <Suspense fallback={null}>
                  <MiniMap project={t.project} ws={ws} className="relative h-full" />
                </Suspense>
              </div>
              <div className="flex h-[50px] items-center gap-2.5 px-3">
                <ProjectIcon project={t.project} className="size-6" />
                <span className="flex min-w-0 flex-1 flex-col">
                  <Name>{t.name}</Name>
                  <span className="truncate text-[11.5px] leading-4 text-subtle">{t.owner}</span>
                </span>
              </div>
            </>
          )}
          <button
            type="button"
            onClick={t.off}
            aria-label={`Take ${t.name} off`}
            title="Take off"
            className="absolute top-1.5 right-1.5 grid size-6 place-items-center rounded-md bg-raised text-muted opacity-0 transition-opacity duration-150 outline-none group-hover/thing:opacity-100 hover:text-fg focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-accent/60 pointer-coarse:opacity-100"
          >
            <X className="size-3.5" />
          </button>
        </li>
      ))}
    </ul>
  );
}

const Name = ({ className = "", children }: { className?: string; children: ReactNode }) => <span className={`w-full truncate text-[13px] leading-[18px] font-medium ${className}`}>{children}</span>;

const EASE = "cubic-bezier(0.16, 1, 0.3, 1)";
/** A card comes from its place in the tray and goes back to it; the others make way. */
function useLanding(list: RefObject<HTMLElement | null>, tray: RefObject<HTMLElement | null>, ids: string) {
  const was = useRef<Map<string, { el: HTMLElement; box: DOMRect }> | null>(null);
  useLayoutEffect(() => {
    const cards = [...(list.current?.querySelectorAll<HTMLElement>(":scope > [data-thing]") ?? [])];
    const now = new Map(cards.map((el) => [el.dataset.thing!, { el, box: el.getBoundingClientRect() }]));
    const before = was.current;
    was.current = now;
    if (!before || !list.current?.animate || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const place = (id: string) => tray.current?.querySelector(`[data-item="${CSS.escape(id)}"]`)?.getBoundingClientRect();
    const at = (from: DOMRect, to: DOMRect) => `translate(${from.left + from.width / 2 - to.left - to.width / 2}px, ${from.top + from.height / 2 - to.top - to.height / 2}px)`;
    for (const [id, { el, box }] of now) {
      const old = before.get(id);
      const from = old?.box ?? place(id);
      if (!from) continue;
      if (old) {
        if (Math.abs(from.left - box.left) + Math.abs(from.top - box.top) > 1) el.animate([{ transform: `${at(from, box)} scale(${from.width / box.width})` }, { transform: "none" }], { duration: 260, easing: EASE });
      } else el.animate([{ transform: `${at(from, box)} scale(0.3)`, opacity: 0 }, { opacity: 1, offset: 0.35 }, { transform: "none", opacity: 1 }], { duration: 340, easing: EASE });
    }
    for (const [id, { el, box }] of before) {
      const to = now.has(id) ? null : place(id);
      if (!to) continue;
      const gone = el.cloneNode(true) as HTMLElement;
      gone.inert = true;
      gone.ariaHidden = "true";
      delete gone.dataset.thing;
      gone.style.cssText = `position:fixed;z-index:20;margin:0;left:${box.left}px;top:${box.top}px;width:${box.width}px;height:${box.height}px;pointer-events:none`;
      // Beside the list, not in it: React's own children stay its own.
      list.current.parentElement!.append(gone);
      gone.animate([{ transform: "none", opacity: 1 }, { transform: `${at(to, box)} scale(0.3)`, opacity: 0 }], { duration: 240, easing: EASE }).finished.finally(() => gone.remove());
    }
  }, [ids, list, tray]);
  // Where they are as somebody picks: a scroll or a resize moved them since.
  useLayoutEffect(() => {
    const seen = () => was.current?.forEach((c) => (c.box = c.el.getBoundingClientRect()));
    document.addEventListener("click", seen, true);
    return () => document.removeEventListener("click", seen, true);
  }, []);
}
