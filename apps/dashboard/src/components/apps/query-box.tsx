import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { appsApi, type TemplateTable } from "@/lib/apps-api";
import { candidates, context, type Dialect, needs, tableKey } from "@/lib/data-complete";
import { input } from "../ui";

/** The tallest the menu gets (`max-h-56`), to choose above or below the line. */
const MENU_PX = 224;

/** Where `pos` sits in `ta`, from its top-left: a mirror of its text up to there, styled as it is. */
function caretAt(ta: HTMLTextAreaElement, pos: number): { top: number; left: number; height: number } {
  const css = getComputedStyle(ta);
  const div = document.createElement("div");
  for (const p of ["boxSizing", "width", "paddingTop", "paddingRight", "paddingBottom", "paddingLeft", "borderTopWidth", "borderRightWidth", "borderBottomWidth", "borderLeftWidth", "fontFamily", "fontSize", "fontWeight", "lineHeight", "letterSpacing", "tabSize"] as const) div.style[p] = css[p];
  Object.assign(div.style, { position: "absolute", visibility: "hidden", top: "0", left: "0", whiteSpace: "pre-wrap", overflowWrap: "break-word" });
  div.textContent = ta.value.slice(0, pos);
  const mark = document.createElement("span");
  mark.textContent = "​";
  div.appendChild(mark);
  document.body.appendChild(div);
  const at = { top: mark.offsetTop - ta.scrollTop, left: mark.offsetLeft - ta.scrollLeft, height: mark.offsetHeight || parseFloat(css.lineHeight) || 18 };
  div.remove();
  return at;
}

/**
 * The Data tab's query box with completion as you type (Supabase's SQL editor): table and column
 * names (a collection's fields), MySQL's keywords, MongoDB's operators, in a menu at the caret that
 * never covers the line. ↑/↓ move, Tab takes one, Enter takes one that starts with what's typed or
 * that ↑/↓ chose (else it's a new line), Esc closes, Ctrl/Cmd+Space opens it; nothing while an
 * IME composes. A table's columns are read once while the tab is open
 * (`…/template/tables/{table}/columns`, on a linked Postgres' `source` when it's one; a failed read
 * is asked again).
 */
export function QueryBox({ service, env, source, dialect, tables, value, onChange, onRun, placeholder, label = "Query" }: {
  service: string;
  env: string;
  /** A linked roll Postgres' (`pg:<ref>`), else the template database's. */
  source?: `pg:${string}`;
  dialect: Dialect;
  tables: readonly TemplateTable[];
  value: string;
  onChange: (v: string) => void;
  onRun: () => void;
  placeholder: string;
  label?: string;
}) {
  const ta = useRef<HTMLTextAreaElement>(null);
  const id = useId();
  const [caret, setCaret] = useState(0);
  // Completion is wanted at the caret: typed into a name, or asked for.
  const [asked, setAsked] = useState(false);
  const [active, setActive] = useState(0);
  // ↑/↓ chose `active`: Enter takes it even when it only holds what's typed.
  const [moved, setMoved] = useState(false);
  const [at, setAt] = useState<{ top?: number; bottom?: number; left: number } | null>(null);
  // A table's columns, read once while the tab is open (asked for once, kept when they come).
  const [columns, setColumns] = useState<ReadonlyMap<string, string[]>>(() => new Map());
  const reading = useRef(new Set<string>());
  const placed = useRef<number | null>(null);
  useEffect(() => {
    reading.current = new Set();
    setColumns(new Map());
  }, [service, env, source]);

  const ctx = asked ? context(dialect, value, caret) : null;
  const items = ctx ? candidates(dialect, ctx, tables, (t) => columns.get(tableKey(t))) : [];
  const open = items.length > 0;
  const need = needs(ctx, tables);

  useEffect(() => {
    for (const t of need) {
      const k = tableKey(t);
      if (reading.current.has(k)) continue;
      reading.current.add(k);
      appsApi.templateColumns(service, env, t.name, source ? { source, schema: t.database } : { database: t.database }).then(
        (c) => setColumns((m) => new Map(m).set(k, c.columns)),
        () => reading.current.delete(k),
      );
    }
  }, [need.map(tableKey).join("\n")]);

  // After a name goes in, the caret goes after it.
  useLayoutEffect(() => {
    if (placed.current === null || !ta.current) return;
    ta.current.setSelectionRange(placed.current, placed.current);
    placed.current = null;
  }, [value]);

  useLayoutEffect(() => {
    if (!open || !ta.current || !ctx) return setAt(null);
    const el = ta.current;
    const c = caretAt(el, ctx.from);
    const lineTop = el.offsetTop + c.top;
    const onScreen = el.getBoundingClientRect().top + c.top;
    const left = el.offsetLeft + Math.max(0, Math.min(c.left, el.clientWidth - 192));
    // Below the line, or above it where there's no room below: never over it.
    if (window.innerHeight - (onScreen + c.height) < MENU_PX && onScreen > MENU_PX) setAt({ bottom: (el.parentElement?.clientHeight ?? 0) - lineTop + 2, left });
    else setAt({ top: lineTop + c.height + 2, left });
  }, [open, ctx?.from, value]);

  /** Typed into: wanted when it's a name (or right after `t.`, an opening quote). */
  const typed = (text: string, pos: number) => {
    setCaret(pos);
    setActive(0);
    setMoved(false);
    const c = context(dialect, text, pos);
    setAsked(!!c && (c.prefix !== "" || c.eager));
  };
  const accept = (i: number) => {
    const item = items[i];
    if (!item || !ctx) return;
    const next = value.slice(0, ctx.from) + item.insert + value.slice(caret);
    placed.current = ctx.from + item.insert.length;
    setAsked(false);
    onChange(next);
  };

  return (
    <div className="relative">
      <textarea
        ref={ta}
        className={`${input} min-h-20 w-full resize-y font-mono text-[12.5px]`}
        value={value}
        onChange={(e) => {
          onChange(e.target.value);
          typed(e.target.value, e.target.selectionStart);
        }}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing) return;
          if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
            e.preventDefault();
            setAsked(false);
            if (value.trim()) onRun();
            return;
          }
          if (e.key === " " && (e.metaKey || e.ctrlKey)) {
            e.preventDefault();
            const pos = e.currentTarget.selectionStart;
            setCaret(pos);
            setActive(0);
            setMoved(false);
            setAsked(!!context(dialect, value, pos));
            return;
          }
          if (!open) {
            if (["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End", "PageUp", "PageDown"].includes(e.key)) setAsked(false);
            return;
          }
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            const n = items.length;
            setActive((a) => (a + (e.key === "ArrowDown" ? 1 : n - 1)) % n);
            setMoved(true);
          } else if (e.key === "Tab" && !e.shiftKey) {
            e.preventDefault();
            accept(active);
          } else if (e.key === "Enter" && !e.shiftKey) {
            // `id` then Enter for a new line mustn't become `user_id`: a name that only holds
            // what's typed is taken by Enter only once ↑/↓ chose it.
            const item = items[active];
            if (moved || (item && ctx && item.label.toLowerCase().startsWith(ctx.prefix.toLowerCase()))) {
              e.preventDefault();
              accept(active);
            } else setAsked(false);
          } else if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            setAsked(false);
          } else if (["ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown"].includes(e.key)) setAsked(false);
        }}
        onClick={() => setAsked(false)}
        onBlur={() => setAsked(false)}
        placeholder={placeholder}
        spellCheck={false}
        aria-label={label}
        role="combobox"
        aria-expanded={open}
        aria-autocomplete="list"
        aria-controls={open ? `${id}-menu` : undefined}
        aria-activedescendant={open ? `${id}-${active}` : undefined}
      />
      {open && (
        <ul
          id={`${id}-menu`}
          role="listbox"
          aria-label="Completions"
          className="pop pop-in absolute z-20 max-h-56 w-max min-w-48 max-w-80 overflow-y-auto rounded-lg py-1"
          style={at ? { top: at.top, bottom: at.bottom, left: at.left, transformOrigin: at.bottom === undefined ? "top left" : "bottom left", ...(at.bottom === undefined ? {} : { "--pop-from": "4px" }) } : { visibility: "hidden" }}
        >
          {items.map((c, i) => (
            <li
              key={`${c.kind}:${c.label}`}
              id={`${id}-${i}`}
              role="option"
              aria-selected={i === active}
              onMouseDown={(e) => {
                e.preventDefault();
                accept(i);
              }}
              onMouseMove={() => setActive(i)}
              className={`flex cursor-default items-baseline gap-3 px-3 py-1 text-[12.5px] hover:bg-fg/[0.06] ${i === active ? "bg-fg/[0.06] text-fg" : "text-muted"}`}
            >
              <span className="min-w-0 truncate font-mono">{c.label}</span>
              <span className="ml-auto shrink-0 text-[11.5px] text-muted">{c.kind}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
