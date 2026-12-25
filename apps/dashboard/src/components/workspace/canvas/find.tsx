import { Search } from "lucide-react";
import { useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { Face } from "../../resource/face";
import type { Says } from "./facts";

/** A card by its name or its kind. The field has the focus as soon as it's there. */
export function Find({ all, where, go, close }: { all: readonly Says[]; where: string; go: (key: string) => void; close: () => void }) {
  const [query, setQuery] = useState("");
  const [cursor, setCursor] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const words = query.trim().toLowerCase();
  const found = all.filter((s) => (s.name + " " + (s.what ?? "")).toLowerCase().includes(words));
  useLayoutEffect(() => {
    // Not what it answers: a promise, in browsers of late 2026, and an effect may only return its end.
    list.current?.querySelector("[data-cursor]")?.scrollIntoView({ block: "nearest" });
  }, [cursor]);
  function key(e: KeyboardEvent) {
    e.stopPropagation();
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (step) {
      e.preventDefault();
      if (found.length) setCursor((cursor + step + found.length) % found.length);
    }
    if (e.key === "Escape") close();
    if (e.key === "Enter" && found[cursor]) {
      e.preventDefault();
      go(found[cursor].key);
    }
  }
  return (
    <>
      <div className="pc-back" onPointerDown={close} />
      <div className="pc-find pop" role="dialog" aria-label={"Find in " + where} onKeyDown={key}>
        <label>
          <Search size={16} strokeWidth={1.5} />
          <input
            autoFocus
            autoComplete="off"
            spellCheck={false}
            placeholder={"Find in " + where}
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setCursor(0);
            }}
          />
          <kbd>esc</kbd>
        </label>
        <div ref={list}>
          {found.map((s, i) => (
            <button key={s.key} type="button" tabIndex={-1} data-cursor={i === cursor || undefined} onPointerMove={() => setCursor(i)} onClick={() => go(s.key)}>
              <Face kind={s.kind} logo={s.logo} size={18} />
              <span>{s.name}</span>
              <small>{s.what}</small>
            </button>
          ))}
          {!found.length && <p>Nothing called {query.trim()}</p>}
        </div>
      </div>
    </>
  );
}
