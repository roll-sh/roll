import { DotField } from "@roll/brand";
import { Check, Container, House, Inbox } from "lucide-react";
import { useRef } from "react";
import { useRosterRows } from "@/lib/bots-roster";
import { goDesk, land, removeDesk } from "@/lib/desk-switch";
import { changeDesk, DAY_MS, DESK_PAGES, deskBefore, deskById, endsIn, isOn, makeDesk, NEW, placeOn, putAll, putOn, scopeOfName, scopeOfProject, scopesOfProject, useDesks } from "@/lib/desks";
import { pickable, putRow, rowsOf } from "@/lib/on-space";
import { useOrgs, type Scope } from "@/lib/org-scope";
import { useWorkspace } from "@/lib/workspace-store";
import { RosterHead } from "../bots/sidebar-bots";
import { openNewOrg } from "../orgs/org-sheet-open";
import { Portrait } from "../repo/avatar";
import { ProjectIcon } from "../workspace/project-icon";
import { useCalled } from "./called";
import { DeskCards, type Thing } from "./desk-cards";
import { useMyHandle } from "./desk-icon";
import { OfIcon, PAGE_NAMES } from "./whose";

const ICONS = { home: House, inbox: Inbox, agents: Container };

const LASTS = [
  { days: 0, label: "Always" },
  { days: 1, label: "A day" },
  { days: 7, label: "A week" },
  { days: 30, label: "A month" },
];
const chip =
  "inline-flex h-8 max-w-full items-center gap-2 rounded-lg border pr-2.5 pl-1.5 text-[12.5px] transition-[background-color,border-color,color,opacity] duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/60";

/**
 * What's on a desk and how long it stays (docs/desks.md); its name and picture are in the page's bar
 * (`DeskTitle`). The page is the desk: what's picked from the tray under it comes to stand on it. The one being made and one
 * that's there are the same form; each change shows in the sidebar beside it as it's made, so
 * there's nothing to save.
 */
export function DeskForm({ id }: { id: string }) {
  const s = useDesks();
  const orgs = useOrgs();
  const ws = useWorkspace();
  const bots = useRosterRows();
  const me = useMyHandle();
  const called = useCalled();
  const tray = useRef<HTMLElement>(null);
  const desk = deskById(s, id);
  if (!desk) return <p className="p-6 text-[13px] text-muted">This space isn&apos;t here any more.</p>;
  const making = id === NEW;
  const owners: { scope: Scope; name: string; handle: string }[] = [{ scope: "personal", name: "Personal", handle: me }, ...orgs.orgs.map((o) => ({ scope: o.id as Scope, name: o.display_name || o.name, handle: o.name }))];
  const groups = owners.map((o) => ({
    ...o,
    projects: ws.projects.filter((p) => scopeOfProject(p, orgs) === o.scope),
    bots: bots.filter((r) => scopeOfName(r.bot.owner, orgs.orgs) === o.scope),
  }));
  const empty = !desk.all.length && !desk.projects.length && !desk.bots.length;
  const done = () => {
    if (!making) return land(id, placeOn(id)?.href ?? "/dashboard");
    // Called what's on it, where nobody gave it a name.
    if (!desk.name.trim() && desk.all.length !== 1) changeDesk(NEW, { name: called(desk) });
    const made = makeDesk();
    land(made, "/dashboard");
  };

  const things: Thing[] = [
    ...groups.flatMap((g) => g.bots.filter((r) => isOn(desk, "bots", r.bot.id, g.scope)).map((r) => ({ id: r.bot.id, name: r.bot.display_name || r.bot.handle, owner: g.name, bot: r, off: () => putOn(id, "bots", r.bot.id, g.scope, false) }))),
    ...groups.flatMap((g) => g.projects.filter((p) => isOn(desk, "projects", p.id, scopesOfProject(p, orgs))).map((p) => ({ id: p.id, name: p.name, owner: g.name, project: p, off: () => putOn(id, "projects", p.id, scopesOfProject(p, orgs), false) }))),
  ];

  return (
    <>
      <DotField spacing={22} radius={120} className="text-muted" />
      <form
        className="relative h-full overflow-y-auto"
        onSubmit={(e) => {
          e.preventDefault();
          if (!empty) done();
        }}
      >
        <div className="flex min-h-full flex-col gap-7 p-3">
          <div className="relative flex-1 px-1 pt-3 sm:px-4 sm:pt-5">
            {!things.length && (
              <>
                <Ghosts />
                <div className="fade-in absolute inset-0 grid place-content-center px-6 text-center max-md:relative max-md:h-[152px]">
                  <div className="space-y-1 bg-canvas shadow-[0_0_24px_24px_var(--color-canvas)]">
                    <p className="text-[17px] font-semibold tracking-[-0.035em]">Pick what goes in it</p>
                    <p className="text-[13px] text-muted">Your own bots and projects, and your organisations&apos;.</p>
                  </div>
                </div>
              </>
            )}
            <DeskCards things={things} ws={ws} tray={tray} />
          </div>

          <section ref={tray} aria-label="What's on it" className="z-10 flex flex-col rounded-2xl border border-line-2 bg-sheet shadow-pop inset-shadow-highlight md:sticky md:bottom-3 md:max-h-[52svh]">
            <div className="grid min-h-0 grid-cols-[repeat(auto-fit,minmax(min(100%,270px),1fr))] gap-px overflow-hidden rounded-t-2xl bg-line md:overflow-y-auto">
              {groups.map((g) => {
                const every = desk.all.includes(g.scope);
                const items = [...g.projects.map((p) => p.id), ...g.bots.map((r) => r.bot.id)];
                return (
                  <div key={g.scope} className="bg-sheet p-4 sm:p-5">
                    <button type="button" role="checkbox" aria-checked={every} onClick={() => putAll(id, g.scope, !every, items)} className="group flex w-full items-center gap-2.5 rounded-lg text-left outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
                      <Portrait name={g.handle} size={24} org={g.scope !== "personal"} />
                      <span className="min-w-0 flex-1 truncate text-[14px] font-medium">{g.name}</span>
                      <span className={`text-[12px] transition-colors ${every ? "text-fg" : "text-muted group-hover:text-fg"}`}>Everything</span>
                      <span className={`grid size-[18px] place-items-center rounded-[6px] border transition-colors duration-150 ${every ? "border-accent bg-accent text-white" : "border-line-3 group-hover:border-subtle"}`}>{every && <Check className="size-3.5" strokeWidth={3} />}</span>
                    </button>
                    <div className="mt-3.5 flex flex-wrap gap-1.5">
                      {g.bots.map((r) => (
                        <Item key={r.bot.id} id={r.bot.id} on={isOn(desk, "bots", r.bot.id, g.scope)} onPress={(on) => putOn(id, "bots", r.bot.id, g.scope, on)} name={r.bot.display_name || r.bot.handle}>
                          <RosterHead row={r} size={22} />
                        </Item>
                      ))}
                      {g.projects.map((p) => (
                        <Item key={p.id} id={p.id} on={isOn(desk, "projects", p.id, scopesOfProject(p, orgs))} onPress={(on) => putOn(id, "projects", p.id, scopesOfProject(p, orgs), on)} name={p.name}>
                          <ProjectIcon project={p} className="size-5" />
                        </Item>
                      ))}
                      {!items.length && <p className="text-[12.5px] text-subtle">Nothing here yet</p>}
                    </div>
                  </div>
                );
              })}
            </div>

            {orgs.status === "ready" && !orgs.orgs.length && (
              <p className="border-t border-line-2 px-4 py-3 text-[12.5px] text-muted sm:px-5">
                Working with others?{" "}
                <button type="button" onClick={openNewOrg} className="font-medium text-accent outline-none hover:underline focus-visible:underline">
                  Make an organisation
                </button>
              </p>
            )}
            {orgs.orgs.length > 0 && (
              <div className="grid shrink-0 grid-cols-[repeat(auto-fit,minmax(min(100%,270px),1fr))] gap-px border-t border-line-2 bg-line">
                {DESK_PAGES.map((page) => {
                  const Icon = ICONS[page];
                  const rows = rowsOf(desk, page, orgs);
                  return (
                    <div key={page} role="group" aria-label={`Whose ${PAGE_NAMES[page]} it shows`} className="bg-sheet px-4 py-3.5 sm:px-5">
                      <p className="flex items-center gap-2 text-[12.5px] text-muted">
                        <Icon className="size-3.5 shrink-0" />
                        {PAGE_NAMES[page]}
                      </p>
                      <div className="mt-2.5 flex flex-wrap gap-1.5">
                        {pickable(desk, page, orgs).map(({ of, name }) => (
                          <Item key={of} id={of} on={rows.includes(of)} onPress={(on) => putRow(desk, page, orgs, of, on)} name={name}>
                            <OfIcon desk={desk} page={page} of={of} size={15} />
                          </Item>
                        ))}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
            <footer className="flex flex-wrap items-center gap-x-3 gap-y-3 border-t border-line-2 px-4 py-3 sm:px-5">
              <span id="desk-lasts" className="text-[12.5px] text-muted">
                Keep it
              </span>
              <div role="group" aria-labelledby="desk-lasts" className="inline-flex rounded-lg border border-line-2 bg-canvas p-0.5">
                {LASTS.map(({ days, label }) => {
                  const on = desk.life ? Math.round((desk.life.to - desk.life.from) / DAY_MS) === days : !days;
                  return (
                    <button
                      key={days}
                      type="button"
                      aria-pressed={on}
                      onClick={() => changeDesk(id, { life: days ? { from: Date.now(), to: Date.now() + days * DAY_MS } : undefined })}
                      className={`h-7 rounded-md px-3 text-[12.5px] whitespace-nowrap transition-colors duration-150 max-sm:px-2.5 ${on ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
                    >
                      {label}
                    </button>
                  );
                })}
              </div>
              {desk.life && <p className="fade-in text-[12px] text-subtle">{making ? "Then the space goes. What was in it stays." : `${endsIn(desk)}. What was in it stays.`}</p>}
              <span className="ml-auto flex items-center gap-1.5">
                {making ? (
                  <button type="button" onClick={() => goDesk(deskBefore())} className="h-9 rounded-lg px-3 text-[13px] text-muted transition-colors hover:text-fg">
                    Not now
                  </button>
                ) : (
                  s.desks.length > 1 && (
                    <button type="button" onClick={() => removeDesk(desk)} className="h-9 rounded-lg px-3 text-[13px] text-muted transition-colors hover:text-danger">
                      Delete space
                    </button>
                  )
                )}
                <button type="submit" disabled={empty} className="h-9 rounded-lg bg-fg px-4 text-[13px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
                  {making ? "Make space" : "Done"}
                </button>
              </span>
            </footer>
          </section>
        </div>
      </form>
    </>
  );
}

/** Where things will stand, before there are any. */
const Ghosts = () => (
  <div aria-hidden className="pointer-events-none absolute inset-0 flex flex-col gap-3 overflow-hidden px-1 pt-3 [mask-image:radial-gradient(120%_130%_at_0_0,#000_10%,transparent_75%)] sm:px-4 sm:pt-5">
    {[
      [196, 296, 296, 196, 296],
      [296, 196, 296, 296, 196],
      [196, 296, 196, 296, 296],
    ].map((row, y) => (
      <div key={y} className={`flex shrink-0 gap-3 ${y ? "max-md:hidden" : ""}`}>
        {row.map((width, x) => (
          <span key={x} className="h-[152px] shrink-0 rounded-xl border border-dashed border-line-3 bg-canvas md:h-[216px]" style={{ width }} />
        ))}
      </div>
    ))}
  </div>
);

function Item({ id, on, onPress, name, children }: { id: string; on: boolean; onPress: (on: boolean) => void; name: string; children: React.ReactNode }) {
  return (
    <button type="button" data-item={id} aria-pressed={on} onClick={() => onPress(!on)} className={`${chip} ${on ? "border-accent/60 bg-accent/10 text-fg" : "border-line-2 text-soft hover:border-line-3 hover:bg-fg/[0.04] hover:text-fg"}`}>
      <span className="grid size-[22px] shrink-0 place-items-center">{children}</span>
      <span className="min-w-0 truncate">{name}</span>
    </button>
  );
}
