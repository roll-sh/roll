import { Layers, Plus } from "lucide-react";
import { newWith } from "@/lib/desk-switch";
import { isOn, putOn, useDesks } from "@/lib/desks";
import type { Scope } from "@/lib/org-scope";
import { MenuCheckboxItem, MenuItem, MenuSeparator, MenuSub, MenuSubPopup, MenuSubTrigger } from "../agents/ui/menu";
import { useCalled } from "./called";
import { DeskIcon } from "./desk-icon";

/** In a project's or a bot's own menu: the spaces it's on, each a press away. */
export function OnDesks({ kind, id, scope }: { kind: "projects" | "bots"; id: string; scope: Scope }) {
  const { desks } = useDesks();
  const called = useCalled();
  return (
    <MenuSub>
      <MenuSubTrigger>
        <Layers className="size-3.5" />
        Spaces
      </MenuSubTrigger>
      <MenuSubPopup className="w-52">
        {desks.map((d) => (
          <MenuCheckboxItem key={d.id} checked={isOn(d, kind, id, scope)} onCheckedChange={(on) => putOn(d.id, kind, id, scope, on)} closeOnClick={false}>
            <span className="flex items-center gap-2">
              <span className="grid size-4 shrink-0 place-items-center">
                <DeskIcon desk={d} size={14} />
              </span>
              <span className="truncate">{called(d)}</span>
            </span>
          </MenuCheckboxItem>
        ))}
        <MenuSeparator />
        <MenuItem onClick={() => newWith(kind, id, scope)}>
          <Plus className="size-3.5" />
          New space with it
        </MenuItem>
      </MenuSubPopup>
    </MenuSub>
  );
}
