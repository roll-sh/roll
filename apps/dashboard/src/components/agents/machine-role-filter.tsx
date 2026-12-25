/**
 * The canvas's filter by machines' roles and tags (docs/code/agents.md, "Roles"), next to Filter:
 * only there once a machine has one. Picks go in the view's filter (`roles`, `tags`), read against
 * each machine as it is now, so a machine given a role joins the filter at once.
 */

import { Tags } from "lucide-react";
import { useMemo } from "react";
import type { AgentsData } from "@/lib/agents-store";
import type { ViewFilter } from "@/lib/agents-views";
import { roleLabel, rolesAndTags } from "@/lib/machine-roles";
import { Menu, MenuCheckboxItem, MenuGroup, MenuGroupLabel, MenuPopup, MenuSeparator, MenuTrigger } from "./ui/menu";

const toggle = (list: string[] | undefined, v: string, on: boolean) => {
  const out = (list ?? []).filter((x) => x !== v);
  return on ? [...out, v] : out;
};

export function MachineRoleFilter({ data, filter, onChange }: { data: AgentsData; filter: ViewFilter; onChange: (f: ViewFilter) => void }) {
  const { roles, tags } = useMemo(() => rolesAndTags([...data.machines.values()].map((r) => r.value)), [data.machines]);
  const picked = (filter.roles?.length ?? 0) + (filter.tags?.length ?? 0);
  if (!roles.length && !tags.length && !picked) return null;
  return (
    <Menu>
      <MenuTrigger
        aria-label="Filter by machine role or tag"
        title="Machines by role or tag"
        data-role-filter
        className={`flex h-7 items-center gap-1 rounded-md px-2 text-[12px] transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg data-popup-open:bg-fg/[0.07] ${picked ? "text-fg" : "text-subtle"}`}
      >
        <Tags className="size-3.5" strokeWidth={1.75} aria-hidden />
        <span className="max-sm:sr-only @max-[840px]/views:sr-only group-data-crowded/views:@max-[1200px]/views:sr-only">Roles</span>
        {picked > 0 && <span className="font-mono text-[10.5px] text-accent tabular-nums">{picked}</span>}
      </MenuTrigger>
      <MenuPopup align="end" sideOffset={6} className="min-w-48">
        {roles.length > 0 && (
          <MenuGroup>
            <MenuGroupLabel>Role</MenuGroupLabel>
            {roles.map((r) => (
              <MenuCheckboxItem key={r} closeOnClick={false} checked={!!filter.roles?.includes(r)} onCheckedChange={(on) => onChange({ ...filter, roles: toggle(filter.roles, r, on) })}>
                {roleLabel(r)}
              </MenuCheckboxItem>
            ))}
          </MenuGroup>
        )}
        {roles.length > 0 && tags.length > 0 && <MenuSeparator />}
        {tags.length > 0 && (
          <MenuGroup>
            <MenuGroupLabel>Tag</MenuGroupLabel>
            {tags.map((t) => (
              <MenuCheckboxItem key={t} closeOnClick={false} checked={!!filter.tags?.some((x) => x.toLowerCase() === t.toLowerCase())} onCheckedChange={(on) => onChange({ ...filter, tags: toggle(filter.tags?.filter((x) => x.toLowerCase() !== t.toLowerCase()), t, on) })}>
                {t}
              </MenuCheckboxItem>
            ))}
          </MenuGroup>
        )}
      </MenuPopup>
    </Menu>
  );
}
