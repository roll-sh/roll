import { useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Plus, Search } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";

/** As many as are drawn. The rest are found by typing. */
const DRAWN = 200;
export type Found = { name: string; says?: string };

/** Adds one of many by its name, which a part of finds. */
export function Find({ children, label, of, pick, none }: { children: ReactNode; /** "Find a column". */ label: string; of: readonly Found[]; pick: (name: string) => void; none: string }) {
  const [open, show] = useState(false);
  const [term, find] = useState("");
  const [cursor, move] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const found = useMemo(() => of.filter((o) => o.name.toLowerCase().includes(term.trim().toLowerCase().replace(/\s+/g, "_"))), [of, term]);
  const drawn = found.slice(0, DRAWN);
  useLayoutEffect(() => {
    list.current?.children[cursor]?.scrollIntoView({ block: "nearest" });
  }, [cursor, open]);
  const choose = (name: string) => {
    show(false);
    pick(name);
  };
  return (
    <Popover
      open={open}
      onOpenChange={(to) => {
        show(to);
        find("");
        move(0);
      }}
    >
      <PopoverTrigger className="ls-add">
        <Plus />
        {children}
      </PopoverTrigger>
      <PopoverPopup
        align="start"
        className="ns-pick ns-finds"
        onKeyDown={(e) => {
          const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
          if (by) move((i) => Math.max(0, Math.min(drawn.length - 1, i + by)));
          else if (e.key === "Enter" && drawn[cursor]) choose(drawn[cursor].name);
          else return;
          e.preventDefault();
        }}
      >
        <div>
          <label>
            <Search />
            <input
              autoFocus
              aria-label={label}
              placeholder={label}
              value={term}
              onChange={(e) => {
                find(e.target.value);
                move(0);
              }}
            />
          </label>
          <div ref={list} role="listbox" aria-label={label}>
            {drawn.map((o, i) => (
              <button key={o.name} role="option" aria-selected={i === cursor} data-cursor={i === cursor} title={o.name} onPointerMove={() => i !== cursor && move(i)} onClick={() => choose(o.name)}>
                <span>{o.name}</span>
                {o.says && <small>{o.says}</small>}
              </button>
            ))}
            {found.length > DRAWN && <p>{found.length - DRAWN} more. Type a part of a name to find them.</p>}
            {!found.length && <p>{none}</p>}
          </div>
        </div>
      </PopoverPopup>
    </Popover>
  );
}
