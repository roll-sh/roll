import type { ReactNode } from "react";
import { changeSwitcher, LOOKS, useDesks, type Look } from "@/lib/desks";
import { useCalled } from "./called";
import { DeskIcon } from "./desk-icon";
import { litOf } from "./sidebar-desks";

/** How the switcher at the sidebar's foot looks: each choice drawn with the person's own spaces. */
export function SwitcherLook() {
  const { switcher: w } = useDesks();
  return (
    <section aria-label="Switcher" className="mt-8">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <h3 className="mr-auto text-[13px] font-medium">Switcher</h3>
        <Pick label="Shape" options={[["Square", !w.round, () => changeSwitcher({ round: false })], ["Round", w.round, () => changeSwitcher({ round: true })]]} />
        <Pick label="Place" options={[["Bottom", !w.top, () => changeSwitcher({ top: false })], ["Top", w.top, () => changeSwitcher({ top: true })]]} />
      </div>
      <div className="mt-3 grid grid-cols-2 gap-3 md:grid-cols-4">
        {LOOKS.map((l) => (
          <button
            key={l.look}
            type="button"
            aria-pressed={w.look === l.look}
            onClick={() => changeSwitcher({ look: l.look })}
            className={`flex h-[124px] flex-col rounded-xl border bg-canvas p-3 text-left outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 ${w.look === l.look ? "border-accent" : "border-line-2 hover:border-line-3"}`}
          >
            <span className="grid min-h-0 flex-1 place-items-center overflow-hidden">
              <Sample look={l.look} round={w.round} />
            </span>
            <span className={`mt-2 text-[12px] ${w.look === l.look ? "text-fg" : "text-muted"}`}>{l.label}</span>
          </button>
        ))}
      </div>
    </section>
  );
}

function Pick({ label, options }: { label: string; options: [string, boolean, () => void][] }) {
  return (
    <div role="group" aria-label={label} className="inline-flex rounded-lg border border-line-2 bg-canvas p-0.5">
      {options.map(([name, on, act]) => (
        <button key={name} type="button" aria-pressed={on} onClick={act} className={`h-6 rounded-md px-2.5 text-[12px] transition-colors duration-150 ${on ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}>
          {name}
        </button>
      ))}
    </div>
  );
}

function Sample({ look, round }: { look: Look; round: boolean }): ReactNode {
  const { desks } = useDesks();
  const called = useCalled();
  const some = desks.slice(0, 3);
  return (
    <span aria-hidden className={`flex max-w-full gap-1 ${look === "list" ? "w-full flex-col" : look === "names" ? "justify-start" : "justify-center"}`}>
      {some.map((d, i) => {
        const named = look === "names" || look === "list" || (look === "open" && !i);
        return (
          <span
            key={d.id}
            className={`flex h-[22px] min-w-0 items-center ${round ? "rounded-full" : "rounded-[7px]"} ${look === "names" ? "shrink-0 px-1.5" : named ? "pr-2" : ""} ${i ? (look === "names" ? "bg-fg/[0.03] text-muted" : "text-subtle") : "text-fg"}`}
            style={i ? undefined : { background: litOf(d) }}
          >
            {look !== "names" && (
              <span className="grid size-[22px] shrink-0 place-items-center">
                <DeskIcon desk={d} size={12} />
              </span>
            )}
            {named && <span className="truncate text-[10.5px] font-medium">{called(d)}</span>}
          </span>
        );
      })}
    </span>
  );
}
