import { useCallback, useRef, useState, type ReactNode } from "react";
import { useDismiss } from "../menu-keys";

/**
 * A button and the floating panel it opens under itself (Clone, New change): scales in from the
 * button in 150 ms (none with reduced motion), and closes on a click outside or Escape, giving the
 * focus back.
 */
export function Dropdown({
  label,
  className,
  panelClassName = "w-[min(30rem,calc(100vw-2rem))]",
  align = "end",
  children,
}: {
  label: ReactNode;
  className: string;
  panelClassName?: string;
  align?: "start" | "end";
  /** Its content, or a function of `close` (content that closes the panel: a pick) and whether
   *  it's open (content read only once it's wanted). */
  children: ReactNode | ((close: () => void, open: boolean) => ReactNode);
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, useCallback(() => setOpen(false), []), root, trigger);
  return (
    <div ref={root} className="relative">
      <button ref={trigger} type="button" aria-expanded={open} onClick={() => setOpen((o) => !o)} className={className}>
        {label}
      </button>
      <div
        inert={!open}
        className={`absolute top-[calc(100%+8px)] pop z-30 rounded-xl p-4 transition-[opacity,scale] duration-150 ease-out-soft motion-reduce:transition-none ${
          align === "end" ? "right-0 origin-top-right" : "left-0 origin-top-left"
        } ${open ? "scale-100 opacity-100" : "pointer-events-none scale-95 opacity-0"} ${panelClassName}`}
      >
        {typeof children === "function" ? children(() => (setOpen(false), trigger.current?.focus()), open) : children}
      </div>
    </div>
  );
}
