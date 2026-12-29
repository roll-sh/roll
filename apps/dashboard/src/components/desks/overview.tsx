import { Building2, Plus, Trash2, X } from "lucide-react";
import { useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { flushSync } from "react-dom";
import { Link } from "@/components/link";
import { useRosterRows } from "@/lib/bots-roster";
import { deskKey } from "@/lib/desk-keys";
import { scrollStill, stillOf, takeStill } from "@/lib/desk-stills";
import { deskSettings, goDesk, land, NEW_DESK, removeDesk } from "@/lib/desk-switch";
import { botOn, deskName, endsIn, NEW, orderDesks, projectOn, useDesks, type Desk } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { useSession } from "@/lib/accounts-session";
import { useWorkspace } from "@/lib/workspace-store";
import { DialogSheet } from "../agents/ui/dialog";
import { Popover, PopoverPopup, PopoverTrigger } from "../agents/ui/popover";
import { openNewOrg, openOrg } from "../orgs/org-sheet-open";
import { RosterHead } from "../bots/sidebar-bots";
import { Portrait } from "../repo/avatar";
import { ProjectIcon } from "../workspace/project-icon";
import { moved } from "../workspace/reorder";
import { DeskIcon, LifeRing } from "./desk-icon";
import { Looks } from "./desk-looks";
import { SwitcherLook } from "./switcher-look";
import { setDesksOverview, useDesksOverview } from "./overview-open";

const close = () => setDesksOverview(false);
const tool = "grid size-7 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.07] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60";

/**
 * All the desks at once (docs/desks.md): each one's page as it was left, small, with what's on it.
 * A press goes there, a drag puts them in order, and each can be edited or deleted here. Under
 * them are the person's organisations, to look after or make, and how the switcher looks.
 */
export function DesksOverview() {
  const open = useDesksOverview();
  const s = useDesks();
  const orgs = useOrgs();
  const session = useSession();
  const user = session.status === "signed_in" ? session.user : null;
  const list = useRef<HTMLUListElement>(null);
  const drag = useGridDrag(list, (ids) => orderDesks(ids));
  // The open page as it is now, for its own card.
  const [, drawn] = useState(0);
  useLayoutEffect(() => {
    if (!open) return;
    if (s.current !== NEW) takeStill(s.current);
    drawn((n) => n + 1);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- as it opens
  }, [open]);
  const go = (id: string) => {
    close();
    goDesk(id);
  };
  return (
    <DialogSheet
      open={open}
      onClose={close}
      label="Spaces"
      className="row-start-2 flex max-h-[calc(100dvh-1.5rem)] w-[min(1000px,100%)] min-w-0 flex-col rounded-2xl border border-line-2 bg-sheet text-fg shadow-sheet inset-shadow-highlight"
    >
      <div
        className="min-h-0 overflow-y-auto p-5 sm:p-6"
        onKeyDown={(e) => {
          if (e.target instanceof HTMLInputElement) return;
          const n = /^[1-9]$/.test(e.key) && !e.metaKey && !e.altKey && !e.ctrlKey ? s.desks[Number(e.key) - 1] : null;
          if (n) go(n.id);
        }}
      >
        <header className="flex items-center gap-3">
          <h2 className="text-[17px] font-semibold tracking-[-0.035em]">Spaces</h2>
          <span className="text-[12px] text-subtle max-sm:hidden">Drag to put them in order</span>
          <button type="button" onClick={close} aria-label="Close" className={`${tool} ml-auto`}>
            <X className="size-4" />
          </button>
        </header>
        <ul ref={list} {...drag.on} className="mt-5 grid grid-cols-[repeat(auto-fill,minmax(210px,1fr))] gap-x-4 gap-y-6">
          {s.desks.map((d, i) => (
            <Card key={d.id} desk={d} index={i} on={d.id === s.current} open={open} alone={s.desks.length < 2} go={go} />
          ))}
          <li>
            <button
              type="button"
              onClick={() => (close(), s.desks.length > 1 ? goDesk(NEW) : land(NEW, NEW_DESK))}
              className="grid h-[136px] w-full place-items-center rounded-xl border border-dashed border-line-3 text-muted outline-none transition-colors duration-150 hover:border-subtle hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60"
            >
              <span className="flex flex-col items-center gap-2 text-[13px] font-medium">
                <Plus className="size-5" />
                New space
              </span>
            </button>
          </li>
        </ul>
        {drag.status}
        <section aria-label="Organisations" className="mt-8">
          <h3 className="text-[13px] font-medium">Organisations</h3>
          <ul className="mt-3 grid grid-cols-[repeat(auto-fill,minmax(210px,1fr))] gap-3">
            {orgs.orgs.map((o) => (
              <li key={o.id}>
                <button type="button" onClick={() => (close(), openOrg(o.id))} className={`${card} border-line-2 bg-canvas hover:border-line-3`}>
                  <Portrait name={o.name} size={28} org />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[13px] font-medium">{o.display_name || o.name}</span>
                    <span className="block truncate text-[11.5px] text-subtle">
                      {o.members} {o.members === 1 ? "person" : "people"}
                      {o.role && `, you're ${o.role === "member" ? "a" : "an"} ${o.role}`}
                    </span>
                  </span>
                </button>
              </li>
            ))}
            <li>
              <button type="button" onClick={() => (close(), openNewOrg())} className={`${card} border-dashed border-line-3 text-muted hover:border-subtle hover:text-fg`}>
                <span className="grid size-7 shrink-0 place-items-center">
                  <Building2 className="size-4.5" />
                </span>
                <span className="min-w-0">
                  <span className="block truncate text-[13px] font-medium">New organisation</span>
                  <span className="block truncate text-[11.5px] text-subtle">Share with other people</span>
                </span>
              </button>
            </li>
          </ul>
        </section>
        <SwitcherLook />
        {user && (
          <footer className="mt-7 border-t border-line pt-3.5 text-[12.5px] text-muted">
            <Link href={`/${user.handle}`} onClick={close} className="inline-flex h-8 items-center gap-2 rounded-lg px-2 transition-colors hover:bg-fg/[0.05] hover:text-fg">
              <Portrait name={user.handle} size={18} /> Your profile
            </Link>
          </footer>
        )}
      </div>
    </DialogSheet>
  );
}

const card = "group flex h-14 w-full items-center gap-3 rounded-xl border px-3.5 text-left outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/60";

const edit = "h-6 shrink-0 rounded-md border border-line-2 px-2 text-[11.5px] font-medium text-muted outline-none transition-colors duration-150 hover:border-line-3 hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60";

const SHOWN = 6;
function Card({ desk, index, on, open, alone, go }: { desk: Desk; index: number; on: boolean; open: boolean; alone: boolean; go: (id: string) => void }) {
  const orgs = useOrgs();
  const ws = useWorkspace();
  const bots = useRosterRows().filter((r) => botOn(desk, r.bot, orgs));
  const projects = ws.projects.filter((p) => projectOn(desk, p, orgs));
  const name = deskName(desk, orgs.orgs);
  const things = [...bots.map((r) => <RosterHead key={r.bot.id} row={r} size={20} />), ...projects.map((p) => <ProjectIcon key={p.id} project={p} className="size-[18px]" />)];
  const ends = endsIn(desk);
  const [looking, setLooking] = useState(false);
  return (
    <li data-card={desk.id} className="group/card relative min-w-0 rounded-xl data-lifted:z-10">
      <button
        type="button"
        onClick={() => go(desk.id)}
        aria-current={on || undefined}
        aria-label={`${name}${on ? ", the one you're on" : ""}`}
        aria-keyshortcuts="Alt+ArrowLeft Alt+ArrowRight"
        className={`relative block h-[136px] w-full overflow-hidden rounded-xl border bg-canvas outline-none transition-[border-color,translate,box-shadow] duration-200 ease-out-soft group-hover/card:-translate-y-0.5 focus-visible:ring-2 focus-visible:ring-accent/60 motion-reduce:transition-none ${on ? "border-accent" : "border-line-2 group-hover/card:border-line-3"}`}
      >
        <Small desk={desk} open={open} />
      </button>
      <div className="mt-2.5 flex h-7 items-center gap-2 px-0.5">
        <Popover open={looking} onOpenChange={setLooking}>
          <PopoverTrigger aria-label={`Change ${name}'s icon`} title="Change its icon" className="relative grid size-6 shrink-0 place-items-center rounded-md outline-none transition-colors duration-150 hover:bg-fg/[0.08] focus-visible:ring-2 focus-visible:ring-accent/60 data-popup-open:bg-fg/[0.08]">
            <DeskIcon desk={desk} size={desk.life ? 12 : 15} />
            <LifeRing desk={desk} />
          </PopoverTrigger>
          <PopoverPopup align="start" sideOffset={6}>
            <Looks desk={desk} />
          </PopoverPopup>
        </Popover>
        <span className="min-w-0 flex-1 truncate text-[13px] font-medium">{name}</span>
        <span className="font-mono text-[10.5px] text-subtle group-focus-within/card:hidden group-hover/card:hidden max-md:hidden">{deskKey(index)}</span>
        {!alone && (
          <button type="button" onClick={() => removeDesk(desk)} aria-label={`Delete the space ${name}`} title="Delete this space" className={`${tool} hidden shrink-0 group-focus-within/card:grid group-hover/card:grid max-md:grid`}>
            <Trash2 className="size-3.5" />
          </button>
        )}
        <button type="button" onClick={() => setLooking(true)} aria-haspopup="dialog" title="Change its icon" className={edit}>
          Icon
        </button>
        <button type="button" onClick={() => (close(), land(desk.id, deskSettings(desk.id)))} aria-label={`Edit ${name}`} className={edit}>
          Edit
        </button>
      </div>
      <div className="mt-0.5 flex h-6 items-center gap-1.5 px-0.5 text-[11.5px] text-subtle">
        {things.slice(0, SHOWN)}
        {things.length > SHOWN && <span className="tabular-nums">+{things.length - SHOWN}</span>}
        {!things.length && "Nothing on it yet"}
        {ends && <span className="ml-auto truncate">{ends}</span>}
      </div>
    </li>
  );
}

/** A desk's page, small: as it was left, or its icon where it wasn't open yet. */
function Small({ desk, open }: { desk: Desk; open: boolean }) {
  const box = useRef<HTMLSpanElement>(null);
  const still = open ? stillOf(desk.id) : undefined;
  useLayoutEffect(() => {
    const at = box.current;
    if (!at || !still) return;
    const scale = Math.max((at.parentElement?.clientWidth ?? 0) / still.width, 0.1);
    at.append(still.el);
    still.el.style.cssText = `position:absolute;left:0;top:${-still.top}px;width:${still.width}px;height:${still.height}px;border:0`;
    at.style.transform = `scale(${scale})`;
    scrollStill(still);
  }, [still]);
  return still ? (
    <span ref={box} inert aria-hidden className="pointer-events-none absolute top-0 left-0 block origin-top-left text-left" />
  ) : (
    <span className="grid size-full place-items-center text-muted">
      <DeskIcon desk={desk} size={30} />
    </span>
  );
}

/** Cards a person drags into their own order: the others make way as it passes. ⌥← and ⌥→ move the focused one. */
function useGridDrag(list: React.RefObject<HTMLUListElement | null>, onMove: (ids: string[]) => void) {
  const [said, setSaid] = useState("");
  const cards = () => [...(list.current?.querySelectorAll<HTMLElement>(":scope > [data-card]") ?? [])];
  const put = (from: number, to: number) => {
    const ids = cards().map((c) => c.dataset.card!);
    flushSync(() => {
      onMove(moved(ids, from, to));
      setSaid(`Moved to ${to + 1} of ${ids.length}`);
    });
  };
  const onPointerDown = (e: ReactPointerEvent) => {
    const all = cards();
    const card = (e.target as Element).closest<HTMLElement>("[data-card]");
    const from = card ? all.indexOf(card) : -1;
    const button = (e.target as Element).closest("button");
    if (from < 0 || e.button !== 0 || e.pointerType === "touch" || (button && button !== card!.firstElementChild)) return;
    const slots = all.map((c) => ({ x: c.offsetLeft, y: c.offsetTop, w: c.offsetWidth, h: c.offsetHeight }));
    const [x0, y0] = [e.clientX, e.clientY];
    let to = from;
    let on = false;
    const move = (ev: globalThis.PointerEvent) => {
      const [dx, dy] = [ev.clientX - x0, ev.clientY - y0];
      if (!on && Math.hypot(dx, dy) < 6) return;
      if (!on) {
        on = true;
        card!.dataset.lifted = "";
      }
      const [x, y] = [slots[from].x + dx, slots[from].y + dy];
      to = slots.reduce((best, s, i) => (Math.hypot(s.x - x, s.y - y) < Math.hypot(slots[best].x - x, slots[best].y - y) ? i : best), from);
      all.forEach((c, i) => {
        if (i === from) return void (c.style.transform = `translate(${dx}px, ${dy}px) scale(1.02)`);
        const at = slots[i > from && i <= to ? i - 1 : i < from && i >= to ? i + 1 : i];
        c.style.transition = "transform 180ms cubic-bezier(0.23, 1, 0.32, 1)";
        c.style.transform = at === slots[i] ? "" : `translate(${at.x - slots[i].x}px, ${at.y - slots[i].y}px)`;
      });
    };
    const end = (ev: Event) => {
      removeEventListener("pointermove", move);
      removeEventListener("pointerup", end);
      removeEventListener("pointercancel", end);
      if (!on) return;
      // Letting go isn't opening it.
      const swallow = (c: Event) => (c.preventDefault(), c.stopPropagation());
      addEventListener("click", swallow, { capture: true, once: true });
      setTimeout(() => removeEventListener("click", swallow, true), 0);
      const was = card!.getBoundingClientRect();
      for (const c of all) c.style.transition = c.style.transform = "";
      delete card!.dataset.lifted;
      if (ev.type === "pointerup" && to !== from) put(from, to);
      const now = card!.getBoundingClientRect();
      if (!matchMedia("(prefers-reduced-motion: reduce)").matches) card!.animate?.([{ transform: `translate(${was.left - now.left}px, ${was.top - now.top}px)` }, { transform: "none" }], { duration: 200, easing: "cubic-bezier(0.16, 1, 0.3, 1)" });
    };
    addEventListener("pointermove", move);
    addEventListener("pointerup", end);
    addEventListener("pointercancel", end);
  };
  const onKeyDown = (e: React.KeyboardEvent) => {
    if (!e.altKey || (e.key !== "ArrowLeft" && e.key !== "ArrowRight")) return;
    const all = cards();
    const from = all.findIndex((c) => c.contains(e.target as Node));
    const to = from + (e.key === "ArrowLeft" ? -1 : 1);
    if (from < 0 || to < 0 || to >= all.length) return;
    e.preventDefault();
    const focused = document.activeElement as HTMLElement | null;
    put(from, to);
    focused?.focus();
  };
  return {
    on: { onPointerDown, onKeyDown, onDragStart: (e: React.DragEvent) => e.preventDefault() },
    status: (
      <span role="status" className="sr-only">
        {said}
      </span>
    ),
  };
}
