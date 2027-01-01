import { Suspense, useEffect, useState, useSyncExternalStore } from "react";
import { onDemand, useWarm } from "../on-demand";

// Whether an organisation is being made or looked after, from anywhere (the switcher's +, All spaces, a space's
// menu, the account menu). Apart from the dialog, whose code loads when it first opens or once the page is idle.
/** `under`: a new one affiliated with that org. */
export type OrgSheetAt = { org: string | null; under?: string };
let open: OrgSheetAt | null = null;
const listeners = new Set<() => void>();
export const setOrgSheet = (v: OrgSheetAt | null) => {
  open = v;
  for (const l of listeners) l();
};
export const openNewOrg = () => setOrgSheet({ org: null });
export const openNewAffiliated = (under: string) => setOrgSheet({ org: null, under });
/** Its people, by the org's id. */
export const openOrg = (org: string) => setOrgSheet({ org });
export const useOrgSheet = () =>
  useSyncExternalStore(
    (l) => (listeners.add(l), () => listeners.delete(l)),
    () => open,
    () => null,
  );

const OrgSheet = onDemand(() => import("./org-sheet").then((m) => m.OrgSheet));
const WARM = [OrgSheet];

/** Mounted once, by the app shell: the dialog, from its first opening on. */
export function OrgSheetHost() {
  const shown = useOrgSheet();
  const [opened, setOpened] = useState(false);
  useEffect(() => {
    if (shown) setOpened(true);
  }, [shown]);
  useWarm(WARM, true);
  // Kept once opened, so closing plays the dialog's exit.
  return shown || opened ? (
    <Suspense fallback={null}>
      <OrgSheet />
    </Suspense>
  ) : null;
}
