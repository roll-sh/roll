import { useEffect, useImperativeHandle, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type Ref } from "react";
import type { Token } from "./cql-words";

const LINE = 22;
/** As many as are offered at once. */
const OFFERED = 8;
export type Lost = { from: number; to: number };
export type EditorHandle = { focus: (at?: number, to?: number) => void };
/** What could come next, and where what it replaces begins. */
export type Offer = { from: number; items: readonly Next[] };
export type Next = { name: string; kind: string; note?: string; /** The text with it in, and where the caret goes. `more` when what follows it is offered at once. */ take: () => { text: string; at: number; more?: boolean } };
type Props = {
  label: string;
  value: string;
  change: (text: string) => void;
  /** Runs what's selected, or all of it. */
  run: () => void;
  /** Where the caret is, or what's selected. */
  select: (from: number, to: number) => void;
  lost: Lost | null;
  /** All of the text, in pieces by what they are. */
  parts: readonly (Token & { /** Beside what would run. */ aside?: boolean })[];
  /** Nothing when there's nothing to offer there. `asked`: somebody pressed for it. */
  next: (text: string, at: number, asked: boolean) => Offer | null;
  /** A new line stands as far in as its brackets are deep. */
  indents?: boolean;
  hint: string;
  ref?: Ref<EditorHandle>;
};
/** Where something to run is typed: its words in colour, and names offered as they're typed. */
export function Editor({ label, value, change, run, select, lost, parts, next, indents, hint, ref }: Props) {
  const field = useRef<HTMLTextAreaElement>(null);
  const under = useRef<HTMLPreElement>(null);
  const [offered, offer] = useState<{ items: Offer["items"]; at: number; /** Somebody went through them, so Enter takes one. */ moved: boolean; x: number; y: number } | null>(null);
  useImperativeHandle(ref, () => ({
    focus: (at, to = at) => {
      field.current!.focus({ preventScroll: true });
      if (at !== undefined) field.current!.setSelectionRange(at, to!);
    },
  }));
  /** Where the caret goes once React has written the new text. */
  const caret = useRef(-1);
  const goOn = useRef(false);
  useLayoutEffect(() => {
    if (caret.current < 0) return;
    field.current!.setSelectionRange(caret.current, caret.current);
    caret.current = -1;
    if (goOn.current) look(value, true);
    goOn.current = false;
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only for the text it was set for
  }, [value]);
  useEffect(() => {
    if (!lost) return;
    const line = value.slice(0, lost.from).split("\n").length;
    const el = field.current!;
    if (line * LINE > el.scrollTop + el.clientHeight - LINE || (line - 1) * LINE < el.scrollTop) el.scrollTop = Math.max(0, (line - 3) * LINE);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only when it's said, not while it's being put right
  }, [lost]);

  const look = (text: string, asked = false) => {
    const el = field.current!;
    const could = el.selectionStart === el.selectionEnd ? next(text, el.selectionStart, asked) : null;
    if (!could?.items.length) return offer(null);
    // It's all one width, so where a letter stands is a matter of counting.
    const before = text.slice(0, could.from).split("\n");
    const wide = under.current!.querySelector("i")!.getBoundingClientRect().width / 10;
    const x = before.at(-1)!.replaceAll("\t", "  ").length * wide - el.scrollLeft;
    offer({ items: could.items.slice(0, OFFERED), at: 0, moved: false, x: Math.max(0, Math.min(x, el.clientWidth - 260)), y: before.length * LINE - el.scrollTop });
  };
  const take = (n: Next) => {
    const now = n.take();
    caret.current = now.at;
    goOn.current = !!now.more;
    change(now.text);
    offer(null);
    field.current!.focus({ preventScroll: true });
  };
  const breakLine = () => {
    const el = field.current!;
    const line = value.slice(value.lastIndexOf("\n", el.selectionStart - 1) + 1, el.selectionStart);
    const [pad] = /^[ \t]*/.exec(line)!;
    const opens = /[{[](?=\s*$)/.exec(line)?.[0];
    const after = value.slice(el.selectionEnd);
    const shuts = !!opens && /^[ \t]*[}\]]/.test(after);
    // One that nothing after it closes is closed at once.
    const [, deep, first] = /^\s*\n([ \t]*)(\S)/.exec(after) ?? [];
    const open = !!opens && !shuts && !after.split("\n")[0].trim() && (first === undefined || deep.length < pad.length || (deep.length === pad.length && !/[}\]]/.test(first)));
    const to = el.selectionStart + 1 + pad.length + (opens ? 2 : 0);
    // Through the browser, so that undo still knows what was typed.
    document.execCommand("insertText", false, `\n${pad}${opens ? "  " : ""}${shuts || open ? `\n${pad}` : ""}${open ? (opens === "{" ? "}" : "]") : ""}`);
    el.setSelectionRange(to, to);
  };
  const keys = (e: KeyboardEvent) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      offer(null);
      run();
    } else if (e.key === " " && e.ctrlKey) look(value, true);
    else if (e.key === "Enter" && indents && !offered?.moved && !e.shiftKey && !e.altKey && !e.nativeEvent.isComposing) breakLine();
    else if (!offered || e.nativeEvent.isComposing) return;
    else if (step) offer({ ...offered, moved: true, at: (offered.at + step + offered.items.length) % offered.items.length });
    else if (!e.shiftKey && (e.key === "Tab" || (e.key === "Enter" && offered.moved))) take(offered.items[offered.at]);
    else if (e.key === "Escape") offer(null);
    else return;
    e.preventDefault();
    e.stopPropagation();
  };
  return (
    <div className="ns-editor" style={{ "--lines": value.split("\n").length } as CSSProperties}>
      <pre aria-hidden ref={under}>
        <i>0000000000</i>
        {parts.map((t) => (
          <span key={t.from} data-kind={t.kind === "plain" || t.kind === "name" ? undefined : t.kind} data-aside={t.aside || undefined} data-lost={(lost && t.from === lost.from && lost.to > lost.from) || undefined}>
            {t.text}
          </span>
        ))}
        {/* A last empty line has a height too. */}
        {"\n"}
      </pre>
      <textarea
        ref={field}
        aria-label={label}
        aria-autocomplete="list"
        aria-expanded={!!offered}
        aria-controls={offered ? "ns-next" : undefined}
        aria-activedescendant={offered ? "ns-next-" + offered.at : undefined}
        placeholder={hint}
        spellCheck={false}
        autoCorrect="off"
        autoCapitalize="off"
        autoComplete="off"
        wrap="off"
        value={value}
        onChange={(e) => {
          change(e.target.value);
          select(e.target.selectionStart, e.target.selectionEnd);
          look(e.target.value);
        }}
        onScroll={(e) => {
          under.current!.scrollTo(e.currentTarget.scrollLeft, e.currentTarget.scrollTop);
          if (offered) offer(null);
        }}
        onSelect={(e) => select(e.currentTarget.selectionStart, e.currentTarget.selectionEnd)}
        onPointerDown={() => offer(null)}
        onBlur={() => offer(null)}
        onKeyDown={keys}
      />
      {offered && (
        <div className="pop ns-next" id="ns-next" role="listbox" aria-label="What could come next" style={{ left: offered.x, top: offered.y }}>
          {offered.items.map((n, i) => (
            // The field keeps the keyboard.
            <button key={n.kind + n.name} id={"ns-next-" + i} role="option" tabIndex={-1} aria-selected={i === offered.at} data-cursor={i === offered.at} onPointerDown={(e) => e.preventDefault()} onClick={() => take(n)}>
              <span>{n.name}</span>
              <small>{n.note}</small>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
