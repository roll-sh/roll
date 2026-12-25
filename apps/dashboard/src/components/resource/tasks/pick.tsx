import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Check, ChevronDown, Search, X } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";

/** A field to look for something: Escape empties it before it closes anything. */
export function Find({ value, set, label, onEnter }: { value: string; set: (v: string) => void; label: string; onEnter?: () => void }) {
  return (
    <label className="tk-find">
      <Search />
      <input
        value={value}
        onChange={(e) => set(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") return onEnter?.();
          if (e.key !== "Escape" || !value) return;
          e.preventDefault();
          e.stopPropagation();
          set("");
        }}
        placeholder={label}
        aria-label={label}
        autoComplete="off"
        spellCheck={false}
      />
    </label>
  );
}
/** What a list is narrowed to, and the way back to all of it. */
export const Chip = ({ children, clear }: { children: string; clear: () => void }) => (
  <button className="tk-chip" aria-label={`Show everything, not only ${children}`} onClick={clear}>
    {children}
    <X />
  </button>
);

type Item = { id: string; says?: string };
/** One of a list, by name: the arrows go through it, and typing narrows it where it's long. */
export function Choose({ items, value, pick, label, what, children }: { items: readonly Item[]; value?: string; pick: (id: string) => void; /** "Function" */ label: string; /** "functions" */ what: string; /** Of the button; its choice when left out. */ children?: ReactNode }) {
  const [open, show] = useState(false);
  const [term, find] = useState("");
  const [cursor, move] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const word = term.trim().toLowerCase();
  const found = items.filter((i) => !word || `${i.id} ${i.says ?? ""}`.toLowerCase().includes(word));
  useLayoutEffect(() => {
    list.current?.querySelector("[data-cursor=true]")?.scrollIntoView({ block: "nearest" });
  }, [cursor, open]);
  const choose = (id: string) => {
    pick(id);
    show(false);
  };
  return (
    <Popover
      open={open}
      onOpenChange={(to) => {
        show(to);
        find("");
        move(Math.max(0, items.findIndex((i) => i.id === value)));
      }}
    >
      <PopoverTrigger className="tk-chosen" aria-label={value ? `${label} ${value}` : label}>
        <span>{children ?? value ?? label}</span>
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup
        align="start"
        className="tk-choose"
        initialFocus={() => list.current?.querySelector("input") ?? list.current}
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
          {items.length > 8 && (
            <label>
              <Search />
              <input
                aria-label={`Find in ${what}`}
                placeholder={`Find in ${what}`}
                value={term}
                onChange={(e) => {
                  find(e.target.value);
                  move(0);
                }}
              />
            </label>
          )}
          <div role="listbox" aria-label={label}>
            {found.map((i, n) => (
              <button key={i.id} type="button" role="option" aria-selected={i.id === value} data-cursor={n === cursor} onPointerMove={() => n !== cursor && move(n)} onClick={() => choose(i.id)}>
                <strong>{i.id}</strong>
                {i.says && <span>{i.says}</span>}
                {i.id === value && <Check />}
              </button>
            ))}
            {!found.length && <p>{word ? `Nothing here is called ${term.trim()}.` : `There are no ${what}.`}</p>}
          </div>
        </div>
      </PopoverPopup>
    </Popover>
  );
}
