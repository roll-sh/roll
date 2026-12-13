import { useRef } from "react";

/**
 * A plain monospace editor (a textarea; no editor library): Tab indents two spaces, and Escape
 * then Tab moves on, so the keyboard is never trapped. ⌘S or Ctrl+S saves.
 */
export function CodeArea({ value, onChange, onSave, label, className = "" }: { value: string; onChange: (v: string) => void; onSave?: () => void; label: string; className?: string }) {
  const escaped = useRef(false);
  return (
    <textarea
      value={value}
      onChange={(e) => onChange(e.target.value)}
      onKeyDown={(e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
          e.preventDefault();
          onSave?.();
          return;
        }
        if (e.key === "Escape") {
          escaped.current = true;
          return;
        }
        const tab = e.key === "Tab" && !e.shiftKey && !e.metaKey && !e.ctrlKey && !e.altKey && !escaped.current;
        escaped.current = false;
        if (!tab) return;
        e.preventDefault();
        const t = e.currentTarget;
        const [a, b] = [t.selectionStart, t.selectionEnd];
        onChange(value.slice(0, a) + "  " + value.slice(b));
        requestAnimationFrame(() => t.setSelectionRange(a + 2, a + 2));
      }}
      spellCheck={false}
      autoCapitalize="off"
      autoComplete="off"
      autoCorrect="off"
      wrap="off"
      aria-label={label}
      className={`block w-full resize-none bg-transparent p-3 font-mono text-[12.5px] leading-[1.6] text-fg outline-none [tab-size:2] ${className}`}
    />
  );
}
