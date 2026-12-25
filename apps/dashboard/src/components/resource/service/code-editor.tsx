import { useId, useImperativeHandle, useLayoutEffect, useMemo, useRef, type KeyboardEvent, type Ref } from "react";
import { newLine, shifted, wordsOf, type Edit } from "./code-words";

const LINE = 21;
export type CodeHandle = { focus: () => void; /** To the start of a line, brought into sight. */ line: (n: number) => void };

/**
 * Where a function's code is typed: a plain field with its words in colour under it, so everything a field
 * can do still works. Tab moves the text; Escape and then Tab moves on, for whoever has only a keyboard.
 */
export function CodeEditor({ value, path, readOnly, change, lost, wrong, ref }: { value: string; path: string; readOnly?: boolean; change: (text: string) => void; /** The line that's wrong, or that a build got lost in. */ lost?: number; /** What's mistyped there. */ wrong?: string; ref?: Ref<CodeHandle> }) {
  const why = useId();
  const field = useRef<HTMLTextAreaElement>(null);
  const under = useRef<HTMLPreElement>(null);
  const beside = useRef<HTMLOListElement>(null);
  const left = useRef(false);
  const words = useMemo(() => wordsOf(value, path), [value, path]);
  const lines = useMemo(() => value.split("\n").length, [value]);
  const line = (n: number) => {
    const el = field.current!;
    const at = value.split("\n").slice(0, n - 1).join("\n").length + (n > 1 ? 1 : 0);
    el.focus({ preventScroll: true });
    el.setSelectionRange(at, at);
    el.scrollTop = Math.max(0, (n - 1) * LINE - el.clientHeight / 3);
  };
  useImperativeHandle(ref, () => ({ focus: () => field.current!.focus({ preventScroll: true }), line }));
  const box = useRef<HTMLDivElement>(null);
  /** The coloured words and the numbers go where the field is scrolled to. */
  const follow = () => {
    const { scrollLeft, scrollTop, scrollWidth, clientWidth } = field.current!;
    under.current!.style.transform = `translate(${-scrollLeft}px, ${-scrollTop}px)`;
    beside.current!.style.transform = `translateY(${-scrollTop}px)`;
    box.current!.toggleAttribute("data-more", scrollLeft + clientWidth < scrollWidth - 18);
  };
  useLayoutEffect(() => {
    follow();
    const seen = new ResizeObserver(follow);
    seen.observe(field.current!);
    return () => seen.disconnect();
  }, [value]);
  /** Through the browser's own typing, so that ⌘Z takes it back as well. */
  const put = (edit: Edit | null) => {
    const el = field.current!;
    if (!edit) return;
    el.setSelectionRange(edit.from, edit.to);
    if (!document.execCommand("insertText", false, edit.put)) change(value.slice(0, edit.from) + edit.put + value.slice(edit.to));
    el.setSelectionRange(...edit.select);
  };
  const keys = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    const { selectionStart: a, selectionEnd: b } = e.currentTarget;
    const typed = e.metaKey || e.ctrlKey || e.altKey;
    if (readOnly || e.nativeEvent.isComposing) return;
    if (e.key === "Escape") left.current = true;
    else if (e.key === "Tab" && !typed && !left.current) {
      e.preventDefault();
      put(shifted(value, a, b, e.shiftKey));
    } else if (e.key === "Enter" && !typed && !e.shiftKey) {
      e.preventDefault();
      put(newLine(value, a, b));
      // Where the browser would have scrolled by itself.
      const el = e.currentTarget;
      const at = value.slice(0, a).split("\n").length + 1;
      if (at * LINE > el.scrollTop + el.clientHeight - LINE) el.scrollTop = at * LINE - el.clientHeight + 2 * LINE;
    }
    if (e.key !== "Escape") left.current = false;
  };
  return (
    <div ref={box} className="fn-editor" data-wrong={!!wrong || undefined} style={{ "--wide": Math.max(2, String(lines).length) } as React.CSSProperties}>
      <ol aria-hidden ref={beside}>
        {Array.from({ length: lines }, (_, i) => (
          <li key={i} data-lost={lost === i + 1 || undefined}>
            {i + 1}
          </li>
        ))}
      </ol>
      <pre aria-hidden ref={under}>
        {!!lost && <i style={{ top: 14 + (lost - 1) * LINE }} />}
        {words.map((w) => (
          <span key={w.from} className={w.look}>
            {w.text}
          </span>
        ))}
        {/* A last empty line has a height too. */}
        {"\n"}
      </pre>
      <textarea
        ref={field}
        aria-label={path}
        aria-invalid={!!wrong}
        aria-describedby={wrong ? why : undefined}
        readOnly={readOnly}
        value={value}
        spellCheck={false}
        autoCorrect="off"
        autoCapitalize="off"
        autoComplete="off"
        wrap="off"
        onChange={(e) => change(e.target.value)}
        onScroll={follow}
        onKeyDown={keys}
      />
      {wrong && (
        <button type="button" id={why} className="fn-wrong" disabled={!lost} onClick={() => line(lost!)}>
          {lost ? `Line ${lost}: ` : ""}
          {wrong}
        </button>
      )}
    </div>
  );
}
