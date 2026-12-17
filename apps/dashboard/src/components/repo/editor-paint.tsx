import { forwardRef, useEffect, useMemo, useState } from "react";
import type { Token } from "@/lib/highlight";

/** Past this the editor is plain text (highlighting each pause would lag the typing). */
export const PAINT_MAX_BYTES = 200_000;

/**
 * The text's tokens, highlighted a moment after the typing stops (shiki, loaded when first
 * needed, as the diff's): null for a language roll doesn't know or a file too big. The tokens can
 * be a few keys behind the text: [`EditorPaint`] only colours the lines they still match.
 */
export function useEditorTokens(text: string, path: string): Token[][] | null {
  const [tokens, setTokens] = useState<Token[][] | null>(null);
  useEffect(() => {
    if (text.length > PAINT_MAX_BYTES) return setTokens(null);
    let alive = true;
    const t = window.setTimeout(async () => {
      const { highlight, languageFor } = await import("@/lib/highlight");
      const lang = languageFor(path);
      const out = lang && lang !== "plaintext" && lang !== "txt" ? await highlight(text, lang) : null;
      if (alive) setTokens(out);
    }, 150);
    return () => {
      alive = false;
      window.clearTimeout(t);
    };
  }, [text, path]);
  return tokens;
}

/** A line as its colours are known by: its text without a carriage return (a CRLF file's). */
const bare = (line: string) => (line.endsWith("\r") ? line.slice(0, -1) : line);

/**
 * The editor's text drawn with its colours behind the textarea (whose own text is transparent):
 * always the text as it is now, a line coloured when the tokens hold a line of that very text
 * (wherever it was: a line put in above doesn't uncolour those below).
 */
export const EditorPaint = forwardRef<HTMLPreElement, { text: string; tokens: Token[][] }>(function EditorPaint({ text, tokens }, ref) {
  const lines = useMemo(() => text.split("\n"), [text]);
  const known = useMemo(() => {
    const m = new Map<string, Token[]>();
    for (const t of tokens) {
      const k = bare(t.map((x) => x.t).join(""));
      if (!m.has(k)) m.set(k, t);
    }
    return m;
  }, [tokens]);
  return (
    <pre ref={ref} aria-hidden className="pointer-events-none absolute top-0 left-0 m-0 min-w-full p-4 font-mono text-[12.5px] leading-5 whitespace-pre">
      {lines.map((line, i) => {
        // The tokens' own text (a CR shiki dropped) is the line's: drawn as the line is.
        const tok = known.get(bare(line));
        return (
          <span key={i}>
            {tok ? tok.map((t, k) => (t.c ? <span key={k} className={t.c}>{t.t}</span> : t.t)) : line}
            {"\n"}
          </span>
        );
      })}
    </pre>
  );
});
