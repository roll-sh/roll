import { useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Check, ChevronDown, GitBranch, Search } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import "./nosql.css";

export type Pickable = { id: string; /** What it's called, for a screen reader. */ said: string; shown: ReactNode; depth: number; asleep: boolean; /** Open to nobody. */ closed?: boolean };

/** Chooses a branch by name; with many of them, by typing a part of it. `find` answers those a part of a name fits. */
export function BranchPick({ value, count, find: rows, pick }: { value: Pickable; count: number; find: (term: string) => Pickable[]; pick: (id: string) => void }) {
  const [open, show] = useState(false);
  const [term, find] = useState("");
  const [cursor, move] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const found = useMemo(() => rows(term), [rows, term]);
  useLayoutEffect(() => {
    list.current?.querySelector("[data-cursor=true]")?.scrollIntoView({ block: "nearest" });
  }, [cursor, open]);
  function choose(id: string) {
    pick(id);
    show(false);
  }
  if (count < 2)
    return (
      <strong className="ns-one">
        {value.shown}
      </strong>
    );
  return (
    <Popover
      open={open}
      onOpenChange={(to) => {
        show(to);
        find("");
        move(Math.max(0, found.findIndex((r) => r.id === value.id)));
      }}
    >
      <PopoverTrigger className="rp-place ns-branch" aria-label={"Branch " + value.said}>
        <GitBranch />
        <span>
          {value.shown}
        </span>
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup
        align="start"
        className="ns-pick"
        initialFocus={() => list.current}
        onKeyDown={(e) => {
          const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
          if (by) {
            e.preventDefault();
            move((i) => Math.max(0, Math.min(found.length - 1, i + by)));
          } else if (e.key === "Enter" && found[cursor]) {
            e.preventDefault();
            choose(found[cursor].id);
          }
        }}
      >
        <div ref={list} tabIndex={-1}>
          {count > 8 && (
            <label>
              <Search />
              <input
                autoFocus
                aria-label="Find a branch"
                placeholder="Find a branch"
                value={term}
                onChange={(e) => {
                  find(e.target.value);
                  move(0);
                }}
              />
            </label>
          )}
          <div role="listbox" aria-label="Branches">
            {found.map((d, i) => (
              <button key={d.id} role="option" aria-selected={d.id === value.id} data-cursor={i === cursor} style={{ paddingLeft: 9 + d.depth * 14 }} onPointerMove={() => i !== cursor && move(i)} onClick={() => choose(d.id)}>
                <GitBranch />
                <span>
                  {d.shown}
                </span>
                {(d.closed || d.asleep) && <small>{d.closed ? "Closed" : "Asleep"}</small>}
                {d.id === value.id && <Check />}
              </button>
            ))}
            {!found.length && <p>No branch has that name</p>}
          </div>
        </div>
      </PopoverPopup>
    </Popover>
  );
}
