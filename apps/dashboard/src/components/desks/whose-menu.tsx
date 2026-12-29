import { useState } from "react";
import { land } from "@/lib/desk-switch";
import type { Desk, DeskPage, Of } from "@/lib/desks";
import { pickable, putRow, rowsOf } from "@/lib/on-space";
import { useOrgs } from "@/lib/org-scope";
import { Menu, MenuCheckboxItem, MenuGroup, MenuGroupLabel, MenuPopup } from "../agents/ui/menu";
import { useOpening } from "../agents/ui/opening";
import { useMyHandle } from "./desk-icon";
import { OfIcon, placeHref } from "./whose";

const TITLES: Record<DeskPage, string> = { home: "Homes in this space", inbox: "Inboxes in this space", agents: "Workspaces in this space" };

/** Whose Homes (or inboxes, or Workspaces) a desk has, each on or off. One is always on: taking away the open one goes to the first that's left. */
export function WhoseMenu({ desk, page, at, open, onClose }: { desk: Desk; page: DeskPage; at: Element; open?: Of; onClose: () => void }) {
  const orgs = useOrgs();
  const me = useMyHandle();
  const [anchor] = useState(at);
  const rows = rowsOf(desk, page, orgs);
  return (
    <Menu {...useOpening(onClose)}>
      <MenuPopup anchor={anchor} align="end" className="w-(--anchor-width) min-w-52">
        <MenuGroup>
          <MenuGroupLabel>{TITLES[page]}</MenuGroupLabel>
          {pickable(desk, page, orgs).map(({ of, name }) => {
            const on = rows.includes(of);
            return (
              <MenuCheckboxItem
                key={of}
                checked={on}
                disabled={on && rows.length < 2}
                closeOnClick={false}
                className="data-disabled:opacity-100"
                onCheckedChange={(to) => {
                  const next = putRow(desk, page, orgs, of, to);
                  if (!to && of === open) land(desk.id, placeHref(desk, page, orgs, next[0], me, next));
                }}
              >
                <span className="flex min-w-0 items-center gap-2.5">
                  <span className={`grid size-[18px] shrink-0 place-items-center transition-colors duration-150 ${on ? "text-fg" : "text-muted"}`}>
                    <OfIcon desk={desk} page={page} of={of} size={15} />
                  </span>
                  <span className="min-w-0 truncate">{name}</span>
                </span>
              </MenuCheckboxItem>
            );
          })}
        </MenuGroup>
      </MenuPopup>
    </Menu>
  );
}
