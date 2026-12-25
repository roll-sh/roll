import { useId, useLayoutEffect, useMemo, useRef, useState } from "react";

/** As many as are offered. The rest are found by typing. */
const MOST = 50;

/** The name being typed at `at`, among others with commas between, and those it could become. One with a `*` is a pattern and stays as it's typed. */
export function offers(text: string, at: number, names: readonly string[]) {
  const from = text.slice(0, at).search(/[^\s,]*$/);
  const to = at + text.slice(at).search(/[\s,]|$/);
  const typed = text.slice(from, to).toLowerCase();
  const others = new Set((text.slice(0, from) + text.slice(to)).split(/[\s,]+/));
  const fits = typed.includes("*") ? [] : names.filter((n) => n.includes(typed) && !others.has(n));
  const first = [...fits.filter((n) => n.startsWith(typed)), ...fits.filter((n) => !n.startsWith(typed))];
  return { from, to, names: first.length === 1 && first[0] === typed ? [] : first.slice(0, MOST) };
}

/** Index names or patterns, with commas between. It offers those there are, and takes any. */
export function NamesField({ label, name, value, names, set, placeholder }: { label: string; name: string; value: string; names: readonly string[]; set: (text: string) => void; placeholder: string }) {
  const [at, move] = useState<number>();
  const [cursor, step] = useState(-1);
  const box = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLSpanElement>(null);
  const caret = useRef<number>(undefined);
  const id = useId();
  const now = useMemo(() => (at === undefined ? undefined : offers(value, Math.min(at, value.length), names)), [at, value, names]);
  const open = !!now?.names.length;
  useLayoutEffect(() => {
    list.current?.children[cursor]?.scrollIntoView({ block: "nearest" });
  }, [cursor]);
  useLayoutEffect(() => {
    if (caret.current !== undefined) box.current?.setSelectionRange(caret.current, caret.current);
    caret.current = undefined;
  }, [value]);
  const close = () => {
    move(undefined);
    step(-1);
  };
  const pick = (one: string) => {
    caret.current = now!.from + one.length;
    set(value.slice(0, now!.from) + one + value.slice(now!.to));
    close();
  };
  return (
    <span className="se-names">
      <input
        ref={box}
        className="ls-text"
        name={name}
        role="combobox"
        aria-label={label}
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        aria-activedescendant={open && cursor >= 0 ? `${id}-${cursor}` : undefined}
        aria-autocomplete="list"
        value={value}
        placeholder={placeholder}
        spellCheck={false}
        autoCapitalize="none"
        autoComplete="off"
        onFocus={(e) => move(e.target.selectionStart ?? value.length)}
        onClick={(e) => move(e.currentTarget.selectionStart ?? value.length)}
        onBlur={close}
        onChange={(e) => {
          move(e.target.selectionStart ?? e.target.value.length);
          step(-1);
          set(e.target.value);
        }}
        onKeyDown={(e) => {
          const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
          if (by && !open) move(e.currentTarget.selectionStart ?? value.length);
          else if (by) step((i) => Math.max(-1, Math.min(now!.names.length - 1, i + by)));
          else if (e.key === "Enter" && open && cursor >= 0) pick(now!.names[cursor]!);
          else if (e.key === "Escape" && open) {
            e.stopPropagation();
            close();
          } else return;
          e.preventDefault();
        }}
      />
      {open && (
        <span ref={list} className="pop" id={id} role="listbox" aria-label="Indexes there are">
          {now.names.map((n, i) => (
            // The field keeps the focus, so nothing here takes it.
            <span key={n} id={`${id}-${i}`} role="option" aria-selected={i === cursor} data-cursor={i === cursor} title={n} onPointerMove={() => i !== cursor && step(i)} onPointerDown={(e) => e.preventDefault()} onClick={(e) => (e.preventDefault(), pick(n))}>
              {n}
            </span>
          ))}
        </span>
      )}
    </span>
  );
}
