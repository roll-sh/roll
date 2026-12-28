import { inDashboard } from "@/lib/public-sheet";
import { onDemand } from "../on-demand";

/** Public pages' frame for someone signed in. It brings the dashboard's sidebar, so a visitor's page never loads it. */
export const SheetFrame = onDemand(() => import("./public-sheet").then((m) => m.PublicSheet));

/**
 * Its code, before a public page is drawn for someone signed in: awaited by the first page
 * (router.tsx, `hydrate`) and by every one after it (`__root.tsx`). Without it the page has the
 * visitors' frame.
 */
export function sheetReady(pathname: string, signedIn: boolean): Promise<void> | undefined {
  if (!signedIn || inDashboard(pathname) || SheetFrame.here()) return;
  return SheetFrame.load().then(
    () => {},
    () => {},
  );
}
