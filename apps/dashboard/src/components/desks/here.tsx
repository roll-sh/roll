import { usePagePath } from "@/components/shell-context";
import { deskName, useDesks, useSpace } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { DeskIcon } from "./desk-icon";
import { openDesksOverview } from "./overview-open";

/**
 * The space they're in, first in every page's top bar; a press opens all of them. Nothing for somebody who
 * has one and is in no organisation, nor on a space's own page, which is headed by it. `tight`: its picture alone on a phone.
 */
export function Here({ tight = false }: { tight?: boolean }) {
  const { desks } = useDesks();
  const { orgs } = useOrgs();
  const desk = useSpace();
  const path = usePagePath();
  if ((desks.length < 2 && !orgs.length) || path.startsWith("/dashboard/spaces/")) return null;
  const name = deskName(desk, orgs);
  // On a phone Home's tabs take the bar, and whose it is stands right under it (home-whose.tsx).
  const home = tight && (path === "/dashboard" || path === "/dashboard/explore") ? "max-sm:hidden" : "";
  return (
    <>
      <button
        type="button"
        onClick={openDesksOverview}
        aria-label={`You're in ${name}. All spaces`}
        title={`You're in ${name}. Open all your spaces`}
        className={`-ml-1.5 flex h-7 min-w-0 shrink-0 items-center gap-1.5 rounded-md px-1.5 text-[13px] font-medium text-soft transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg motion-reduce:transition-none ${home}`}
      >
        <DeskIcon desk={desk} size={15} />
        <span className={`max-w-40 truncate max-sm:max-w-28 ${tight ? "max-sm:hidden" : ""}`}>{name}</span>
      </button>
      <span aria-hidden className={`text-line-3 ${tight ? home : "max-sm:hidden"}`}>
        /
      </span>
    </>
  );
}
