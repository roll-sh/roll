import { useMemo, useRef, useState } from "react";
import { Check, Columns3, Search } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { toggleColumn } from "@/lib/search-docs";

/** As many as are drawn. The rest are found by typing. */
const DRAWN = 200;

/** Which fields are columns: those in sight first, any other by a part of its name. */
export function Columns({ shown, all, pick, own }: { shown: string[]; all: readonly string[]; pick: (to: string[] | null) => void; /** They were picked, not the usual ones. */ own: boolean }) {
  const [open, show] = useState(false);
  const [term, find] = useState("");
  const [cursor, move] = useState(0);
  /** Their order while it's open: one that's taken off stays where it was. */
  const [first, keep] = useState<readonly string[]>([]);
  const list = useRef<HTMLDivElement>(null);
  const found = useMemo(() => {
    const has = term.trim().toLowerCase();
    return [...first, ...all.filter((n) => !first.includes(n))].filter((n) => n.toLowerCase().includes(has));
  }, [first, all, term]);
  const drawn = found.slice(0, DRAWN);
  const go = (to: number) => {
    move(to);
    list.current?.children[to]?.scrollIntoView({ block: "nearest" });
  };
  return (
    <Popover
      open={open}
      onOpenChange={(to) => {
        show(to);
        find("");
        move(0);
        if (to) keep(shown);
      }}
    >
      <PopoverTrigger className="rp-place" title="Which fields are columns">
        <Columns3 />
        <span>Columns</span>
      </PopoverTrigger>
      <PopoverPopup
        align="end"
        className="ns-pick ns-finds"
        onKeyDown={(e) => {
          const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
          if (by) go(Math.max(0, Math.min(drawn.length - 1, cursor + by)));
          else if (e.key === "Enter" && drawn[cursor] && !(e.target as HTMLElement).closest(".ns-follow")) pick(toggleColumn(shown, drawn[cursor]));
          else return;
          e.preventDefault();
        }}
      >
        <div>
          <label>
            <Search />
            <input autoFocus aria-label="Find a field" placeholder="Find a field" value={term} onChange={(e) => (find(e.target.value), move(0))} />
          </label>
          <div ref={list} role="listbox" aria-multiselectable aria-label="Columns">
            {drawn.map((name, i) => (
              <button key={name} type="button" role="option" aria-selected={shown.includes(name)} data-cursor={i === cursor} title={name} onPointerMove={() => i !== cursor && move(i)} onClick={() => pick(toggleColumn(shown, name))}>
                <span>{name}</span>
                {shown.includes(name) && <Check />}
              </button>
            ))}
            {found.length > DRAWN && <p>{found.length - DRAWN} more. Type a part of a name to find them.</p>}
            {!found.length && <p>No field has that name</p>}
          </div>
          {own && (
            <button type="button" className="ns-follow se-usual" onClick={() => (pick(null), show(false))}>
              Show the usual ones
            </button>
          )}
        </div>
      </PopoverPopup>
    </Popover>
  );
}
