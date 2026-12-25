import { useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { thingKind, type Thing } from "@/lib/access-things";
import { input } from "../ui";
import { KindTile } from "../workspace/kind";

/**
 * A field that offers what it finds as it's typed, by the keyboard too. No row is chosen until an
 * arrow chooses one, so Enter on a pasted id is the form's (or `onEnter`'s).
 */
export function Find<T>({ label, list: listLabel, found, typed, placeholder, aside, className = "", onType, onPick, onEnter, keyOf, children }: {
  label: string;
  /** What the list is, for a screen reader. */
  list: string;
  found: T[];
  typed: string;
  placeholder: string;
  /** Said at the field's end: what the picked one is. */
  aside?: ReactNode;
  className?: string;
  onType: (typed: string) => void;
  onPick: (picked: T) => void;
  onEnter?: () => void;
  keyOf: (t: T) => string;
  children: (t: T) => ReactNode;
}) {
  const list = useId();
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(-1);
  const box = useRef<HTMLDivElement>(null);
  const rows = found.slice(0, 50);
  const shown = open && rows.length > 0;
  const choose = (t: T) => {
    onPick(t);
    setOpen(false);
    setActive(-1);
  };
  const keys = (e: KeyboardEvent) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      setOpen(true);
      if (!rows.length) return;
      const next = shown ? (active + (e.key === "ArrowDown" ? 1 : active < 0 ? rows.length : rows.length - 1)) % rows.length : 0;
      setActive(next);
      box.current?.children[next]?.scrollIntoView({ block: "nearest" });
    } else if (e.key === "Enter" && shown && rows[active]) {
      e.preventDefault();
      choose(rows[active]);
    } else if (e.key === "Enter" && onEnter) {
      e.preventDefault();
      onEnter();
      setOpen(false);
    } else if (e.key === "Escape" && shown) {
      e.preventDefault();
      setOpen(false);
    }
  };
  return (
    <div className={`relative ${className}`}>
      <input
        role="combobox"
        aria-label={label}
        aria-expanded={shown}
        aria-controls={shown ? list : undefined}
        aria-autocomplete="list"
        aria-activedescendant={shown && active >= 0 ? `${list}-${active}` : undefined}
        value={typed}
        placeholder={placeholder}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => {
          onType(e.target.value);
          setOpen(true);
          setActive(-1);
        }}
        onFocus={() => setOpen(true)}
        onClick={() => setOpen(true)}
        onBlur={() => setOpen(false)}
        onKeyDown={keys}
        className={`${input} w-full ${aside ? "pr-32" : ""}`}
      />
      {aside && <span className="pointer-events-none absolute inset-y-0 right-2.5 flex max-w-28 items-center text-[12px] text-subtle"><span className="truncate">{aside}</span></span>}
      {shown && (
        <div ref={box} id={list} role="listbox" aria-label={listLabel} className="pop pop-in absolute top-full left-0 z-40 mt-1 max-h-72 w-full origin-top overflow-y-auto rounded-xl p-1">
          {rows.map((t, i) => (
            <div
              key={keyOf(t)}
              id={`${list}-${i}`}
              role="option"
              aria-selected={i === active}
              // The press picks it before the field loses the keyboard.
              onMouseDown={(e) => {
                e.preventDefault();
                choose(t);
              }}
              className={`flex min-h-8 cursor-pointer items-center gap-2 rounded-lg px-2 py-1 text-[13px] hover:bg-fg/[0.06] ${i === active ? "bg-fg/[0.06]" : ""}`}
            >
              {children(t)}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

/** A row's small mark when what it names has no tile of its own: its first letter. */
export const Letter = ({ of }: { of: string }) => (
  <span aria-hidden className="grid size-5 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-[11px] text-muted">
    {of[0]?.toUpperCase()}
  </span>
);

/** A found thing: its tile, its name, and what and where it is. */
export function FoundThing({ t }: { t: Thing }) {
  return (
    <>
      {t.kind ? <KindTile kind={t.kind} size={20} /> : <Letter of={t.name} />}
      <span title={t.id} className="min-w-0 flex-1 truncate">{t.name}</span>
      <span className="max-w-[50%] shrink-0 truncate text-[12px] text-subtle">{thingKind(t)}</span>
    </>
  );
}
