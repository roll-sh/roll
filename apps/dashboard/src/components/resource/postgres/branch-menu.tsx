import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, GitBranch, Search } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import type { Branch } from "@/lib/roll-api";
import { calledBranch, keptFrom, untilOf, useDb } from "./data";

/** A branch by its name, or by what it's of where a restore kept it: "main until Dec 23, 21:16". */
export function Named({ branch }: { branch: Branch }) {
  const { db } = useDb();
  const kept = keptFrom(branch);
  if (!kept) return branch.name;
  return (
    <>
      {kept.of} <em>until {untilOf(kept.at, db.branches)}</em>
    </>
  );
}

/** Chooses a branch by name; with many of them, by typing a part of it. */
export function BranchMenu({ value, pick }: { /** The page's own when left out. */ value?: Branch; pick?: (b: Branch) => void }) {
  const { db, branch, pick: visit } = useDb();
  const selected = value ?? branch;
  const [open, show] = useState(false);
  const [term, find] = useState("");
  const [cursor, move] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const all = db.branches;
  const found = useMemo(() => {
    const awake = (b: Branch) => Number(b.endpoint?.state !== "suspended");
    return all.filter((b) => `${b.name} ${keptFrom(b) ? "until" : ""}`.toLowerCase().includes(term.trim().toLowerCase())).sort((a, z) => awake(z) - awake(a));
  }, [all, term]);
  useLayoutEffect(() => {
    list.current?.querySelector("[data-cursor=true]")?.scrollIntoView({ block: "nearest" });
  }, [cursor, open]);
  function choose(b: Branch) {
    (pick ?? visit)(b);
    show(false);
  }
  if (all.length < 2) return <strong className="pg-one"><Named branch={selected} /></strong>;
  return (
    <Popover
      open={open}
      onOpenChange={(to) => {
        show(to);
        find("");
        move(Math.max(0, found.findIndex((b) => b.id === selected.id)));
      }}
    >
      <PopoverTrigger className="rp-place pg-branch" aria-label={"Branch " + calledBranch(selected, all)}>
        <GitBranch />
        <span>
          <Named branch={selected} />
        </span>
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup
        align="start"
        className="pg-pick"
        initialFocus={() => list.current}
        onKeyDown={(e) => {
          const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
          if (by) {
            e.preventDefault();
            move((i) => Math.max(0, Math.min(found.length - 1, i + by)));
          } else if (e.key === "Enter" && found[cursor]) {
            e.preventDefault();
            choose(found[cursor]);
          }
        }}
      >
        <div ref={list} tabIndex={-1}>
          {all.length > 8 && (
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
            {found.map((b, i) => (
              <button key={b.id} role="option" aria-selected={b.id === selected.id} data-cursor={i === cursor} onPointerMove={() => i !== cursor && move(i)} onClick={() => choose(b)}>
                <GitBranch />
                <span>
                  <Named branch={b} />
                </span>
                {b.endpoint?.state === "suspended" && <small>Asleep</small>}
                {b.id === selected.id && <Check />}
              </button>
            ))}
            {!found.length && <p>No branch has that name</p>}
          </div>
        </div>
      </PopoverPopup>
    </Popover>
  );
}
