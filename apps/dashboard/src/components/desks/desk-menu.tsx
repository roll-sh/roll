import { useEffect } from "react";
import { goDesk, stepDesk } from "@/lib/desk-switch";
import { deskName, NEW, useDesks } from "@/lib/desks";
import { desktop } from "@/lib/desktop";
import { useOrgs } from "@/lib/org-scope";
import { openDesksOverview } from "./overview-open";

/** The desktop app's Desks menu: which there are, and what's picked in it. Nothing in a browser, nor in an app from before it. */
export function DeskMenu() {
  const s = useDesks();
  const { orgs } = useOrgs();
  const said = JSON.stringify(s.desks.map((d) => ({ id: d.id, name: deskName(d, orgs), current: d.id === s.current })));
  useEffect(() => {
    const app = desktop();
    if (app?.window === "main") app.setDesks?.(JSON.parse(said));
  }, [said]);
  useEffect(
    () =>
      desktop()?.onDesk?.((pick) => {
        if (pick.kind === "next") stepDesk(1);
        else if (pick.kind === "previous") stepDesk(-1);
        else if (pick.kind === "all") openDesksOverview();
        else goDesk(pick.kind === "new" ? NEW : pick.id);
      }),
    [],
  );
  return null;
}
