import { Plus } from "lucide-react";
import { Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { deskKey } from "@/lib/desk-keys";
import { deskMotion, goDesk, headTo, holdPager, land, pageFor, slide, stopSlide } from "@/lib/desk-switch";
import { begun, botOn, changeDesk, DeskOf, desksState, endsIn, hasLook, NEW, pagesOf, placeOn, projectOn, projectsWith, shownDesk, useDesk, useDesks, type Desk } from "@/lib/desks";
import { sideOf } from "@/lib/desk-stills";
import { holdHeads } from "@/lib/heads-held";
import { useNeedsYou } from "@/lib/home-waiting";
import { useWaiting } from "../access/use-waiting";
import { useOrgs } from "@/lib/org-scope";
import { useWorkspace } from "@/lib/workspace-store";
import { rowWants, useRosterRows } from "@/lib/bots-roster";
import { onDemand } from "../on-demand";
import { useCalled } from "./called";
import { DeskIcon, LifeRing } from "./desk-icon";
import { openNewOrg } from "../orgs/org-sheet-open";
import { openDesksOverview } from "./overview-open";

const MarkMenu = onDemand(() => import("./mark-menu").then((m) => m.MarkMenu));
const AddMenu = onDemand(() => import("./mark-menu").then((m) => m.AddMenu));
const LooksPopup = onDemand(() => import("./mark-menu").then((m) => m.LooksPopup));

/** Draw something each time the swipe moves, and once more whenever `deps` change. */
function useFollowing(draw: () => void, deps: readonly unknown[]) {
  const latest = useRef(draw);
  latest.current = draw;
  useEffect(() => deskMotion.subscribe(() => latest.current()), []);
  // eslint-disable-next-line react-hooks/exhaustive-deps -- the caller's
  useLayoutEffect(() => latest.current(), deps);
}

const near = (el: HTMLElement) => el.scrollLeft / (el.clientWidth || 1);

/**
 * The sidebar's middle for every desk, side by side: two fingers sideways (or a finger, on a phone)
 * go to the next one, and past the last is a new one. The browser scrolls it, so it follows the
 * hand and settles by itself; how far it is moves everything else (`deskMotion`). With one desk
 * there's nothing to swipe to, and it's only that.
 */
export function DeskPager({ children }: { children: (desk: Desk) => ReactNode }) {
  const s = useDesks();
  const all = pagesOf(s);
  const box = useRef<HTMLDivElement>(null);
  /** A mark further off: the ones between stand aside, so it's one slide wherever it goes. */
  const [jump, setJump] = useState<{ to: string; ids: string[] } | null>(null);
  const pages = jump ? all.filter((d) => jump.ids.includes(d.id)) : all;
  const at = Math.max(0, pages.findIndex((d) => d.id === s.current));
  const ids = pages.map((d) => d.id);
  /** The ones drawn: where it is and on either side. */
  const [seen, setSeen] = useState(s.current);
  const mid = Math.max(0, ids.indexOf(seen) < 0 ? at : ids.indexOf(seen));
  const idsNow = useRef(ids);
  idsNow.current = ids;
  const midNow = useRef(mid);
  midNow.current = mid;
  const moving = useRef(false);
  /** Somebody's fingers moved it since it was put where it is: only then is where it stops a desk to go to. */
  const hand = useRef(false);
  const place = (el: HTMLElement, i: number) => {
    hand.current = false;
    el.scrollLeft = Math.max(0, i) * el.clientWidth;
  };
  const here = (el: HTMLElement) => place(el, idsNow.current.indexOf(desksState().current));

  // Where it stands without anybody moving it.
  useLayoutEffect(() => {
    const el = box.current!;
    if (!jump) {
      moving.current = false;
      place(el, at);
      setSeen(s.current);
    }
  }, [at, ids.join(), s.current, jump]);

  useEffect(() => {
    const el = box.current!;
    let width = el.clientWidth;
    const resized = new ResizeObserver(() => {
      if (el.clientWidth === width) return;
      width = el.clientWidth;
      here(el);
    });
    resized.observe(el);
    let idle = 0;
    const settle = () => {
      if (moving.current || !el.clientWidth) return;
      // The browser moved it by itself (a page that came put it back where it had it).
      if (!hand.current) return here(el);
      const p = near(el);
      if (Math.abs(p - Math.round(p)) > 0.01) return;
      const id = idsNow.current[Math.round(p)];
      if (id) land(id);
      setJump(null);
    };
    const ends = "onscrollend" in window;
    const onScroll = () => {
      if (!el.clientWidth) return;
      if (hand.current) touch();
      if (!moving.current && !hand.current) return ends ? undefined : later();
      const p = Math.max(0, Math.min(idsNow.current.length - 1, near(el)));
      const i = Math.min(idsNow.current.length - 2, Math.floor(p));
      if (i < 0) return;
      const [from, to] = [idsNow.current[i], idsNow.current[i + 1]];
      const f = p - i;
      const rest = f < 0.002 ? from : f > 0.998 ? to : null;
      // One more is drawn only as it's about to show, never halfway: new content under a swipe makes Safari snap at once.
      if (rest === null && i + 1 > midNow.current + 1) setSeen(from);
      else if (rest === null && i < midNow.current - 1) setSeen(to);
      deskMotion.set(rest === desksState().current ? null : { from, to, f });
      if (!ends) later();
    };
    const later = () => {
      clearTimeout(idle);
      idle = window.setTimeout(settle, 120);
    };
    let still = 0;
    const touch = () => {
      hand.current = true;
      holdHeads(true);
      clearTimeout(still);
      still = window.setTimeout(holdHeads, 250, false);
    };
    const wheel = (e: WheelEvent) => void (Math.abs(e.deltaX) > Math.abs(e.deltaY) && touch());
    el.addEventListener("wheel", wheel, { passive: true });
    el.addEventListener("touchmove", touch, { passive: true });
    el.addEventListener("scroll", onScroll, { passive: true });
    if (ends) el.addEventListener("scrollend", settle);
    return () => {
      resized.disconnect();
      clearTimeout(idle);
      clearTimeout(still);
      holdHeads(false);
      el.removeEventListener("wheel", wheel);
      el.removeEventListener("touchmove", touch);
      el.removeEventListener("scroll", onScroll);
      el.removeEventListener("scrollend", settle);
    };
  }, []);

  // A mark, a key or the menu: the same way, by itself.
  useEffect(
    () =>
      holdPager((to) => {
        const el = box.current;
        if (!el?.clientWidth || getComputedStyle(el).visibility === "hidden" || !el.checkVisibility?.()) return false;
        setJump({ to, ids: [desksState().current, to] });
        return true;
      }),
    [],
  );
  useLayoutEffect(() => {
    if (!jump) return;
    const el = box.current!;
    const [a, b] = [desksState().current, jump.to].map((id) => idsNow.current.indexOf(id));
    const end = () => {
      headTo(null);
      moving.current = false;
      land(jump.to);
      setJump(null);
    };
    if (a < 0 || b < 0) return end();
    moving.current = true;
    el.style.scrollSnapType = "none";
    el.scrollLeft = a * el.clientWidth;
    slide((t) => (el.scrollLeft = (a + (b - a) * t) * el.clientWidth), end);
    // A hand on it takes over.
    const taken = () => {
      stopSlide();
      headTo(null);
      moving.current = false;
      hand.current = true;
      el.style.scrollSnapType = "";
    };
    el.addEventListener("pointerdown", taken);
    el.addEventListener("wheel", taken, { passive: true });
    return () => {
      el.removeEventListener("pointerdown", taken);
      el.removeEventListener("wheel", taken);
      el.style.scrollSnapType = "";
    };
  }, [jump]);

  return (
    <div className="relative isolate -mx-2.5 flex min-h-0 flex-1">
      <canvas data-desk-wave aria-hidden className="desk-wave absolute inset-0 -z-10 size-full" style={{ visibility: "hidden" }} />
      <div ref={box} data-desk-pager className="desk-pager flex min-h-0 min-w-0 flex-1">
        {pages.map((d, i) => (
          <div key={d.id} data-desk={d.id} inert={d.id !== s.current} aria-hidden={d.id !== s.current || undefined} className="flex w-full shrink-0 snap-start snap-always flex-col px-2.5">
            {Math.abs(i - mid) <= 1 || d.id === s.current ? <DeskOf.Provider value={d.id}>{children(d)}</DeskOf.Provider> : null}
          </div>
        ))}
      </div>
    </div>
  );
}

/** What was opened on a desk as it was left, in place of its middle (`children`): what the sidebar shows once they're back. */
export function SideAsLeft({ id, children }: { id: string; children: ReactNode }) {
  const box = useRef<HTMLDivElement>(null);
  const side = placeOn(id)?.href === pageFor(id) ? sideOf(id) : undefined;
  useLayoutEffect(() => {
    const at = box.current;
    if (!at || !side) return;
    at.replaceChildren(side);
    const list = side.querySelector("[data-scroll]");
    if (list) list.scrollTop = Number(side.dataset.wasAt ?? 0);
  }, [side]);
  return side ? <div ref={box} aria-hidden className="flex min-h-0 flex-1 flex-col" /> : children;
}

/** Whose sidebar it is, atop it: one name goes as the next comes. It opens all of them. */
export function DeskName() {
  const s = useDesks();
  const called = useCalled();
  const box = useRef<HTMLSpanElement>(null);
  const pages = pagesOf(s);
  /** Whose lists are under it: the one they came from, until one being made has something. */
  const shows = (id: string) => shownDesk(s, id) ?? pages[0];
  const on = called(shows(s.current));
  useFollowing(() => {
    const m = deskMotion.get();
    for (const el of box.current?.children ?? []) {
      const row = el as HTMLElement;
      const id = row.dataset.id!;
      // On to one with the same name on it: that one simply stays.
      const same = m && shows(m.from) === shows(m.to);
      const off = m ? (same ? (id === m.from ? 0 : 1) : id === m.from ? m.f : id === m.to ? 1 - m.f : 1) : id === s.current ? 0 : 1;
      row.style.opacity = String(Math.max(0, 1 - off * 2));
      row.style.transform = off && m ? `translateX(${(id === m.from ? -1 : 1) * off * 18}px)` : "";
    }
  }, [s.current, pages.map((d) => d.id).join()]);
  return (
    <button
      type="button"
      onClick={openDesksOverview}
      aria-haspopup="dialog"
      aria-label={`${on}. All spaces`}
      title="All spaces (G then D)"
      className="flex h-7 min-w-0 flex-1 items-center rounded-md px-1.5 text-left transition-colors hover:bg-fg/[0.04]"
    >
      <span ref={box} aria-hidden className="relative block h-5 min-w-0 flex-1 overflow-hidden">
        {pages.map((d) => (
          <span key={d.id} data-id={d.id} className="absolute inset-0 flex items-center gap-2 will-change-transform" style={{ opacity: d.id === s.current ? 1 : 0 }}>
            <span className="grid size-[18px] shrink-0 place-items-center">
              <DeskIcon desk={shows(d.id)} size={16} />
            </span>
            <span className="min-w-0 flex-1 truncate text-[12.5px] font-medium">{called(shows(d.id))}</span>
          </span>
        ))}
      </span>
    </button>
  );
}

/** The lit mark's ground: the desk's own colour, faintly. */
export const litOf = (d: Desk | undefined) => `color-mix(in oklab, ${d?.color ? `var(--id-${d.color}) 24%` : "var(--fg) 9%"}, transparent)`;

const MARK = 28;
const GAP = 2;
type Box = { x: number; y: number; w: number; h: number };
const between = (a: number, b: number, f: number) => a + (b - a) * f;

/**
 * The desks at the sidebar's foot, or over its lists: a mark each, the lit one sliding along with the
 * swipe. How they look is the person's choice (`Switcher`). A project or a bot dropped on one is on it,
 * and the open one's mark has the menu: its picture, what's in it. More than fit in the line go by with the swipe. At the
 * line's end is the way to make another, whose mark comes only with it: one line, with no heading over it.
 * Somebody with only their own desk and no organisation is told how to make one instead.
 */
export function DeskMarks({ top = false }: { top?: boolean }) {
  const s = useDesks();
  const called = useCalled();
  const { look, round } = s.switcher;
  const here = s.switcher.top === top;
  const orgs = useOrgs();
  const pages = [...s.desks, s.draft];
  const alone = s.desks.length < 2 && s.current !== NEW && !orgs.orgs.length;
  const nav = useRef<HTMLElement>(null);
  const lit = useRef<HTMLSpanElement>(null);
  /** How wide each name and each mark is. */
  const laid = useRef<{ names: Map<string, number>; marks: Map<string, number> }>({ names: new Map(), marks: new Map() });
  const [menu, setMenu] = useState<{ id: string; at: { x: number; y: number } | Element } | null>(null);
  const [adding, setAdding] = useState<Element | null>(null);
  const [looking, setLooking] = useState<string | null>(null);
  const waits = useWaits(s.desks);
  const names = pages.map(called);
  /** What a mark's width hangs on. */
  const drawn = pages.map((d, i) => [names[i], d.emoji, d.icon, !!d.image, !!d.life, begun(d)].join()).join("\n");

  /** Nothing is in the new one yet: it has no mark until they're on it. */
  const unmade = !begun(s.draft);

  const draw = () => {
    const [el, bar] = [lit.current, nav.current];
    if (!el || !bar) return;
    const m = deskMotion.get();
    const [from, to, f] = m ? [m.from, m.to, m.f] : [s.current, s.current, 0];
    const boxes = new Map<string, Box>();
    let at = 0;
    for (const row of bar.querySelectorAll<HTMLElement>("[data-takes]")) {
      const id = row.dataset.takes!;
      let w = laid.current.marks.get(id) ?? 0;
      if (look === "open") {
        // Each opens to its name as the one before closes.
        const wide = (id === from ? 1 - f : 0) + (id === to ? f : 0);
        const text = wide * (laid.current.names.get(id) ?? 0);
        const name = row.querySelector<HTMLElement>("[data-name]")!;
        name.style.width = `${text}px`;
        name.style.opacity = String(Math.max(0, wide * 2 - 1));
        w = MARK + text;
      }
      if (id === NEW) {
        // It opens as they come to it. In a list only once they're there: a taller foot would lay the lists out anew under the swipe.
        const there = !unmade || (look === "list" ? s.current === NEW : !m ? s.current === NEW : from === NEW || to === NEW);
        const shown = !there ? 0 : !unmade || !m || look === "list" ? 1 : from === NEW ? 1 - f : f;
        at -= GAP * (1 - shown);
        row.style.width = shown < 1 && look !== "list" ? `${w * shown}px` : "";
        row.style.marginLeft = shown < 1 && look !== "list" ? `${-GAP * (1 - shown)}px` : "";
        boxes.set(id, look === "list" ? { x: 0, y: at, w, h: MARK * shown } : { x: at, y: 0, w: w * shown, h: MARK });
        continue;
      }
      boxes.set(id, look === "list" ? { x: 0, y: at, w, h: MARK } : { x: at, y: 0, w, h: MARK });
      at += (look === "list" ? MARK : w) + GAP;
    }
    const [a, b] = [boxes.get(from), boxes.get(to)];
    if (!a || !b) return;
    // It stretches a little on its way.
    const grow = look === "icons" ? 10 * Math.sin(Math.PI * f) : 0;
    const x = between(a.x, b.x, f) - grow / 2;
    el.style.transform = `translate(${x}px, ${between(a.y, b.y, f)}px)`;
    el.style.width = `${between(a.w, b.w, f) + grow}px`;
    el.style.height = `${between(a.h, b.h, f)}px`;
    const [c, d] = [from, to].map((id) => litOf(pages.find((p) => p.id === id)));
    el.style.background = f ? `color-mix(in oklab, ${d} ${f * 100}%, ${c})` : c;
    // The lit one stays in the middle of a line that's longer than the sidebar.
    if (look !== "list" && bar.scrollWidth > bar.clientWidth) bar.scrollLeft = between(a.x + a.w / 2, b.x + b.w / 2, f) - bar.clientWidth / 2;
    edges();
  };
  /** Whether there's more of the line on either side: it fades there. */
  const edges = () => {
    const bar = nav.current;
    if (!bar) return;
    bar.toggleAttribute("data-less", bar.scrollLeft > 1);
    bar.toggleAttribute("data-more", bar.scrollLeft + bar.clientWidth < bar.scrollWidth - 1);
  };
  const measure = () => {
    const rows = [...(nav.current?.querySelectorAll<HTMLElement>("[data-takes]") ?? [])];
    laid.current = {
      names: new Map(rows.map((r) => [r.dataset.takes!, Math.min(116, r.querySelector<HTMLElement>("[data-text]")?.offsetWidth ?? 0)])),
      marks: new Map(rows.map((r) => [r.dataset.takes!, r.dataset.takes === NEW && unmade ? (look === "list" ? nav.current!.clientWidth : MARK) : r.offsetWidth])),
    };
  };
  const latest = useRef({ draw, measure });
  latest.current = { draw, measure };
  useEffect(() => {
    const again = () => (latest.current.measure(), latest.current.draw());
    // A drawer that opens, and the names in their own font.
    const sized = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(again);
    if (nav.current) sized?.observe(nav.current);
    void document.fonts?.ready.then(again);
    return () => sized?.disconnect();
  }, [here, alone]);
  useLayoutEffect(measure, [here, alone, look, round, drawn]);
  useFollowing(draw, [here, alone, look, round, s.current, drawn, pages.map((d) => d.color).join()]);

  if (!here) return null;
  if (alone)
    return orgs.status === "ready" ? (
      <button type="button" onClick={openNewOrg} className={`sheet-row flex h-8 shrink-0 items-center gap-2.5 rounded-lg px-2 text-[12.5px] text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.035] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-inset ${top ? "mb-3" : "my-1"}`}>
        <Plus className="mx-[5px] size-4" />
        New organisation
      </button>
    ) : null;
  const corner = round ? "rounded-full" : "rounded-[9px]";
  const asked = menu && pages.find((d) => d.id === menu.id);
  const looked = pages.find((d) => d.id === looking);
  return (
    <section aria-label="Your spaces" className={`flex shrink-0 items-start gap-0.5 ${top ? "mb-3" : "mt-2 mb-1.5"}`}>
      <nav
        ref={nav}
        aria-label="Spaces"
        onScroll={edges}
        className={`group/marks relative flex min-w-0 flex-1 gap-0.5 [scrollbar-width:none] ${look === "list" ? "max-h-48 flex-col overflow-y-auto" : "overflow-x-auto overscroll-x-contain data-less:mask-l-from-[calc(100%-20px)] data-more:mask-r-from-[calc(100%-20px)]"}`}
      >
        <span ref={lit} aria-hidden className={`absolute top-0 left-0 size-7 inset-shadow-highlight ${corner}`} />
        {pages.map((d, i) => {
          const name = names[i];
          const on = d.id === s.current;
          const ends = endsIn(d);
          const wait = !on && waits.has(d.id);
          const key = d.id === NEW ? "" : deskKey(i);
          const adds = d.id === NEW && unmade;
          const named = look === "list" || (look === "names" && !adds);
          // Beside its name, only a picture that says more than the name does.
          const pictured = look !== "names" || adds || hasLook(d) || !!d.life;
          return (
            <button
              key={d.id}
              type="button"
              data-takes={d.id}
              inert={adds && !on}
              aria-hidden={(adds && !on) || undefined}
              onClick={(e) => {
                if (!on) return goDesk(d.id);
                // Its picture, where its name is beside it, is what changes the picture; the rest has the menu.
                if (look !== "icons" && (e.target as Element).closest("[data-picture]")) return setLooking(d.id);
                setMenu({ id: d.id, at: e.currentTarget });
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                setMenu({ id: d.id, at: { x: e.clientX, y: e.clientY } });
              }}
              aria-current={on || undefined}
              aria-haspopup={on ? "menu" : undefined}
              aria-label={`${name}${wait ? ", something waits for you" : ""}`}
              title={[name + (key && ` (${key})`), ends, on && "Press to change it", wait && "Something waits for you"].filter(Boolean).join(" · ")}
              className={`relative flex min-w-0 ${adds ? "overflow-hidden" : ""} ${adds && !on ? (look === "list" ? "-mt-0.5 h-0" : "-ml-0.5 h-7 w-0") : "h-7"} shrink-0 items-center text-[12px] font-medium outline-none transition-[color,opacity,background-color] duration-200 focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-inset data-over:bg-accent/20 data-over:ring-1 data-over:ring-accent data-over:ring-inset data-over:text-fg data-over:opacity-100 ${corner} ${on ? "text-fg" : "text-subtle opacity-85 hover:text-fg hover:opacity-100"} ${look === "names" && named ? `max-w-36 ${pictured ? "pr-2" : "px-[7px]"} ${on ? "" : "bg-fg/[0.035]"}` : ""}`}
            >
              {pictured && (
                <span data-picture title={on && look !== "icons" ? "Change its icon" : undefined} className={`relative grid h-7 shrink-0 place-items-center ${on && look !== "icons" ? "transition-opacity duration-150 hover:opacity-60" : ""} ${look === "names" && !adds && !d.life ? "w-[25px]" : "w-7"}`}>
                  <DeskIcon desk={d} size={d.life ? 13 : 15} />
                  <LifeRing desk={d} />
                </span>
              )}
              {wait && <i aria-hidden className={`absolute top-0.5 size-1.5 rounded-full bg-accent ring-2 ring-bg ${look === "names" ? "right-0.5" : "left-5"}`} />}
              {look === "open" ? (
                // Its width is the swipe's (`draw`), and goes with it when they look another way.
                <span key="open" data-name className="block overflow-hidden text-left whitespace-nowrap" style={{ width: 0 }}>
                  <span data-text className="inline-block max-w-[116px] truncate pr-2.5 align-top">
                    {name}
                  </span>
                </span>
              ) : (
                named && <span key="name" className="min-w-0 truncate text-left">{name}</span>
              )}
              {look === "list" && key && <span className="ml-auto pr-2 pl-2 font-mono text-[10px] font-normal text-subtle">{key}</span>}
            </button>
          );
        })}
        {asked && (
          <Suspense fallback={null}>
            <MarkMenu desk={asked} at={menu.at} onLook={() => setLooking(asked.id)} onClose={() => setMenu(null)} />
          </Suspense>
        )}
      </nav>
      <button
        type="button"
        data-takes={NEW}
        onClick={(e) => setAdding(e.currentTarget)}
        aria-haspopup="menu"
        aria-label="New space or organisation"
        title="New space or organisation"
        className="mr-1.5 grid h-7 w-6 shrink-0 place-items-center rounded-[9px] text-muted outline-none transition-colors hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-inset data-over:bg-accent/20 data-over:text-fg data-over:ring-1 data-over:ring-accent data-over:ring-inset"
      >
        <Plus className="size-3.5" />
      </button>
      <Suspense fallback={null}>
        {adding && <AddMenu desk={pages.find((d) => d.id === s.current)} at={adding} top={top} onLook={() => setLooking(s.current)} onClose={() => setAdding(null)} />}
        {looked && <LooksPopup desk={looked} at={() => nav.current?.querySelector(`[data-takes="${looked.id}"]`) ?? null} side={top ? "bottom" : "top"} onClose={() => setLooking(null)} />}
      </Suspense>
    </section>
  );
}

/** The desks something waits on: a bot with something for them, a request, an alert or a preview in a project. */
function useWaits(desks: readonly Desk[]): ReadonlySet<string> {
  const orgs = useOrgs();
  const ws = useWorkspace();
  const needs = useNeedsYou();
  const asked = new Set(useWaiting().requests.flatMap((a) => projectsWith(a.resource, ws.projects).map((p) => p.id)));
  const bots = useRosterRows().filter((r) => rowWants(r) > 0);
  const projects = ws.projects.filter((p) => {
    const n = needs.get(p.id);
    return asked.has(p.id) || (n && (n.alerts.length > 0 || n.previews > 0));
  });
  return new Set(desks.filter((d) => bots.some((r) => botOn(d, r.bot, orgs)) || projects.some((p) => projectOn(d, p, orgs))).map((d) => d.id));
}

/** Under a temporary desk's lists: how long it has, and the way to have it for good. */
export function DeskEnds() {
  const desk = useDesk();
  const ends = endsIn(desk);
  const stay = useCallback(() => changeDesk(desk.id, { life: undefined }), [desk.id]);
  if (!ends || desk.id === NEW) return null;
  return (
    <p className="mt-5 px-2 text-[11.5px] text-subtle">
      {ends}.{" "}
      <button type="button" onClick={stay} className="text-muted underline-offset-2 hover:text-fg hover:underline">
        Keep it
      </button>
    </p>
  );
}
