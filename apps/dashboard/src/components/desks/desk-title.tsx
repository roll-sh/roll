import { ChevronDown } from "lucide-react";
import { useRosterRows } from "@/lib/bots-roster";
import { begun, botOn, changeDesk, deskById, NEW, projectOn, useDesks } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { useWorkspace } from "@/lib/workspace-store";
import { Popover, PopoverPopup, PopoverTrigger } from "../agents/ui/popover";
import { useCalled } from "./called";
import { DeskIcon } from "./desk-icon";
import { Looks } from "./desk-looks";
import { litOf } from "./sidebar-desks";

/** A desk's page in its bar: its picture, which opens the ones to pick from, and its name, to type over. */
export function DeskTitle({ id }: { id: string }) {
  const desk = deskById(useDesks(), id);
  const called = useCalled();
  const orgs = useOrgs();
  const { projects } = useWorkspace();
  const bots = useRosterRows();
  if (!desk) return "Space";
  const hint = id === NEW && !begun(desk) ? "Name your space" : called({ ...desk, name: "" });
  const has = said(bots.filter((r) => botOn(desk, r.bot, orgs)).length, projects.filter((p) => projectOn(desk, p, orgs)).length);
  return (
    <>
      <Popover>
        <PopoverTrigger
          aria-label="Its picture and colour"
          title="Pick an icon, an emoji, a picture of yours or a colour"
          className="group flex h-8 shrink-0 items-center gap-1 rounded-lg pr-1.5 pl-0.5 outline-none transition-colors duration-150 hover:bg-fg/[0.05] focus-visible:ring-2 focus-visible:ring-accent/60 data-popup-open:bg-fg/[0.06]"
        >
          <span className="grid size-7 place-items-center rounded-[8px]" style={desk.color ? { background: litOf(desk) } : undefined}>
            <DeskIcon desk={desk} size={16} />
          </span>
          <span className="text-[12.5px] font-normal text-muted transition-colors group-hover:text-fg max-md:hidden">Change icon</span>
          <ChevronDown className="size-3.5 text-subtle transition-colors group-hover:text-fg" />
        </PopoverTrigger>
        <PopoverPopup align="start" sideOffset={6}>
          <Looks desk={desk} />
        </PopoverPopup>
      </Popover>
      {/* As wide as what's in it: the text under it is what gives the field its width. */}
      <span className="relative -ml-0.5 grid h-8 min-w-0 items-center rounded-lg px-1.5 text-[14px] tracking-[-0.01em] bg-fg/[0.04] transition-colors duration-150 focus-within:bg-fg/[0.07] hover:bg-fg/[0.07]">
        <span aria-hidden className="invisible truncate whitespace-pre">
          {desk.name || hint}{" "}
        </span>
        <input
          value={desk.name}
          onChange={(e) => changeDesk(id, { name: e.target.value })}
          onKeyDown={(e) => (e.key === "Enter" || e.key === "Escape") && e.currentTarget.blur()}
          placeholder={hint}
          aria-label="Name"
          title="Rename"
          maxLength={32}
          autoComplete="off"
          // eslint-disable-next-line jsx-a11y/no-autofocus -- it's what the page is for
          autoFocus={id === NEW && typeof matchMedia !== "undefined" && matchMedia("(pointer: fine)").matches}
          className={`absolute inset-0 w-full bg-transparent px-1.5 font-medium outline-none ${id === NEW ? "placeholder:text-muted" : "placeholder:text-fg"}`}
        />
      </span>
      {has && <span className="ml-1 truncate text-[12.5px] font-normal text-subtle max-md:hidden">{has}</span>}
    </>
  );
}

/** What's on it, in words. */
function said(bots: number, projects: number): string {
  const n = (k: number, one: string) => (k ? [`${k} ${one}${k > 1 ? "s" : ""}`] : []);
  return [...n(bots, "bot"), ...n(projects, "project")].join(", ");
}
