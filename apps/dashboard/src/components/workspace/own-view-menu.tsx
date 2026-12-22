import { Fragment } from "react";
import { Menu, MenuCheckboxItem, MenuGroup, MenuGroupLabel, MenuPopup, MenuSeparator } from "@/components/agents/ui/menu";
import { noticeFailed } from "@/lib/notice";
import type { Org } from "@/lib/orgs-api";
import { isPinned, pin, unpin } from "@/lib/shortcuts";
import type { Shortcut, WorkspaceProject } from "@/lib/workspace-api";

/**
 * What the person's own view shows from their orgs: each org whole, or its projects one by one
 * (all of them while the org is). It stays open while they pick.
 */
export function OwnViewMenu({ at, orgs, projects, list, onClose }: { at: Element; orgs: Org[]; projects: WorkspaceProject[]; list: Shortcut[]; onClose: () => void }) {
  const set = (kind: "org" | "project", ref: string, name: string) => (on: boolean) =>
    void (on ? pin(kind, ref) : unpin(kind, ref)).catch((e) => noticeFailed(on ? `Couldn't show ${name}` : `Couldn't hide ${name}`, e));
  return (
    <Menu defaultOpen onOpenChange={(o) => o || onClose()}>
      <MenuPopup aria-label="What shows in your view" anchor={at} align="start" className="w-60">
        {orgs.map((o, i) => {
          const name = o.display_name || o.name;
          const whole = isPinned({ list }, "org", o.id);
          return (
            <Fragment key={o.id}>
              {i > 0 && <MenuSeparator />}
              <MenuGroup>
                <MenuGroupLabel>{name}</MenuGroupLabel>
                <MenuCheckboxItem checked={whole} onCheckedChange={set("org", o.id, name)}>
                  All its projects, new ones too
                </MenuCheckboxItem>
                {projects
                  .filter((p) => p.owner === o.id)
                  .map((p) => (
                    <MenuCheckboxItem key={p.id} checked={whole || isPinned({ list }, "project", p.id)} disabled={whole} onCheckedChange={set("project", p.id, p.name)}>
                      {p.name}
                    </MenuCheckboxItem>
                  ))}
              </MenuGroup>
            </Fragment>
          );
        })}
      </MenuPopup>
    </Menu>
  );
}
