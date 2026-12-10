import { Suspense, useEffect, useState, useSyncExternalStore } from "react";
import { onDemand, useWarm } from "../on-demand";

// Whether "New bot" is open, from anywhere (the sidebar's +, ⌘K, a link to /dashboard/bots/new), and for
// which owner. Kept apart from the dialog, whose code loads when it first opens or once the page
// is idle (components/on-demand.ts).
let open: { owner?: string } | null = null;
const listeners = new Set<() => void>();
export const setNewBotOpen = (v: { owner?: string } | null) => {
  open = v;
  for (const l of listeners) l();
};
export const openNewBot = (owner?: string) => setNewBotOpen({ owner });
export const useNewBotOpen = () =>
  useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    () => open,
    () => null,
  );

const NewBot = onDemand(() => import("./new-bot").then((m) => m.NewBotDialog));
const WARM = [NewBot];

/** Mounted once, by the app shell: the dialog, from its first opening on. */
export function NewBotHost() {
  const shown = useNewBotOpen();
  const [opened, setOpened] = useState(false);
  useEffect(() => {
    if (shown) setOpened(true);
  }, [shown]);
  useWarm(WARM, true);
  // Kept once opened, so closing plays the dialog's exit.
  return shown || opened ? (
    <Suspense fallback={null}>
      <NewBot />
    </Suspense>
  ) : null;
}
