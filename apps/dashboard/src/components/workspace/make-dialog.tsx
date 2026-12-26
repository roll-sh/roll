import { useCallback, useRef, type ReactNode } from "react";
import { DialogSheet } from "../agents/ui/dialog";
import { useContentGlide } from "../agents/glide";
import { MakeHead, PickRowsLoading } from "./pick-row";

/**
 * Making something on the canvas: a popup in the middle of it, as tall as what it asks, easing as
 * its steps change. It's the Add panel's surface, as wide and over the same dimmed canvas, which it goes
 * on from. The side sheet (`Inspector`) is for looking at what's already there.
 */
export function MakeDialog({ open, label, width = 600, onClose, onExited, finalFocus, children }: { open: boolean; label: string; width?: number; onClose: () => void; onExited?: () => void; /** What has the keyboard once it has closed (`DialogSheet`). */ finalFocus?: () => HTMLElement | null; children: ReactNode }) {
  // The insides keep their own height (capped to the window); the popup's follows it.
  const inside = useRef<HTMLDivElement>(null);
  return (
    <DialogSheet
      open={open}
      onClose={onClose}
      onExited={onExited}
      finalFocus={finalFocus}
      label={label}
      style={{ width: `min(${width}px, 100%)` }}
      backdropClassName="fixed inset-0 z-[125] bg-canvas/62"
      className="pop row-start-2 min-w-0 overflow-hidden rounded-[14px] text-fg"
    >
      <Inside box={inside}>{children}</Inside>
    </DialogSheet>
  );
}

/** Mounted with the popup, so the glide finds it. */
function Inside({ box, children }: { box: React.RefObject<HTMLDivElement | null>; children: ReactNode }) {
  useContentGlide(
    useCallback(() => box.current?.parentElement ?? null, [box]),
    [box],
  );
  return (
    <div ref={box} className="relative flex max-h-[min(680px,calc(100dvh-2rem))] flex-col">
      {children}
    </div>
  );
}

/** A step whose code is still on its way: it says what's opening, and closes. */
export function MakeLoading({ title, onClose }: { title: string; onClose: () => void }) {
  return (
    <>
      <MakeHead title={title} onClose={onClose} />
      <div aria-busy="true" className="px-1.5 pb-3">
        <PickRowsLoading />
      </div>
    </>
  );
}
