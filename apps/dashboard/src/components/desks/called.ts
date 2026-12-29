import { useRosterRows } from "@/lib/bots-roster";
import { begun, deskName, NEW, type Desk } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { useWorkspace } from "@/lib/workspace-store";

/** What a desk is called wherever it's named: one being made that nobody named goes by what's on it. */
export function useCalled(): (d: Desk) => string {
  const { orgs } = useOrgs();
  const { projects } = useWorkspace();
  const bots = useRosterRows();
  return (d) => {
    if (d.id !== NEW || d.name.trim() || !begun(d)) return deskName(d, orgs);
    const whole = d.all.map((s) => (s === "personal" ? "Personal" : orgs.find((o) => o.id === s))).flatMap((o) => (typeof o === "string" ? o : o ? o.display_name || o.name : []));
    const one = projects.find((p) => d.projects.includes(p.id))?.name ?? bots.find((r) => d.bots.includes(r.bot.id))?.bot.display_name;
    return (whole.length ? whole.slice(0, 2).join(" and ") : (one ?? deskName(d, orgs))).slice(0, 32);
  };
}
