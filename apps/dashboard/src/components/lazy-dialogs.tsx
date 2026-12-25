import { Suspense, useEffect, useState, type ComponentProps, type ComponentType } from "react";
import type { Dialog as DialogView, DialogSheet as DialogSheetView } from "./agents/ui/dialog";
import { onDemand, useWarm } from "./on-demand";

/**
 * The shell's dialogs (⌘K, a confirmation, signing in again, the keys list) are mounted on every
 * page, closed. Their code (Base UI's dialog and the floating layer under it) loads when one first
 * opens, or once the page is idle (`useWarm`), as New project's does: no page's first load carries
 * it. Once opened a dialog stays mounted, so it plays its way out (agents/ui/dialog.tsx).
 */
const Sheet = onDemand(() => import("./agents/ui/dialog").then((m) => m.DialogSheet));
const Plain = onDemand(() => import("./agents/ui/dialog").then((m) => m.Dialog));
const WARM = [Sheet, Plain];
/** The sheet's code, for ⌘K: whether it's here, and loading it (palette.tsx). */
export const sheetCode = { here: Sheet.here, load: Sheet.load, warm: Sheet.warm };

/** Whether it has been open: mounted from the render it first opens on, then kept. */
function useOpened(open: boolean) {
  const [seen, setSeen] = useState(open);
  useEffect(() => {
    if (open) setSeen(true);
  }, [open]);
  return seen || open;
}

export function ShellDialogSheet(props: ComponentProps<typeof DialogSheetView>) {
  useWarm(WARM, true);
  return useOpened(props.open) ? (
    <Suspense fallback={null}>
      <Sheet {...props} />
    </Suspense>
  ) : null;
}

export function ShellDialog(props: ComponentProps<typeof DialogView>) {
  useWarm(WARM, true);
  return useOpened(props.open) ? (
    <Suspense fallback={null}>
      <Plain {...props} />
    </Suspense>
  ) : null;
}

/**
 * A page's dialog or drawer that's mounted closed and opened by a prop (`open`, a value to show):
 * its code loads once the page is idle or when `opened` first says so, and it stays mounted from
 * then on, so it plays its way out. The same props as the dialog itself.
 */
export function whenOpened<P extends object>(load: () => Promise<ComponentType<P>>, opened: (props: P) => boolean) {
  const View = onDemand(load);
  const warm = [View];
  return function WhenOpened(props: P) {
    useWarm(warm, true);
    const now = opened(props);
    const [seen, setSeen] = useState(now);
    useEffect(() => {
      if (now) setSeen(true);
    }, [now]);
    return seen || now ? (
      <Suspense fallback={null}>
        <View {...props} />
      </Suspense>
    ) : null;
  };
}
