import { Building2, Layers, Pencil, SmilePlus, Trash2, UsersRound } from "lucide-react";
import { useState, type ReactNode } from "react";
import { deskSettings, goDesk, land, removeDesk } from "@/lib/desk-switch";
import { changeSwitcher, LOOKS, NEW, useDesks, type Desk, type Look } from "@/lib/desks";
import { Menu, MenuGroup, MenuGroupLabel, MenuItem, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuSeparator } from "../agents/ui/menu";
import { useOpening } from "../agents/ui/opening";
import { useOrgs } from "@/lib/org-scope";
import { managesOrg } from "@/lib/orgs-api";
import { openNewOrg, openOrg } from "../orgs/org-sheet-open";
import { useCalled } from "./called";
import { openDesksOverview } from "./overview-open";

/** What "Change icon" opens comes with the menu, so it's there at once. */
export { LooksPopup } from "./desk-looks";

/** A mark's menu (a click on the open one, a right-click on any): its picture, what's in it, how all of them look, delete it. */
export function MarkMenu({ desk, at, onLook, onClose }: { desk: Desk; at: Element | { x: number; y: number }; onLook: () => void; onClose: () => void }) {
  const s = useDesks();
  const name = useCalled()(desk);
  const { orgs } = useOrgs();
  const [anchor] = useState(at);
  const point = anchor instanceof Element ? null : anchor;
  return (
    <Menu {...useOpening(onClose)}>
      <MenuPopup
        aria-label={`${name}'s actions`}
        anchor={point ? { getBoundingClientRect: () => DOMRect.fromRect({ x: point.x, y: point.y, width: 0, height: 0 }) } : (anchor as Element)}
        side={s.switcher.top ? "bottom" : "top"}
        align="start"
        className="w-60"
      >
        <MenuItem onClick={onLook}>
          <SmilePlus className="size-3.5" />
          Change icon
        </MenuItem>
        {desk.id !== NEW && (
          <MenuItem onClick={() => land(desk.id, deskSettings(desk.id))}>
            <Pencil className="size-3.5" />
            Edit this space
          </MenuItem>
        )}
        {orgs
          .filter((o) => desk.all.includes(o.id as `org_${string}`))
          .map((o) => (
            <MenuItem key={o.id} onClick={() => openOrg(o.id)}>
              <UsersRound className="size-3.5" />
              <span className="truncate">
                {managesOrg(o.role) ? "Invite and manage people" : "People"}
                {desk.all.length > 1 && ` in ${o.display_name || o.name}`}
              </span>
            </MenuItem>
          ))}
        <MenuItem onClick={openDesksOverview}>
          <Layers className="size-3.5" />
          All spaces
        </MenuItem>
        <MenuSeparator />
        <MenuGroup>
          <MenuGroupLabel>Show spaces as</MenuGroupLabel>
          <MenuRadioGroup value={s.switcher.look} onValueChange={(look: Look) => changeSwitcher({ look })}>
            {LOOKS.map((l) => (
              <MenuRadioItem key={l.look} value={l.look} closeOnClick={false}>
                {l.label}
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuGroup>
        {desk.id !== NEW && s.desks.length > 1 && (
          <>
            <MenuSeparator />
            <MenuItem variant="destructive" onClick={() => removeDesk(desk)}>
              <Trash2 className="size-3.5" />
              Delete this space
            </MenuItem>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}

/** The "+" beside the marks: the two things that get a place of their own there, what each is for, and the way to change the open one (`desk`). */
export function AddMenu({ desk, at, top, onLook, onClose }: { desk?: Desk; at: Element; top: boolean; onLook: () => void; onClose: () => void }) {
  const [anchor] = useState(at);
  const called = useCalled();
  return (
    <Menu {...useOpening(onClose)}>
      <MenuPopup aria-label="Add" anchor={anchor} side={top ? "bottom" : "top"} align="end" className="w-60">
        <Choice icon={<Layers className="size-4" />} name="New space" about="Projects and bots you pick" act={() => goDesk(NEW)} />
        <Choice icon={<Building2 className="size-4" />} name="New organisation" about="Work with other people" act={openNewOrg} />
        {desk && desk.id !== NEW && (
          <>
            <MenuSeparator />
            <MenuItem onClick={onLook} className="gap-2.5">
              <SmilePlus className="mx-px size-3.5 shrink-0 text-muted" />
              <span className="truncate">Change {called(desk)}&apos;s icon</span>
            </MenuItem>
            <MenuItem onClick={() => land(desk.id, deskSettings(desk.id))} className="gap-2.5">
              <Pencil className="mx-px size-3.5 shrink-0 text-muted" />
              <span className="truncate">Edit {called(desk)}</span>
            </MenuItem>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}

const Choice = ({ icon, name, about, act }: { icon: ReactNode; name: string; about: string; act: () => void }) => (
  <MenuItem onClick={act} className="items-start gap-2.5 py-2">
    <span className="mt-px text-muted">{icon}</span>
    <span>
      <span className="block font-medium">{name}</span>
      <span className="mt-0.5 block text-[11.5px] text-subtle">{about}</span>
    </span>
  </MenuItem>
);
