/**
 * Ported from T3 Code's `components/ui/dialog.tsx` and `dialog-styles.ts` (MIT), in roll's
 * tokens (docs/code/agents-design.md, "Dialogs and the palette"): the scrim, then a centred
 * sheet that grows out of what opened it (scale 0.98 and a fade, 200 ms; T3's dialog grows from
 * its centre, roll's from the click or the focused control) and goes the same way. Escape and a
 * press outside close it; focus is trapped while it's open and goes back after. Reduced motion:
 * no transition.
 *
 * The Root has to stay mounted for the way out to play: `{open && <Dialog open …/>}` unmounts it
 * at once. A dialog its caller shows for a value (`{profile && …}`) takes `useKept`, which keeps the
 * last value until the dialog says it's gone (`onExited`).
 */

import { Dialog as Primitive } from "@base-ui/react/dialog";
import { X } from "lucide-react";
import { Suspense, useCallback, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { unlessHeld } from "@/lib/held-key";
import { cn } from "./cn";
import { useContentGlide } from "../glide";
import { onDemand } from "../../on-demand";
import { useLayer } from "./layer";

// Where the last press was: a dialog opened by it grows from there (Safari doesn't focus a
// clicked button, so the focused element can't say).
let press: { x: number; y: number; at: number } | null = null;
if (typeof window !== "undefined") {
  window.addEventListener("pointerdown", (e) => (press = { x: e.clientX, y: e.clientY, at: performance.now() }), { capture: true, passive: true });
}

/** Where a dialog opening now grows from: the press that opened it, else the focused control, else its centre. */
function openedFrom(): { x: number; y: number } | null {
  if (press && performance.now() - press.at < 1500) return press;
  const el = document.activeElement;
  if (el && el !== document.body) {
    const r = el.getBoundingClientRect();
    if (r.width || r.height) return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  }
  return null;
}

// Its own file, so a dialog's caller that's on every page (confirm) doesn't load the dialog to keep its value.
export { useKept } from "./kept";

/**
 * The dialog's frame without its layout: the scrim, a popup that grows from what opened it and goes
 * back the same way, focus trapped and given back. `Dialog` is this with a title and a footer; a
 * surface with its own layout (the launcher) uses it directly.
 */
export function DialogSheet({
  open,
  onClose,
  onExited,
  busy = false,
  label,
  container,
  className,
  style,
  backdropClassName,
  viewportClassName,
  initialFocus,
  finalFocus,
  over = false,
  entrance = "pop",
  children,
}: {
  open: boolean;
  onClose: () => void;
  /** It's gone: its way out has finished (`useKept`'s `onExited`). */
  onExited?: () => void;
  /** Working on something that mustn't be left half done: Escape, a press outside and × wait. */
  busy?: boolean;
  /** Its accessible name when it has no `Title`. */
  label?: string;
  /** Portaled here instead of the body (the launcher sits inside the agents surface). */
  container?: HTMLElement | null;
  className?: string;
  style?: CSSProperties;
  /** The scrim's place and look (replaces the default: `cn` doesn't merge conflicting classes). */
  backdropClassName?: string;
  /** Where the popup sits; the default centres it a third of the way down. */
  viewportClassName?: string;
  /** What takes focus when it opens; the default keeps a field that asked for it, else the sheet. */
  initialFocus?: () => HTMLElement | null;
  /** What takes focus when it has closed; the default is Base UI's (what was focused when it opened). */
  finalFocus?: () => HTMLElement | null;
  /** Over popovers and menus too (z-[130]). */
  over?: boolean;
  /** How it arrives: `pop` (scale 0.98 and a fade, 200 ms), or `spring` for a dialog that's a
   *  moment of its own (Add a machine): from 0.9, lower and blurred, on an out-expo curve over 420 ms. */
  entrance?: DialogEntrance;
  children: ReactNode;
}) {
  const origin = useRef<{ x: number; y: number } | null>(null);
  // Base UI plays the way in only when `open` turns on in a Root that's already mounted: one that
  // mounts open (every dialog its caller mounts to show) appeared at once, with no starting style.
  // So the Root's first commit is closed, and it opens before the browser paints.
  const [mounted, setMounted] = useState(false);
  useLayoutEffect(() => setMounted(true), []);
  const shown = open && mounted;
  // What had focus as it opened, for focus to go back to however it closes: Base UI gives it back
  // only when it closed the dialog itself, not when the caller did (the palette's own Escape, a jump).
  const opener = useRef<HTMLElement | null>(null);
  if (shown && !origin.current && typeof window !== "undefined") {
    origin.current = openedFrom();
    opener.current = document.activeElement instanceof HTMLElement && document.activeElement !== document.body ? document.activeElement : null;
  }
  if (!shown) origin.current = null;
  const popup = useRef<HTMLDivElement | null>(null);
  // A callback ref: Base UI mounts the popup a commit after `open` turns on, so an effect on `open`
  // found no element and the origin never applied (it grew from its centre).
  const attach = useCallback((el: HTMLDivElement | null) => {
    popup.current = el;
    const o = origin.current;
    // A caller's own origin (`style`, set before this runs) wins.
    if (!el || !o || el.style.transformOrigin) return;
    const r = el.getBoundingClientRect();
    el.style.transformOrigin = `${Math.round(o.x - r.left)}px ${Math.round(o.y - r.top)}px`;
  }, []);
  const layer = useLayer();
  const z = over ? "z-[135]" : "z-[125]";
  return (
    <Primitive.Root open={shown} onOpenChange={(next) => !next && !busy && onClose()} onOpenChangeComplete={(now) => !now && onExited?.()}>
      <Primitive.Portal container={container ?? undefined} {...layer} data-over={over ? "" : undefined}>
        <Primitive.Backdrop className={cn(backdropClassName ?? `fixed inset-0 ${z} bg-(--scrim) backdrop-blur-[3px]`, "transition-opacity duration-200 ease-out data-ending-style:opacity-0 data-ending-style:duration-[170ms] motion-safe:data-starting-style:opacity-0 motion-reduce:transition-none")} />
        <Primitive.Viewport className={viewportClassName ?? `fixed inset-0 ${z} grid grid-rows-[1fr_auto_3fr] justify-items-center overflow-y-auto p-3 sm:p-4`}>
          <Primitive.Popup
            ref={attach}
            aria-label={label}
            initialFocus={
              initialFocus ??
              (() => {
                const el = popup.current;
                const active = document.activeElement;
                return el && active instanceof HTMLElement && el.contains(active) && active !== el ? active : el;
              })
            }
            onKeyDownCapture={unlessHeld}
            // In on the drawer curve over 200 ms, out on an ease-in over 170 ms (`POP_IN`/`POP_OUT`).
            className={cn(ENTRANCE[entrance], "outline-none motion-reduce:transition-none [-webkit-app-region:no-drag]", className)}
            // The caller's choice first; else what had focus as it opened.
            finalFocus={() => finalFocus?.() ?? (opener.current?.isConnected ? opener.current : true)}
            style={style}
          >
            {children}
          </Primitive.Popup>
        </Primitive.Viewport>
      </Primitive.Portal>
    </Primitive.Root>
  );
}

/** How a dialog arrives (`DialogSheet`'s `entrance`). */
export type DialogEntrance = "pop" | "spring";

const ENTRANCE: Record<DialogEntrance, string> = {
  pop: "transition-[scale,opacity] duration-200 ease-(--ease-drawer) data-ending-style:scale-98 data-ending-style:opacity-0 data-ending-style:duration-[170ms] data-ending-style:ease-in motion-safe:data-starting-style:scale-98 motion-safe:data-starting-style:opacity-0",
  // Opacity and blur settle early; scale and the rise take the long tail. Out quick, on ease-in.
  spring:
    "[transition:scale_420ms_cubic-bezier(0.16,1,0.3,1),translate_420ms_cubic-bezier(0.16,1,0.3,1),opacity_200ms_ease-out,filter_280ms_ease-out] data-ending-style:[transition:scale_170ms_ease-in,translate_170ms_ease-in,opacity_170ms_ease-in,filter_170ms_ease-in] data-ending-style:scale-[0.97] data-ending-style:opacity-0 data-ending-style:blur-[2px] motion-safe:data-starting-style:scale-[0.9] motion-safe:data-starting-style:translate-y-3 motion-safe:data-starting-style:opacity-0 motion-safe:data-starting-style:blur-[8px]",
};

export function Dialog({
  open,
  onClose,
  onExited,
  title,
  lead,
  children,
  footer,
  className,
  over = false,
  busy = false,
  entrance = "pop",
}: {
  open: boolean;
  onClose: () => void;
  /** It's gone: its way out has finished (`useKept`'s `onExited`). */
  onExited?: () => void;
  title: ReactNode;
  lead?: ReactNode;
  children: ReactNode;
  /** Buttons, right-aligned under a hairline. */
  footer?: ReactNode;
  className?: string;
  /** Over popovers and menus too (z-[130]): what one of them asks. */
  over?: boolean;
  /** Working on something that mustn't be left half done: Escape, a press outside and × wait. */
  busy?: boolean;
  /** How it arrives; with `spring` its header rises a beat after the sheet too. */
  entrance?: DialogEntrance;
}) {
  return (
    <DialogSheet
      open={open}
      onClose={onClose}
      onExited={onExited}
      busy={busy}
      entrance={entrance}
      over={over}
      className={cn("row-start-2 flex max-h-[calc(100dvh-1.5rem)] w-[min(520px,100%)] min-w-0 flex-col rounded-2xl border border-line-2 bg-sheet text-fg shadow-sheet inset-shadow-highlight", className)}
    >
      <DialogLayout title={title} lead={lead} footer={footer} busy={busy} rise={entrance === "spring"}>
        {children}
      </DialogLayout>
    </DialogSheet>
  );
}

/**
 * The dialog's insides, mounted with its sheet. When what it shows changes (a step replaced by the
 * next, a result appearing, a footer coming), the sheet's height eases to fit (`useContentGlide`)
 * instead of jumping, and a title or lead that changes crossfades. Steps inside the body slide with
 * `SlidePages` (the body is positioned for it).
 */
function DialogLayout({ title, lead, footer, busy, rise, children }: { title: ReactNode; lead?: ReactNode; footer?: ReactNode; busy: boolean; rise: boolean; children: ReactNode }) {
  const header = useRef<HTMLDivElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const foot = useRef<HTMLDivElement>(null);
  const sheet = useCallback(() => header.current?.parentElement ?? null, []);
  useContentGlide(sheet, [header, body, foot]);
  // A lead that goes (the last step has none) fades out where it was, as the header shrinks.
  const hadLead = useRef(false);
  if (lead) hadLead.current = true;
  return (
    <>
      <div ref={header} className={cn("flex items-start gap-2 px-5 pt-5 pb-3", rise && "stagger-in")}>
        <div className="min-w-0 flex-1">
          <Primitive.Title className="relative text-[17px] font-[590] tracking-[-0.025em]">
            <Crossfade>{title}</Crossfade>
          </Primitive.Title>
          {hadLead.current && (
            <Primitive.Description className="relative mt-1 text-[12.5px] text-muted has-[>[data-page=current]:empty]:mt-0">
              <Crossfade>{lead}</Crossfade>
            </Primitive.Description>
          )}
        </div>
        <Primitive.Close aria-label="Close" disabled={busy} className="disabled:opacity-40 -mt-1 -mr-1 grid size-8 shrink-0 place-items-center rounded-lg text-subtle transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg">
          <X className="size-4" strokeWidth={1.75} />
        </Primitive.Close>
      </div>
      {/* While the sheet eases, its scroller doesn't flash a scroll bar. */}
      <div className="relative min-h-0 flex-1 overflow-y-auto px-5 pb-5 [[data-gliding]>&]:overflow-hidden">
        <div ref={body}>{children}</div>
      </div>
      <div ref={foot} className="shrink-0">
        {footer && <div className="flex items-center justify-end gap-2 border-t border-line px-5 py-3">{footer}</div>}
      </div>
    </>
  );
}

/** The crossfade's code (the motion library) arrives with the first dialog that opens: the app
 *  shell mounts dialogs on every page, and a page's first load shouldn't carry it. */
const SlidePages = onDemand(() => import("../slide-pages").then((m) => m.SlidePages));

/** Text that crossfades when it changes or goes (a title, a lead); anything else shows as it is. */
function Crossfade({ children }: { children: ReactNode }) {
  const text = children === undefined || children === null || children === false ? "" : children;
  if (typeof text !== "string") return children;
  return (
    // Until the crossfade's code is here (the first dialog opened), the text as it is.
    <Suspense fallback={<span className="block">{text}</span>}>
      <SlidePages as="span" page={text} direction={0} className="block">
        {text}
      </SlidePages>
    </Suspense>
  );
}

/** A dialog's title, for a `DialogSheet` with its own layout. */
export const DialogTitle = Primitive.Title;
