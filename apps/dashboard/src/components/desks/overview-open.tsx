import { Suspense, useEffect, useState, useSyncExternalStore } from "react";
import { onDemand, useWarm } from "../on-demand";

// Whether all the desks are shown, from anywhere (the sidebar's name, G then D, the desktop app's
// menu). Apart from what shows them, whose code loads when it first opens or once the page is idle.
let open = false;
const listeners = new Set<() => void>();
export const setDesksOverview = (v: boolean) => {
  open = v;
  for (const l of listeners) l();
};
export const openDesksOverview = () => setDesksOverview(true);
export const useDesksOverview = () =>
  useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    () => open,
    () => false,
  );

const Overview = onDemand(() => import("./overview").then((m) => m.DesksOverview));
const WARM = [Overview];

/** Mounted once, by the app shell. */
export function DesksOverviewHost() {
  const shown = useDesksOverview();
  const [opened, setOpened] = useState(false);
  useEffect(() => {
    if (shown) setOpened(true);
  }, [shown]);
  useWarm(WARM, true);
  return shown || opened ? (
    <Suspense fallback={null}>
      <Overview />
    </Suspense>
  ) : null;
}
