import { KeyRound, Plus } from "lucide-react";
import type { ReactNode, Ref } from "react";
import type { ResourceKind } from "@/lib/workspace-api";
import { KIND_LABEL } from "@/lib/workspace-resources";
import { KIND_ICON } from "./kind";

/**
 * Add, on the canvas itself (Figma's and FigJam's toolbar, Railway's Create): one bar at its foot
 * that's always there. "Add" opens the whole list above it; beside it, what's added most is one
 * click each, and lands in the middle of what's in view. It keeps clear of the zoom buttons and of
 * a sheet that's open (`left`, `right`), and its labels fold away where there's no room for them.
 */
export function Dock({
  left,
  right,
  kinds,
  open,
  onAdd,
  onKind,
  onSecret,
  add,
  children,
}: {
  /** What the canvas's left and right don't offer it (the agents' panel and the zoom buttons; a sheet). */
  left: number;
  right: number;
  /** The kinds a click makes at once, in order. */
  kinds: ResourceKind[];
  /** The list is open. */
  open: boolean;
  onAdd: () => void;
  onKind: (k: ResourceKind) => void;
  /** Adds a secret (absent where the canvas can't read the project's). */
  onSecret?: () => void;
  add?: Ref<HTMLButtonElement>;
  /** The list, over the bar. */
  children?: ReactNode;
}) {
  const quick = "flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-2 text-[12px] text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg";
  return (
    <div className="pointer-events-none absolute bottom-3 z-20 flex justify-center transition-[left,right] duration-300 ease-drawer @container motion-reduce:transition-none" style={{ left, right }}>
      <div className="relative @max-[9rem]:hidden">
        <div className="pointer-events-none absolute bottom-full left-1/2 mb-2 -translate-x-1/2">{children}</div>
        <div className="pointer-events-auto flex items-center gap-0.5 rounded-xl border border-line-2 bg-sheet p-1 shadow-pop inset-shadow-highlight" role="toolbar" aria-label="Add to the project">
          <button
            ref={add}
            type="button"
            onClick={onAdd}
            aria-expanded={open}
            title="Everything a project can take (A). Or right-click the canvas to add it there."
            className="flex h-8 shrink-0 items-center gap-1.5 rounded-lg bg-fg pr-2 pl-2.5 text-[12.5px] font-medium text-bg transition-[opacity,transform] duration-150 hover:opacity-90 active:scale-[0.97] motion-reduce:transition-none"
          >
            <Plus className="size-3.5" />
            Add
            <kbd className="ml-0.5 rounded bg-bg/15 px-1 font-mono text-[10px] pointer-coarse:hidden">A</kbd>
          </button>
          {(kinds.length > 0 || onSecret) && <span aria-hidden className="mx-1 h-4 w-px shrink-0 bg-line-2 @max-[20rem]:hidden" />}
          <div className="flex items-center gap-0.5 @max-[20rem]:hidden">
            {kinds.map((k) => {
              const Icon = KIND_ICON[k];
              return (
                <button key={k} type="button" onClick={() => onKind(k)} className={quick} title={`A new ${KIND_LABEL[k]}, in the middle of the canvas`} aria-label={`New ${KIND_LABEL[k]}`}>
                  <Icon className="size-3.5" />
                  <span className="@max-[36rem]:hidden">{KIND_LABEL[k]}</span>
                </button>
              );
            })}
            {onSecret && (
              <button type="button" onClick={onSecret} className={quick} title="A new secret or variable" aria-label="New secret or variable">
                <KeyRound className="size-3.5" />
                <span className="@max-[36rem]:hidden">Secret</span>
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
