/**
 * Someone signed in keeps their own frame. A public page (a profile, a
 * repository) lies as a sheet on the dashboard page it was opened from. The dashboard's sidebar is
 * always whole; beside a public page it's slim (its names come out under the pointer) unless kept open there.
 */
import { canBeOwner } from "./public-pages";

/** A page that opens as a sheet: an owner's, a repository's or a package's. */
export function isSheet(pathname: string) {
  const [first] = pathname.split("/").filter(Boolean);
  return !!first && (first === "packages" || canBeOwner(first));
}
export const inDashboard = (pathname: string) => pathname === "/dashboard" || pathname.startsWith("/dashboard/");
/** Which way the sheet moves on a navigation, for the browser's view transition; false: it's no such step. */
export function sheetMove(a: string | undefined, b: string): string[] | false {
  if (!a || !document.querySelector("[data-shell]") || matchMedia("(prefers-reduced-motion: reduce)").matches) return false;
  if (inDashboard(a) && isSheet(b)) return ["sheet-up"];
  if (isSheet(a) && inDashboard(b)) return ["sheet-down"];
  return false;
}
