import { useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type Ref } from "react";
import { useSql } from "./host";
import { complete, tokens, type Next } from "./words";
import type { Table } from "./tables";

const LINE = 22;
export type Lost = { from: number; to: number };
export type EditorHandle = { focus: (at?: number) => void };
type Props = {
  value: string;
  change: (sql: string) => void;
  /** Runs what's selected, or all of it. */
  run: () => void;
  /** What's selected, empty when nothing is. */
  select: (sql: string) => void;
  /** Where the database got lost. */
  lost: Lost | null;
  tables: readonly Table[];
  hint: string;
  ref?: Ref<EditorHandle>;
};
/** Where SQL is typed: its words in colour, and the names this branch has offered as they're typed. */
export function Editor({ value, change, run, select, lost, tables, hint, ref }: Props) {
  const { dialect } = useSql();
  const field = useRef<HTMLTextAreaElement>(null);
  const under = useRef<HTMLPreElement>(null);
  const [offered, offer] = useState<{ from: number; all: readonly Next[]; at: number; x: number; y: number } | null>(null);
  const parts = useMemo(() => tokens(dialect, value), [dialect, value]);
  useImperativeHandle(ref, () => ({
    focus: (at) => {
      field.current!.focus({ preventScroll: true });
      if (at !== undefined) field.current!.setSelectionRange(at, at);
    },
  }));
  /** Where the caret goes once React has written the new text. */
  const caret = useRef(-1);
  useLayoutEffect(() => {
    if (caret.current < 0) return;
    field.current!.setSelectionRange(caret.current, caret.current);
    caret.current = -1;
  }, [value]);
  useEffect(() => {
    if (!lost) return;
    const line = value.slice(0, lost.from).split("\n").length;
    const el = field.current!;
    if (line * LINE > el.scrollTop + el.clientHeight - LINE || (line - 1) * LINE < el.scrollTop) el.scrollTop = Math.max(0, (line - 3) * LINE);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only when it's said, not while it's being put right
  }, [lost]);

  const look = (sql: string) => {
    const el = field.current!;
    const at = el.selectionStart;
    const next = at === el.selectionEnd ? complete(dialect, sql, at, tables) : null;
    if (!next) return offer(null);
    // It's all one width, so where a letter stands is a matter of counting.
    const before = sql.slice(0, next.from).split("\n");
    const wide = under.current!.querySelector("i")!.getBoundingClientRect().width / 10;
    const x = before.at(-1)!.replaceAll("\t", "  ").length * wide - el.scrollLeft;
    offer({ ...next, at: 0, x: Math.max(0, Math.min(x, el.clientWidth - 260)), y: before.length * LINE - el.scrollTop });
  };
  const take = (next: Next) => {
    const el = field.current!;
    caret.current = offered!.from + next.text.length;
    change(value.slice(0, offered!.from) + next.text + value.slice(el.selectionStart));
    offer(null);
    el.focus({ preventScroll: true });
  };
  const keys = (e: KeyboardEvent) => {
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      offer(null);
      run();
    } else if (!offered || e.nativeEvent.isComposing) return;
    else if (e.key === "ArrowDown" || e.key === "ArrowUp") offer({ ...offered, at: (offered.at + (e.key === "ArrowDown" ? 1 : offered.all.length - 1)) % offered.all.length });
    else if ((e.key === "Enter" || e.key === "Tab") && !e.shiftKey) take(offered.all[offered.at]);
    else if (e.key === "Escape") offer(null);
    else return;
    e.preventDefault();
    e.stopPropagation();
  };
  return (
    <div className="pg-editor" style={{ "--lines": value.split("\n").length } as React.CSSProperties}>
      <pre aria-hidden ref={under}>
        <i>0000000000</i>
        {parts.map((t) => (
          <span key={t.from} data-kind={t.kind === "plain" || t.kind === "name" ? undefined : t.kind} data-lost={(lost && t.from === lost.from && lost.to > lost.from) || undefined}>
            {t.text}
          </span>
        ))}
        {/* A last empty line has a height too. */}
        {"\n"}
      </pre>
      <textarea
        ref={field}
        aria-label="SQL"
        aria-autocomplete="list"
        aria-expanded={!!offered}
        aria-controls={offered ? "pg-next" : undefined}
        aria-activedescendant={offered ? "pg-next-" + offered.at : undefined}
        placeholder={hint}
        spellCheck={false}
        autoCorrect="off"
        autoCapitalize="off"
        autoComplete="off"
        wrap="off"
        value={value}
        onChange={(e) => {
          change(e.target.value);
          look(e.target.value);
        }}
        onScroll={(e) => {
          under.current!.scrollTo(e.currentTarget.scrollLeft, e.currentTarget.scrollTop);
          if (offered) offer(null);
        }}
        onSelect={(e) => select(value.slice(e.currentTarget.selectionStart, e.currentTarget.selectionEnd))}
        onPointerDown={() => offer(null)}
        onBlur={() => offer(null)}
        onKeyDown={keys}
      />
      {offered && (
        <div className="pop pg-next" id="pg-next" role="listbox" aria-label="What could come next" style={{ left: offered.x, top: offered.y }}>
          {offered.all.map((n, i) => (
            // The field keeps the keyboard.
            <button key={n.text} id={"pg-next-" + i} role="option" tabIndex={-1} aria-selected={i === offered.at} data-cursor={i === offered.at} onPointerDown={(e) => e.preventDefault()} onClick={() => take(n)}>
              <span>{n.text}</span>
              <small>{n.of}</small>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
