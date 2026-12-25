import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Search } from "lucide-react";
import { formatCount } from "@/lib/format-count";

/** As many as are drawn. The rest are found by typing. */
const DRAWN = 300;
type Props<T> = {
  items: readonly T[];
  id: (item: T) => string;
  /** Those a word is in, the best first. */
  named: (items: readonly T[], term: string) => readonly T[];
  /** The open one. */
  value?: string;
  pick: (item: T) => void;
  label: string;
  /** "Find a table". */
  finds: string;
  /** What finding takes, when that's more. */
  hint?: string;
  none: string;
  /** In a menu: names and sizes only. */
  small?: boolean;
  /** Its cells. `most` is the largest of those found. */
  row: (item: T, has: string, most: number) => ReactNode;
  measure: (item: T) => number;
  /** How many there are of what's looked for, when `items` can't be all of them. */
  total?: number;
  /** Hears what's typed, trimmed and small. */
  typed?: (term: string) => void;
  /** Under the last one. */
  children?: (term: string) => ReactNode;
};

/** Things with a name and a size, found by a part of the name and gone through with the arrows. */
export function NamedList<T>({ items, id, named, value, pick, label, finds, hint, none, small, row, measure, total = 0, typed, children }: Props<T>) {
  const [term, find] = useState("");
  const [cursor, move] = useState(() => Math.max(0, items.findIndex((t) => id(t) === value)));
  const list = useRef<HTMLDivElement>(null);
  const found = useMemo(() => named(items, term), [named, items, term]);
  const drawn = found.slice(0, DRAWN);
  const most = found.reduce((n, t) => Math.max(n, measure(t)), 1);
  const has = term.trim().toLowerCase();
  useEffect(() => {
    list.current?.children[cursor]?.scrollIntoView({ block: "nearest" });
  }, [cursor]);
  const keys = (e: KeyboardEvent) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    const inside = (e.target as HTMLElement).closest("[data-other]");
    if (step && !inside) move((i) => Math.max(0, Math.min(drawn.length - 1, i + step)));
    else if (e.key === "Enter" && drawn[cursor] && !inside) pick(drawn[cursor]);
    else if (e.key === "Escape" && term && !small) find("");
    else return;
    e.preventDefault();
  };
  return (
    <div className={small ? "ns-tablepick" : "ns-tables"} onKeyDown={keys}>
      <label className="ns-find">
        <Search />
        <input
          autoFocus={small || matchMedia("(pointer: fine)").matches}
          aria-label={finds}
          placeholder={(!small && hint) || finds}
          value={term}
          onChange={(e) => {
            find(e.target.value);
            typed?.(e.target.value.trim().toLowerCase());
            move(0);
          }}
        />
      </label>
      <div className="ns-all">
        <div ref={list} role="listbox" aria-label={label}>
          {drawn.map((t, i) => (
            <button type="button" key={id(t)} role="option" aria-selected={id(t) === value} data-cursor={i === cursor} onPointerMove={() => i !== cursor && move(i)} onClick={() => pick(t)}>
              {row(t, has, most)}
            </button>
          ))}
        </div>
        {found.length > DRAWN && <p>{`${formatCount(Math.max(found.length, total) - DRAWN)} more. Type a part of a name to find them.`}</p>}
        {!found.length && none && <p>{none}</p>}
        {children?.(has)}
      </div>
    </div>
  );
}
