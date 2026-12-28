import { ChevronRight, GripVertical } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";

/** Whether a section of the sidebar is open: it is, until the viewer folds it (kept in this browser). `tall`: from the start only in a window with the room. */
export function useFolded(id: string, tall = 0): [open: boolean, toggle: () => void] {
  const key = `roll.sidebar.folded.${id}`;
  const [open, setOpen] = useState(true);
  useEffect(() => {
    try {
      const kept = localStorage.getItem(key);
      setOpen(kept === null ? window.innerHeight >= tall : kept !== "1");
    } catch {}
  }, [key, tall]);
  const toggle = () => {
    setOpen(!open);
    try {
      localStorage.setItem(key, open ? "1" : "0");
    } catch {}
  };
  return [open, toggle];
}

/**
 * The grip that shows in the sidebar's margin under the pointer: this moves. The whole row drags
 * (`useReorder`), the grip only says so. Its row is `relative` and names its hover group.
 */
export function Grip({ className }: { className: string }) {
  return (
    <span aria-hidden className={`absolute left-0 z-1 grid w-2.5 -translate-x-full cursor-grab place-items-center text-subtle opacity-0 transition-opacity duration-150 ${className}`}>
      <GripVertical className="size-3.5 shrink-0" />
    </span>
  );
}

/** A section's heading: a click folds it, a drag moves the whole section, and `children` (its "+") stand at the end. */
export function SectionHead({ title, open, onToggle, mark, children }: { title: string; open: boolean; onToggle: () => void; mark?: ReactNode; children?: ReactNode }) {
  return (
    <div data-head className="group/head relative flex items-center gap-1 pb-0.5">
      <Grip className="inset-y-0 group-hover/head:opacity-100" />
      <button
        type="button"
        data-grip
        onClick={onToggle}
        aria-expanded={open}
        aria-keyshortcuts="Alt+ArrowUp Alt+ArrowDown"
        className="flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-md px-2 text-left text-[11px] font-medium text-subtle outline-none transition-colors hover:text-fg focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent/60"
      >
        {title}
        <ChevronRight className={`size-3.5 transition-[transform,opacity] duration-200 motion-reduce:transition-none ${open ? "rotate-90 opacity-0 group-focus-within/head:opacity-100 group-hover/head:opacity-100" : ""}`} />
        {!open && mark}
      </button>
      {children}
    </div>
  );
}
